//! Active maintenance trimming for [`ReviewPane`]: keeps the active session (including its
//! `full_texts` and cached snapshots) untouched and preserves lightweight navigation state
//! (`active_path`, expanded folders, narrow open files) for still-open inactive tabs while
//! offloading excess heavy diff buffers off the UI thread.

use std::collections::HashSet;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use opencode_code_view::DiffDocState;
use opencode_code_view::prepared::drop_off_ui;

use crate::{
    CachedReview, Load, REVIEW_CACHE_CAP, REVIEW_SESSIONS_CAP, ReviewCacheKey, ReviewPane,
    SessionReview, dir_key, folders::Listing,
};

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
/// visible (active session + 1 most recently used inactive session).
const MAINTENANCE_SESSIONS_SHOWN_CAP: usize = 2;
/// Maximum resident heavy `SessionReview` diff trees kept across quiet maintenance when Review is
/// closed (0 inactive heavy sessions; active session stays pinned while `CachedReview` keeps 1
/// snapshot warm for instant reopen).
const MAINTENANCE_SESSIONS_CLOSED_CAP: usize = 0;
/// Maximum `CachedReview` snapshots kept across quiet maintenance when Review is visible.
const MAINTENANCE_CACHE_SHOWN_CAP: usize = 2;
/// Maximum `CachedReview` snapshots kept across quiet maintenance when Review is closed.
const MAINTENANCE_CACHE_CLOSED_CAP: usize = 1;

impl SessionReview {
    pub(crate) fn has_heavy_diffs(&self) -> bool {
        !self.diffs.files().is_empty()
            || self.diffs.full_text_bytes() > 0
            || self.narrow.has_heavy_diffs()
    }

    /// Releases heavy `DiffDocState` and narrow diff buffers off the UI thread while preserving
    /// lightweight UI navigation state (`active_path`, expanded/collapsed `tree` folders,
    /// `narrow.open_paths()`, `mode`, and `find_query`) so returning to an open tab re-hydrates
    /// without losing the user's spot.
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
        if !matches!(self.load, Load::Loading { .. }) {
            self.load.restart();
        }
        self.stamp += 1;
        true
    }
}

impl ReviewPane {
    /// Fast O(1) check whether any sessions, diff snapshots, VCS cache, or `waiting` entries exist.
    pub fn has_retained_state(&self) -> bool {
        !self.sessions.is_empty()
            || !self.cache.is_empty()
            || !self.vcs_cache.is_empty()
            || !self.waiting.is_empty()
    }

    /// Cheap single-window pre-check for closed-panel 30 s `SweepMode::Active` sweeps so clean
    /// windows (e.g. 1 pinned active session + 1 active snapshot) skip cross-server `collect_all_kept`.
    pub fn has_active_closed_prunable(
        &self,
        active_session: Option<&str>,
        active_dir: Option<&str>,
    ) -> bool {
        let inactive_heavy_or_full = self.sessions.iter().any(|(id, sr)| {
            !self.is_session_pinned(id, active_session)
                && (sr.has_heavy_diffs() || sr.has_full_texts())
        });
        let orphaned_waiting = self.waiting.iter().any(|sid| !self.sessions.contains_key(sid));
        let extra_cache = self.cache.len() > MAINTENANCE_CACHE_CLOSED_CAP && {
            let active_dir_key = active_dir.filter(|d| !d.is_empty()).map(dir_key);
            let active_ptr = self.active_files_ptr(active_session);
            self.cache.iter().any(|(k, v)| {
                !Self::is_active_cache_entry(k, v, active_session, active_dir_key.as_deref(), active_ptr)
            })
        };
        inactive_heavy_or_full || orphaned_waiting || extra_cache
    }

    fn maintenance_caps(review_shown: bool) -> (usize, usize) {
        if review_shown {
            (MAINTENANCE_SESSIONS_SHOWN_CAP, MAINTENANCE_CACHE_SHOWN_CAP)
        } else {
            (MAINTENANCE_SESSIONS_CLOSED_CAP, MAINTENANCE_CACHE_CLOSED_CAP)
        }
    }

    /// Whether session `id` is pinned by active routing or in-flight diff/file/folder work.
    fn is_session_pinned(&self, id: &str, active_session: Option<&str>) -> bool {
        let asked_id = self.asked.as_ref().map(|(sid, ..)| sid.as_str());
        let file_fetch_id = self
            .file_fetch
            .is_pending()
            .then_some(self.file_fetch_session.as_deref())
            .flatten();
        let folder_loading = self
            .sessions
            .get(id)
            .is_some_and(|sr| sr.folders.values().any(|l| matches!(l, Listing::Loading)));
        active_session == Some(id)
            || asked_id == Some(id)
            || file_fetch_id == Some(id)
            || self.waiting.contains(id)
            || folder_loading
    }

    fn active_files_ptr(&self, active_session: Option<&str>) -> Option<usize> {
        active_session
            .and_then(|sid| self.sessions.get(sid))
            .filter(|sr| !sr.diffs.files().is_empty())
            .map(|sr| sr.diffs.files_ptr())
    }

    fn is_active_cache_entry(
        key: &ReviewCacheKey,
        entry: &CachedReview,
        active_session: Option<&str>,
        active_dir_key: Option<&str>,
        active_files_ptr: Option<usize>,
    ) -> bool {
        let shared_with_active = !entry.files.is_empty()
            && active_files_ptr == Some(Rc::as_ptr(&entry.files) as usize);
        shared_with_active
            || match key {
                ReviewCacheKey::Turn { session_id, .. } => active_session == Some(session_id.as_str()),
                ReviewCacheKey::Vcs { directory, .. } => active_dir_key == Some(directory.as_str()),
            }
    }

    /// Untracked pre-check for [`Self::trim_maintenance`] so clean windows skip mutating `REVIEW`.
    pub fn has_prunable_maintenance(
        &self,
        kept_ids: &HashSet<&str>,
        active_session: Option<&str>,
        active_dir: Option<&str>,
        review_shown: bool,
    ) -> bool {
        let (session_cap, cache_cap) = Self::maintenance_caps(review_shown);
        let closed_removable = self
            .sessions
            .keys()
            .any(|id| !kept_ids.contains(id.as_str()) && !self.is_session_pinned(id, active_session));
        let heavy_count = self.sessions.values().filter(|sr| sr.has_heavy_diffs()).count();
        let extra_heavy = heavy_count > session_cap
            && self
                .sessions
                .iter()
                .any(|(id, sr)| sr.has_heavy_diffs() && !self.is_session_pinned(id, active_session));
        // Active session's `full_texts` stay pinned unconditionally (covers bottom-docked/plugin views).
        let cold_full_texts = self
            .sessions
            .iter()
            .any(|(id, sr)| !self.is_session_pinned(id, active_session) && sr.has_full_texts());
        let active_dir_key = active_dir.filter(|d| !d.is_empty()).map(dir_key);
        let active_ptr = self.active_files_ptr(active_session);
        let extra_cache = self.cache.len() > cache_cap
            && self.cache.iter().any(|(k, v)| {
                !Self::is_active_cache_entry(k, v, active_session, active_dir_key.as_deref(), active_ptr)
            });
        closed_removable || extra_heavy || cold_full_texts || extra_cache
    }

    /// Trims inactive Review diff payloads and excess snapshots during quiet maintenance / rest:
    /// - Drops entire `SessionReview` entries only for closed sessions (`!kept_ids.contains(id)`).
    /// - Releases only heavy diff data / cold `full_texts` on still-open inactive tabs so
    ///   `active_path`, expanded folders, and narrow open paths remain intact.
    /// - Pins `active_session` (including its `full_texts` and Turn/Git/Branch cache snapshots)
    ///   and any session with pending diff, file-text, or folder-listing requests.
    pub fn trim_maintenance(
        &mut self,
        kept_ids: &HashSet<&str>,
        active_session: Option<&str>,
        active_dir: Option<&str>,
        review_shown: bool,
    ) {
        let (session_cap, cache_cap) = Self::maintenance_caps(review_shown);
        let closed: Vec<String> = self
            .sessions
            .keys()
            .filter(|id| !kept_ids.contains(id.as_str()) && !self.is_session_pinned(id, active_session))
            .cloned()
            .collect();
        for id in closed {
            if let Some(evicted) = self.sessions.remove(&id) {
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
                .filter(|(k, sr)| sr.has_heavy_diffs() && !self.is_session_pinned(k.as_str(), active_session))
                .min_by_key(|(_, sr)| sr.last_used)
                .map(|(k, _)| k.clone());
            let Some(id) = oldest else { break };
            if !kept_ids.contains(id.as_str()) {
                if let Some(evicted) = self.sessions.remove(&id) {
                    evicted.drop_heavy_off_ui();
                }
            } else if let Some(sr) = self.sessions.get_mut(&id) {
                let _ = sr.release_heavy_diffs();
            }
        }
        let clear_ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|(id, sr)| !self.is_session_pinned(id, active_session) && sr.has_full_texts())
            .map(|(id, _)| id.clone())
            .collect();
        for id in clear_ids {
            if let Some(sr) = self.sessions.get_mut(&id) {
                sr.clear_full_texts();
            }
        }
        let active_dir_key = active_dir.filter(|d| !d.is_empty()).map(dir_key);
        let active_ptr = self.active_files_ptr(active_session);
        while self.cache.len() > cache_cap {
            let oldest = self
                .cache
                .iter()
                .filter(|(k, v)| {
                    !Self::is_active_cache_entry(k, v, active_session, active_dir_key.as_deref(), active_ptr)
                })
                .min_by_key(|(_, v)| v.seq)
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else { break };
            if let Some(evicted) = self.cache.remove(&key) {
                evicted.drop_heavy_off_ui();
            }
        }
        if self.cache.capacity() > self.cache.len().max(REVIEW_CACHE_CAP) * 2 {
            self.cache.shrink_to(self.cache.len());
        }
        if self.sessions.capacity() > self.sessions.len().max(REVIEW_SESSIONS_CAP) * 2 {
            self.sessions.shrink_to(self.sessions.len());
        }
    }
}
