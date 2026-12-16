//! Active maintenance trimming and heap accounting for [`ReviewPane`]: keeps visible sessions hot,
//! releases heavy diff payloads and `full_texts` on inactive tabs (and on the active session once a
//! closed live Review panel cools or on `Maintenance` / `FullRest`), preserves lightweight
//! navigation state (`active_path`, `mode`, collapsed `tree` folders, narrow open paths) plus at
//! most one compact `CachedReview <= 512 KiB` for instant reopen, and offloads heavy drops off the
//! UI thread.

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use opencode_code_view::DiffDocState;
use opencode_code_view::data::review::ReviewFileMeta;
use opencode_code_view::prepared::drop_off_ui;
use rune_kit::{FileNode, TreeModel};

use crate::{
    CachedReview, CachedVcs, ChangeMode, DiffPayloadsEvent, REVIEW_CACHE_CAP, REVIEW_CACHE_MAX_BYTES,
    REVIEW_CACHE_MAX_LINES, REVIEW_SESSIONS_CAP, REVIEW_SESSIONS_MAX_INACTIVE_BYTES, ReviewCacheKey,
    ReviewPane, SessionReview, dir_key, folders::Listing, meta_lines,
};

/// Active routing and visible-surface context for one [`ReviewPane`] maintenance sweep.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReviewSweepContext<'a> {
    pub active_session: Option<&'a str>,
    pub active_dir: Option<&'a str>,
    pub active_server: Option<&'a str>,
    /// Distinct session IDs rendered by currently visible plugin `ui.diffView` surfaces.
    pub visible_sessions: &'a [&'a str],
}

/// Explicit trim policy for one [`ReviewPane`] sweep pass, eliminating illegal boolean pairings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewSweepMode {
    /// Review, narrow Changes, or a mounted `ui.diffView` is visible: keep active diffs hot.
    Shown,
    /// Review surfaces are closed, but active diffs stay pinned (cooling window or offline/fixture).
    ClosedPinned,
    /// Review surfaces are closed and cooled on a live server: release active heavy diffs too and
    /// cap `cache` to at most one compact snapshot (`<= 512 KiB`).
    ClosedRelease,
}

impl ReviewSweepMode {
    #[inline]
    pub fn is_shown(self) -> bool {
        matches!(self, Self::Shown)
    }

    #[inline]
    pub fn releases_active(self) -> bool {
        matches!(self, Self::ClosedRelease)
    }
}

/// Shared immutable `Arc<[T]>` slice shared between `SessionReview` and `CachedReview` without
/// deep cloning while staying `Send + 'static` for `drop_off_ui`.
#[derive(Debug, PartialEq, Eq)]
pub struct SharedSlice<T>(Arc<[T]>);

impl<T> Clone for SharedSlice<T> {
    fn clone(&self) -> Self { Self(Arc::clone(&self.0)) }
}

impl<T> Default for SharedSlice<T> {
    fn default() -> Self { Self(Arc::from([])) }
}

impl<T> Deref for SharedSlice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] { &self.0 }
}

impl<T> AsRef<[T]> for SharedSlice<T> {
    fn as_ref(&self) -> &[T] { &self.0 }
}

impl<T> From<Vec<T>> for SharedSlice<T> {
    fn from(v: Vec<T>) -> Self { Self(Arc::from(v)) }
}

impl<T: Clone> Extend<T> for SharedSlice<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let mut v = self.0.to_vec();
        v.extend(iter);
        self.0 = Arc::from(v);
    }
}

impl<'a, T> IntoIterator for &'a SharedSlice<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.0.iter() }
}

impl<T> SharedSlice<T> {
    /// Allocation length for heap accounting compatibility with slice/vec callers.
    pub fn capacity(&self) -> usize { self.0.len() }
}

/// Maximum resident heavy `SessionReview` diff trees kept across quiet maintenance when Review is
/// visible (active session only, keeping its diff hot without pinning a second inactive session).
const MAINTENANCE_SESSIONS_SHOWN_CAP: usize = 1;
/// Maximum resident heavy `SessionReview` diff trees kept across quiet maintenance when Review is
/// closed (0 heavy sessions once cooled; `CachedReview` keeps at most 1 compact snapshot warm for
/// instant reopen).
const MAINTENANCE_SESSIONS_CLOSED_CAP: usize = 0;
/// Maximum `CachedReview` snapshots kept across quiet maintenance when Review is visible.
const MAINTENANCE_CACHE_SHOWN_CAP: usize = 1;
/// Maximum `CachedReview` snapshots kept across quiet maintenance when Review is closed.
const MAINTENANCE_CACHE_CLOSED_CAP: usize = 1;
/// Maximum total entry size (`512 KiB`, including `files`, `meta`, `listed`, and `folders`) of the
/// single warm `CachedReview` snapshot retained for instant reopen under `ClosedRelease`.
const CLOSED_CACHE_MAX_BYTES: usize = 512 * 1024;

impl SessionReview {
    pub(crate) fn has_heavy_diffs(&self) -> bool {
        !self.diffs.files().is_empty()
            || self.diffs.full_text_bytes() > 0
            || self.narrow.has_heavy_diffs()
    }

    /// Releases heavy `DiffDocState` and narrow diff buffers off the UI thread while preserving
    /// lightweight summary metadata (`meta`, `listed`, `tree`, `folders`, `root_count`) and
    /// navigation state (`active_path`, `narrow.open_paths()`, `mode`, `find_query`). Transitions
    /// `DiffPayloads::Full -> DiffPayloads::SummaryOnly` without resetting `Load::Ready`, so
    /// `Diff.Summary` and `Diff.Files` stay `"ready"` with zero `"loading"` flicker and zero
    /// refetch churn while Review is closed.
    pub(crate) fn release_heavy_diffs(&mut self) -> bool {
        if !self.has_heavy_diffs() {
            return false;
        }
        let mut fresh = DiffDocState::default();
        fresh.carry_find_from(&self.diffs);
        let old_diffs = std::mem::replace(&mut self.diffs, fresh);
        if !old_diffs.files().is_empty() || old_diffs.full_text_bytes() > 0 {
            drop_off_ui(old_diffs.into_send_drop());
        }
        let _ = self.narrow.release_heavy_diffs();
        self.payloads.step(DiffPayloadsEvent::ReleaseHeavy);
        self.stamp += 1;
        true
    }
}

impl ReviewPane {
    /// Whether any session in [`ReviewPane`] currently retains loaded heavy diff hunks.
    pub fn has_heavy_diffs(&self) -> bool {
        self.sessions.values().any(SessionReview::has_heavy_diffs)
    }

    /// Fast read-only check whether explicitly closing Review for `session_id` has heavy diff
    /// buffers, `full_texts`, or oversized (`> 512 KiB`) session-scoped `Turn` snapshots to
    /// release immediately (never touching other open sessions or shared `Vcs` snapshots).
    pub fn has_closed_session_prunable(
        &self,
        session_id: &str,
        ctx: ReviewSweepContext<'_>,
    ) -> bool {
        if ctx.visible_sessions.contains(&session_id) || self.is_session_in_flight(session_id) {
            return false;
        }
        let session_heavy = self
            .sessions
            .get(session_id)
            .is_some_and(|sr| sr.has_heavy_diffs() || sr.has_full_texts());
        let oversized_turn_cache = self.cache.iter().any(|(k, v)| {
            matches!(k, ReviewCacheKey::Turn { session_id: sid, .. } if sid.as_str() == session_id)
                && cache_entry_total_bytes(v) > CLOSED_CACHE_MAX_BYTES
        });
        session_heavy || oversized_turn_cache
    }

    /// Immediately releases heavy diff payloads, `full_texts`, and oversized (`> 512 KiB`)
    /// session-scoped `Turn` snapshots off the UI thread when the user explicitly closes Review
    /// for `session_id` on a live server, preserving lightweight summary metadata, navigation
    /// state, other sessions' caches, and shared `Vcs` snapshots.
    pub fn release_closed_session(
        &mut self,
        session_id: &str,
        ctx: ReviewSweepContext<'_>,
    ) -> bool {
        if ctx.visible_sessions.contains(&session_id) || self.is_session_in_flight(session_id) {
            return false;
        }
        let mut released = false;
        if let Some(sr) = self.sessions.get_mut(session_id) {
            let old_ptr = sr.diffs.files_ptr();
            if sr.release_heavy_diffs() {
                released = true;
            }
            if sr.has_full_texts() {
                sr.clear_full_texts();
                released = true;
            }
            crate::engine::forget_file_text_state(old_ptr, session_id);
        }
        if released {
            self.clear_asked_for(session_id);
        }
        let drop_keys: Vec<ReviewCacheKey> = self
            .cache
            .iter()
            .filter(|(k, v)| {
                matches!(k, ReviewCacheKey::Turn { session_id: sid, .. } if sid.as_str() == session_id)
                    && cache_entry_total_bytes(v) > CLOSED_CACHE_MAX_BYTES
            })
            .map(|(k, _)| k.clone())
            .collect();
        if !drop_keys.is_empty() {
            let evicted: Vec<_> = drop_keys
                .into_iter()
                .filter_map(|k| self.cache.remove(&k).map(CachedReview::into_send))
                .collect();
            if !evicted.is_empty() {
                drop_off_ui(evicted);
                released = true;
            }
            if self.cache.capacity() > self.cache.len().max(REVIEW_CACHE_CAP) * 2 {
                self.cache.shrink_to(self.cache.len());
            }
        }
        released
    }

    /// Fast O(1) check whether any sessions, diff snapshots, VCS cache, or `waiting` entries exist.
    pub fn has_retained_state(&self) -> bool {
        !self.sessions.is_empty()
            || !self.cache.is_empty()
            || !self.vcs_cache.is_empty()
            || !self.waiting.is_empty()
    }

    /// Monotonic `(session_seq, cache_seq)` stamp bumped on diff loads and cache updates,
    /// unaffected by reclaim trims so closed-panel cooling detects reopen/reload activity.
    pub fn activity_seq(&self) -> (u64, u64) {
        (self.session_seq, self.cache_seq)
    }

    /// Whether a live diff fetch is currently in flight.
    pub fn diff_fetch_pending(&self) -> bool {
        self.diff_fetch.is_pending()
    }

    /// Cheap single-window pre-check for closed-panel 30 s `SweepMode::Active` sweeps so clean
    /// closed windows (0 active heavy diffs + at most 1 compact `<= 512 KiB` snapshot) skip
    /// cross-server `collect_all_kept` and never re-walk every 30 s.
    pub fn has_active_closed_prunable(
        &self,
        ctx: ReviewSweepContext<'_>,
        mode: ReviewSweepMode,
    ) -> bool {
        let heavy_or_full = self.sessions.iter().any(|(id, sr)| {
            !self.is_heavy_pinned(id, ctx, mode)
                && (sr.has_heavy_diffs() || sr.has_full_texts())
        });
        let orphaned_waiting = self.waiting.iter().any(|sid| !self.sessions.contains_key(sid));
        let extra_cache = self.has_extra_cache(ctx, mode);
        heavy_or_full || orphaned_waiting || extra_cache
    }

    fn maintenance_caps(mode: ReviewSweepMode) -> (usize, usize) {
        if mode.is_shown() {
            (MAINTENANCE_SESSIONS_SHOWN_CAP, MAINTENANCE_CACHE_SHOWN_CAP)
        } else {
            (MAINTENANCE_SESSIONS_CLOSED_CAP, MAINTENANCE_CACHE_CLOSED_CAP)
        }
    }

    /// Whether session `id` has in-flight (or settled-but-untaken) diff, file-text, listing, or folder work.
    fn is_session_in_flight(&self, id: &str) -> bool {
        let asked_id = self.asked.as_ref().filter(|_| self.diff_fetch.is_busy()).map(|(sid, ..)| sid.as_str());
        let file_fetch_id = self.file_fetch_session.as_deref().filter(|_| self.file_fetch.is_busy());
        let folder_loading = self
            .sessions
            .get(id)
            .is_some_and(|sr| sr.folders.values().any(|l| matches!(l, Listing::Loading)));
        asked_id == Some(id)
            || file_fetch_id == Some(id)
            || self.waiting.contains(id)
            || folder_loading
    }

    /// Whether session `id` is pinned against full session removal (active routing, visible
    /// plugin `ui.diffView`, or in-flight work).
    fn is_session_pinned(&self, id: &str, ctx: ReviewSweepContext<'_>) -> bool {
        ctx.active_session == Some(id)
            || ctx.visible_sessions.contains(&id)
            || self.is_session_in_flight(id)
    }

    /// Whether session `id` is pinned against heavy-diff / `full_texts` release.
    fn is_heavy_pinned(&self, id: &str, ctx: ReviewSweepContext<'_>, mode: ReviewSweepMode) -> bool {
        if mode.releases_active() {
            self.is_session_in_flight(id)
        } else {
            self.is_session_pinned(id, ctx)
        }
    }

    fn active_files_ptr(&self, active_session: Option<&str>) -> Option<usize> {
        active_session
            .and_then(|sid| self.sessions.get(sid))
            .filter(|sr| !sr.diffs.files().is_empty())
            .map(|sr| sr.diffs.files_ptr())
    }

    fn active_mode(&self, active_session: Option<&str>) -> Option<ChangeMode> {
        active_session
            .and_then(|sid| self.sessions.get(sid))
            .map(|sr| sr.mode)
    }

    /// Selects at most one active cache snapshot to retain while Review is shown or closed-pinned:
    /// prefers the entry sharing the active session's live `Rc<Vec<FileDiff>>`, then an exact match
    /// on `(active_server, active_session / active_dir, active_mode)`, breaking ties by recency.
    fn pick_shown_cache_keeper(
        &self,
        ctx: ReviewSweepContext<'_>,
        active_dir_key: Option<&str>,
        active_mode: Option<ChangeMode>,
        active_files_ptr: Option<usize>,
    ) -> Option<ReviewCacheKey> {
        let server_matches = |sb: &str| ctx.active_server.is_none_or(|act| act == sb);
        let tier = |k: &ReviewCacheKey, entry: &CachedReview| -> u8 {
            if !entry.files.is_empty() && active_files_ptr == Some(Rc::as_ptr(&entry.files).addr()) {
                return 3;
            }
            match (active_mode, k) {
                (Some(ChangeMode::Turn), ReviewCacheKey::Turn { server_base, session_id })
                    if server_matches(server_base) && ctx.active_session == Some(session_id.as_str()) => 2,
                (Some(mode), ReviewCacheKey::Vcs { server_base, directory, mode: cm })
                    if server_matches(server_base) && mode == *cm && active_dir_key == Some(directory.as_str()) => 2,
                (None, ReviewCacheKey::Turn { server_base, session_id })
                    if server_matches(server_base) && ctx.active_session == Some(session_id.as_str()) => 1,
                (None, ReviewCacheKey::Vcs { server_base, directory, .. })
                    if server_matches(server_base) && active_dir_key == Some(directory.as_str()) => 1,
                _ => 0,
            }
        };
        self.cache
            .iter()
            .filter_map(|(k, v)| {
                let t = tier(k, v);
                (t > 0).then_some((t, v.seq, k))
            })
            .max_by_key(|&(t, seq, _)| (t, seq))
            .map(|(_, _, k)| k.clone())
    }

    fn has_extra_cache(&self, ctx: ReviewSweepContext<'_>, mode: ReviewSweepMode) -> bool {
        if mode.releases_active() {
            return self.cache.len() > MAINTENANCE_CACHE_CLOSED_CAP
                || self.cache.values().any(|v| cache_entry_total_bytes(v) > CLOSED_CACHE_MAX_BYTES);
        }
        let (_, cache_cap) = Self::maintenance_caps(mode);
        if self.cache.len() <= cache_cap {
            return false;
        }
        let active_dir_key = ctx.active_dir.filter(|d| !d.is_empty()).map(dir_key);
        let active_mode = self.active_mode(ctx.active_session);
        let active_ptr = self.active_files_ptr(ctx.active_session);
        let keeper = self.pick_shown_cache_keeper(ctx, active_dir_key.as_deref(), active_mode, active_ptr);
        self.cache.keys().any(|k| keeper.as_ref() != Some(k))
    }

    /// Selects the single best compact cache snapshot to retain while Review is closed, preferring
    /// the active server and current change mode, then any active-session/directory entry, then LRU.
    fn pick_closed_cache_keeper(
        &self,
        ctx: ReviewSweepContext<'_>,
        active_dir_key: Option<&str>,
    ) -> Option<ReviewCacheKey> {
        let active_mode = self.active_mode(ctx.active_session);
        let server_matches = |sb: &str| ctx.active_server.is_none_or(|act| act == sb);
        let tier = |k: &ReviewCacheKey| -> u8 {
            match (active_mode, k) {
                (Some(ChangeMode::Turn), ReviewCacheKey::Turn { server_base, session_id })
                    if server_matches(server_base) && ctx.active_session == Some(session_id.as_str()) => 2,
                (Some(mode), ReviewCacheKey::Vcs { server_base, directory, mode: cm })
                    if server_matches(server_base) && mode == *cm && active_dir_key == Some(directory.as_str()) => 2,
                (_, ReviewCacheKey::Turn { server_base, session_id })
                    if server_matches(server_base) && ctx.active_session == Some(session_id.as_str()) => 1,
                (_, ReviewCacheKey::Vcs { server_base, directory, .. })
                    if server_matches(server_base) && active_dir_key == Some(directory.as_str()) => 1,
                _ => 0,
            }
        };
        self.cache
            .iter()
            .filter(|(_, v)| cache_entry_total_bytes(v) <= CLOSED_CACHE_MAX_BYTES)
            .max_by_key(|(k, v)| (tier(k), v.seq))
            .map(|(k, _)| k.clone())
    }

    /// Untracked pre-check for [`Self::trim_maintenance`] so clean windows skip mutating `REVIEW`.
    pub fn has_prunable_maintenance(
        &self,
        kept_ids: &HashSet<&str>,
        ctx: ReviewSweepContext<'_>,
        mode: ReviewSweepMode,
    ) -> bool {
        let (session_cap, _) = Self::maintenance_caps(mode);
        let closed_removable = self
            .sessions
            .keys()
            .any(|id| !kept_ids.contains(id.as_str()) && !self.is_session_pinned(id, ctx));
        let heavy_count = self.sessions.values().filter(|sr| sr.has_heavy_diffs()).count();
        let extra_heavy = heavy_count > session_cap
            && self.sessions.iter().any(|(id, sr)| {
                sr.has_heavy_diffs() && !self.is_heavy_pinned(id, ctx, mode)
            });
        let cold_full_texts = self.sessions.iter().any(|(id, sr)| {
            !self.is_heavy_pinned(id, ctx, mode) && sr.has_full_texts()
        });
        let extra_cache = self.has_extra_cache(ctx, mode);
        closed_removable || extra_heavy || cold_full_texts || extra_cache
    }

    /// Trims Review diff payloads and excess snapshots according to `mode`:
    /// - Drops entire `SessionReview` entries only for closed sessions (`!kept_ids.contains(id)`).
    /// - Releases heavy diff data / cold `full_texts` on still-open inactive tabs — and on
    ///   `active_session` too under [`ReviewSweepMode::ClosedRelease`] — preserving `active_path`,
    ///   `mode`, collapsed `tree` folders, narrow open paths, and `find_query`, and clearing
    ///   `self.asked` for released sessions so reopening never skips its refetch.
    /// - Under [`ReviewSweepMode::ClosedRelease`], caps `cache` to at most `1` compact snapshot
    ///   (`<= 512 KiB` total) for instant reopen; otherwise pins at most one active snapshot.
    /// - Always pins any session with in-flight diff, file-text, listing, or folder requests, and
    ///   protects visible plugin `ui.diffView` sessions while Review is shown.
    pub fn trim_maintenance(
        &mut self,
        kept_ids: &HashSet<&str>,
        ctx: ReviewSweepContext<'_>,
        mode: ReviewSweepMode,
    ) {
        let (session_cap, cache_cap) = Self::maintenance_caps(mode);
        let closed: Vec<String> = self
            .sessions
            .keys()
            .filter(|id| !kept_ids.contains(id.as_str()) && !self.is_session_pinned(id, ctx))
            .cloned()
            .collect();
        for id in closed {
            self.clear_asked_for(&id);
            self.clear_file_fetch_for(&id);
            if let Some(evicted) = self.sessions.remove(&id) {
                crate::engine::forget_file_text_state(evicted.diffs.files_ptr(), &id);
                evicted.drop_heavy_off_ui();
            }
        }
        loop {
            let heavy_count = self.sessions.values().filter(|sr| sr.has_heavy_diffs()).count();
            if heavy_count <= session_cap {
                break;
            }
            let oldest = self
                .sessions
                .iter()
                .filter(|(k, sr)| sr.has_heavy_diffs() && !self.is_heavy_pinned(k.as_str(), ctx, mode))
                .min_by_key(|(_, sr)| sr.last_used)
                .map(|(k, _)| k.clone());
            let Some(id) = oldest else { break };
            self.clear_asked_for(&id);
            self.clear_file_fetch_for(&id);
            if !kept_ids.contains(id.as_str()) && ctx.active_session != Some(id.as_str()) {
                if let Some(evicted) = self.sessions.remove(&id) {
                    crate::engine::forget_file_text_state(evicted.diffs.files_ptr(), &id);
                    evicted.drop_heavy_off_ui();
                }
            } else if let Some(sr) = self.sessions.get_mut(&id) {
                crate::engine::forget_file_text_state(sr.diffs.files_ptr(), &id);
                let _ = sr.release_heavy_diffs();
            }
        }
        let clear_ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|(id, sr)| !self.is_heavy_pinned(id, ctx, mode) && sr.has_full_texts())
            .map(|(id, _)| id.clone())
            .collect();
        for id in clear_ids {
            if let Some(sr) = self.sessions.get_mut(&id) {
                sr.clear_full_texts();
                crate::engine::forget_file_text_state(sr.diffs.files_ptr(), &id);
            }
        }
        for (id, sr) in &self.sessions {
            if !self.is_heavy_pinned(id, ctx, mode) {
                crate::engine::clear_deferred_file_text(sr.diffs.files_ptr(), id);
            }
        }
        let active_dir_key = ctx.active_dir.filter(|d| !d.is_empty()).map(dir_key);
        if mode.releases_active() {
            let mut drop_keys: Vec<ReviewCacheKey> = self
                .cache
                .iter()
                .filter(|(_, v)| cache_entry_total_bytes(v) > CLOSED_CACHE_MAX_BYTES)
                .map(|(k, _)| k.clone())
                .collect();
            if self.cache.len().saturating_sub(drop_keys.len()) > cache_cap {
                let keep_key = self.pick_closed_cache_keeper(ctx, active_dir_key.as_deref());
                drop_keys.extend(
                    self.cache
                        .iter()
                        .filter(|(k, v)| {
                            cache_entry_total_bytes(v) <= CLOSED_CACHE_MAX_BYTES
                                && keep_key.as_ref() != Some(*k)
                        })
                        .map(|(k, _)| k.clone()),
                );
            }
            let evicted: Vec<_> = drop_keys
                .into_iter()
                .filter_map(|k| self.cache.remove(&k).map(CachedReview::into_send))
                .collect();
            if !evicted.is_empty() {
                drop_off_ui(evicted);
            }
        } else {
            let active_ptr = self.active_files_ptr(ctx.active_session);
            let active_mode = self.active_mode(ctx.active_session);
            let keeper = self.pick_shown_cache_keeper(ctx, active_dir_key.as_deref(), active_mode, active_ptr);
            while self.cache.len() > cache_cap {
                let oldest = self
                    .cache
                    .iter()
                    .filter(|(k, _)| keeper.as_ref() != Some(*k))
                    .min_by_key(|(_, v)| v.seq)
                    .map(|(k, _)| k.clone());
                let Some(key) = oldest else { break };
                if let Some(evicted) = self.cache.remove(&key) {
                    evicted.drop_heavy_off_ui();
                }
            }
        }
        if self.cache.capacity() > self.cache.len().max(REVIEW_CACHE_CAP) * 2 {
            self.cache.shrink_to(self.cache.len());
        }
        if self.sessions.capacity() > self.sessions.len().max(REVIEW_SESSIONS_CAP) * 2 {
            self.sessions.shrink_to(self.sessions.len());
        }
    }

    pub(crate) fn evict_inactive_sessions(&mut self, keep: &str, active: Option<&str>) {
        loop {
            let asked_id = self.asked.as_ref().map(|(sid, ..)| sid.as_str());
            let can_evict = |id: &str| {
                id != keep
                    && active != Some(id)
                    && asked_id != Some(id)
                    && !self.waiting.contains(id)
                    && !self.is_session_in_flight(id)
            };
            let inactive: usize = self.sessions.iter().filter(|(k, _)| can_evict(k.as_str())).map(|(_, sr)| sr.retained_bytes()).fold(0, usize::saturating_add);
            if self.sessions.len() <= REVIEW_SESSIONS_CAP && inactive <= REVIEW_SESSIONS_MAX_INACTIVE_BYTES { break; }
            let oldest = self.sessions.iter().filter(|(k, _)| can_evict(k.as_str())).min_by_key(|(_, sr)| sr.last_used).map(|(k, _)| k.clone());
            let Some(id) = oldest else { break };
            self.clear_asked_for(&id);
            self.clear_file_fetch_for(&id);
            if let Some(evicted) = self.sessions.remove(&id) {
                crate::engine::forget_file_text_state(evicted.diffs.files_ptr(), &id);
                evicted.drop_heavy_off_ui();
            }
        }
        if self.sessions.capacity() > REVIEW_SESSIONS_CAP * 2 { self.sessions.shrink_to(REVIEW_SESSIONS_CAP); }
    }

    pub(crate) fn store_cache(&mut self, key: ReviewCacheKey, mut entry: CachedReview) {
        if meta_lines(&entry.meta) > REVIEW_CACHE_MAX_LINES || entry.bytes > REVIEW_CACHE_MAX_BYTES {
            entry.drop_heavy_off_ui();
            return;
        }
        self.cache_seq += 1;
        entry.seq = self.cache_seq;
        if let Some(replaced) = self.cache.insert(key, entry) { replaced.drop_heavy_off_ui(); }
        while self.cache.len() > REVIEW_CACHE_CAP
            || self.cache.values().map(|v| meta_lines(&v.meta)).sum::<usize>() > REVIEW_CACHE_MAX_LINES
            || self.cache.values().map(|v| v.bytes).sum::<usize>() > REVIEW_CACHE_MAX_BYTES
        {
            let Some(oldest) = self.cache.iter().min_by_key(|(_, v)| v.seq).map(|(k, _)| k.clone()) else { break };
            if let Some(evicted) = self.cache.remove(&oldest) { evicted.drop_heavy_off_ui(); }
        }
    }

    /// Whether `prune_cache` would remove any cached diff, VCS record, orphaned `waiting` key, or cold `full_texts`.
    pub fn has_prunable_cache(&self, keep_sessions: &HashSet<&str>, keep_dirs: &HashSet<String>) -> bool {
        self.cache.keys().any(|k| k.is_prunable(keep_sessions, keep_dirs))
            || self.vcs_cache.keys().any(|(_, dir)| !keep_dirs.contains(dir))
            || self.waiting.iter().any(|sid| !self.sessions.contains_key(sid))
            || self.sessions.iter().any(|(sid, sr)| {
                !keep_sessions.contains(sid.as_str())
                    && sr.has_full_texts()
                    && !self.is_session_in_flight(sid)
                    && !crate::engine::is_file_text_deferred(sr.diffs.files_ptr(), sid)
            })
    }

    /// Drops cached diffs, VCS records, and cold full texts for sessions/directories outside the
    /// active/warm set (`App::rest`), keeping memory bounded when windows rest.
    pub fn prune_cache(&mut self, keep_sessions: &HashSet<&str>, keep_dirs: &HashSet<String>) {
        let drop_keys: Vec<ReviewCacheKey> = self.cache.keys().filter(|k| k.is_prunable(keep_sessions, keep_dirs)).cloned().collect();
        let evicted: Vec<_> = drop_keys.into_iter().filter_map(|k| self.cache.remove(&k).map(CachedReview::into_send)).collect();
        if !evicted.is_empty() { drop_off_ui(evicted); }
        self.vcs_cache.retain(|(_, dir), _| keep_dirs.contains(dir));
        self.waiting.retain(|sid| self.sessions.contains_key(sid));
        let asked_id = self.asked.as_ref().filter(|_| self.diff_fetch.is_busy()).map(|(sid, ..)| sid.as_str());
        let file_fetch_id = self.file_fetch_session.as_deref().filter(|_| self.file_fetch.is_busy());
        for (sid, sr) in &mut self.sessions {
            let id = sid.as_str();
            if keep_sessions.contains(id) { continue; }
            let in_flight = asked_id == Some(id)
                || file_fetch_id == Some(id)
                || self.waiting.contains(id)
                || sr.folders.values().any(|l| matches!(l, Listing::Loading))
                || crate::engine::is_file_text_deferred(sr.diffs.files_ptr(), id);
            if !in_flight {
                sr.clear_full_texts();
                crate::engine::forget_file_text_state(sr.diffs.files_ptr(), id);
            }
        }
        if self.cache.capacity() > self.cache.len().max(REVIEW_CACHE_CAP) * 2 { self.cache.shrink_to(self.cache.len()); }
        if self.vcs_cache.capacity() > self.vcs_cache.len().max(8) * 2 { self.vcs_cache.shrink_to(self.vcs_cache.len()); }
        if self.sessions.capacity() > self.sessions.len().max(REVIEW_SESSIONS_CAP) * 2 { self.sessions.shrink_to(self.sessions.len()); }
    }
}

fn arc_meta_bytes(m: &Arc<ReviewFileMeta>, seen: &mut HashSet<usize>) -> usize {
    if seen.insert(Arc::as_ptr(m).addr()) {
        std::mem::size_of::<[usize; 2]>()
            .saturating_add(std::mem::size_of::<ReviewFileMeta>())
            .saturating_add(m.path.capacity())
    } else {
        0
    }
}

fn cache_entry_total_bytes(entry: &CachedReview) -> usize {
    let meta = entry.meta.iter().fold(
        entry.meta.len().saturating_mul(std::mem::size_of::<Arc<ReviewFileMeta>>()),
        |b, m| {
            b.saturating_add(std::mem::size_of::<[usize; 2]>())
                .saturating_add(std::mem::size_of::<ReviewFileMeta>())
                .saturating_add(m.path.capacity())
        },
    );
    let listed = entry.listed.iter().fold(
        entry.listed.len().saturating_mul(std::mem::size_of::<String>()),
        |b, s| b.saturating_add(s.capacity()),
    );
    let folders = entry.folders.iter().fold(
        entry.folders.capacity().saturating_mul(std::mem::size_of::<String>()),
        |b, s| b.saturating_add(s.capacity()),
    );
    entry
        .bytes
        .saturating_add(meta)
        .saturating_add(listed)
        .saturating_add(folders)
        .saturating_add(entry.branch_current.as_ref().map_or(0, String::capacity))
        .saturating_add(entry.branch_default.as_ref().map_or(0, String::capacity))
}

pub(crate) fn meta_slice_bytes(meta: &SharedSlice<Arc<ReviewFileMeta>>, seen: &mut HashSet<usize>) -> usize {
    if !meta.is_empty() && seen.insert(meta.as_ptr().addr()) {
        meta.iter().fold(
            meta.len().saturating_mul(std::mem::size_of::<Arc<ReviewFileMeta>>()),
            |b, m| b.saturating_add(arc_meta_bytes(m, seen)),
        )
    } else {
        0
    }
}

pub(crate) fn string_slice_bytes(list: &SharedSlice<String>, seen: &mut HashSet<usize>) -> usize {
    if !list.is_empty() && seen.insert(list.as_ptr().addr()) {
        list.iter().fold(
            list.len().saturating_mul(std::mem::size_of::<String>()),
            |b, s| b.saturating_add(s.capacity()),
        )
    } else {
        0
    }
}

pub(crate) fn tree_bytes(
    tree: &TreeModel<FileNode<Arc<ReviewFileMeta>>>,
    seen: &mut HashSet<usize>,
) -> usize {
    if tree.is_empty() {
        return 0;
    }
    // Per-node `FileNode<Arc<ReviewFileMeta>>` + `TreeState` internal node/id/index overhead.
    let mut total = tree
        .len()
        .saturating_mul(std::mem::size_of::<FileNode<Arc<ReviewFileMeta>>>() + 64);
    for root in tree.children(None) {
        for node in tree.subtree(root) {
            total = total
                .saturating_add(node.name.capacity())
                .saturating_add(node.path.capacity())
                .saturating_add(node.path.len())
                .saturating_add(node.data.as_ref().map_or(0, |m| arc_meta_bytes(m, seen)));
        }
    }
    total
}

pub(crate) fn session_extra_bytes(sid_cap: usize, sr: &SessionReview, seen: &mut HashSet<usize>) -> usize {
    let folders = sr
        .folders
        .capacity()
        .saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<Listing>() + 1)
        .saturating_add(sr.folders.keys().fold(0usize, |b, k| b.saturating_add(k.capacity())));
    sid_cap
        .saturating_add(sr.diffs.estimated_bytes_dedup(seen))
        .saturating_add(sr.narrow.estimated_bytes_dedup(seen))
        .saturating_add(meta_slice_bytes(&sr.meta, seen))
        .saturating_add(string_slice_bytes(&sr.listed, seen))
        .saturating_add(tree_bytes(&sr.tree, seen))
        .saturating_add(folders)
        .saturating_add(sr.active_path.as_ref().map_or(0, String::capacity))
        .saturating_add(sr.highlighted_filter_path.as_ref().map_or(0, String::capacity))
        .saturating_add(sr.branch_current.as_ref().map_or(0, String::capacity))
        .saturating_add(sr.branch_default.as_ref().map_or(0, String::capacity))
}

pub(crate) fn cache_entry_bytes(key: &ReviewCacheKey, entry: &CachedReview, seen: &mut HashSet<usize>) -> usize {
    let key_bytes = match key {
        ReviewCacheKey::Vcs { server_base, directory, .. } => {
            server_base.capacity().saturating_add(directory.capacity())
        }
        ReviewCacheKey::Turn { server_base, session_id } => {
            server_base.capacity().saturating_add(session_id.capacity())
        }
    };
    let files = if !entry.files.is_empty() && seen.insert(Rc::as_ptr(&entry.files).addr()) {
        entry.bytes
    } else {
        0
    };
    let folders = entry
        .folders
        .iter()
        .fold(entry.folders.capacity().saturating_mul(std::mem::size_of::<String>()), |b, s| {
            b.saturating_add(s.capacity())
        });
    key_bytes
        .saturating_add(files)
        .saturating_add(meta_slice_bytes(&entry.meta, seen))
        .saturating_add(string_slice_bytes(&entry.listed, seen))
        .saturating_add(folders)
        .saturating_add(entry.branch_current.as_ref().map_or(0, String::capacity))
        .saturating_add(entry.branch_default.as_ref().map_or(0, String::capacity))
}

pub(crate) fn vcs_cache_bytes(vcs_cache: &HashMap<(String, String), CachedVcs>) -> usize {
    let base = vcs_cache.capacity().saturating_mul(
        std::mem::size_of::<(String, String)>() + std::mem::size_of::<CachedVcs>() + 1,
    );
    vcs_cache.iter().fold(base, |a, ((srv, dir), v)| {
        a.saturating_add(srv.capacity())
            .saturating_add(dir.capacity())
            .saturating_add(v.branch_current.as_ref().map_or(0, String::capacity))
            .saturating_add(v.branch_default.as_ref().map_or(0, String::capacity))
    })
}
