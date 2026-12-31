//! Memory accounting and rebuildable-cache eviction helpers for [`CodeDocState`].
//!
//! Hidden file tabs drop cached syntax-highlight chunks and folded Find slabs while keeping
//! their raw source text intact so switching back stays instant (only the visible viewport's
//! 128-line chunk re-highlights, in `< 1 ms`). Large evicted or closed buffers drop on the
//! shared off-UI background worker ([`crate::drop_off_ui`]).

use std::collections::hash_map::Entry;
use std::sync::Arc;

use super::state::{CodeDocState, Content, FileMatch, Slab};
use crate::highlight::{
    ChunkQuery, FileDocGuard, RefreshOutcome, SessionKey, has_job_for, next_content_id,
    queue_has_capacity, remove_file_doc, request_recovery, request_settle, settled_epoch,
    try_refresh_chunk, ui_chunk, worker_available,
};
use crate::{CHUNK_LINES, HighlightChunk, Prepared};

/// Minimum estimated heap bytes before handing dropped buffers to the off-UI drop worker.
pub(super) const OFF_UI_MIN_BYTES: usize = 64 * 1024;

impl CodeDocState {
    /// Whether any 128-line syntax highlight chunk is currently cached.
    pub fn has_cached_highlights(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::has_cached_highlights(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.has_cached_highlights_impl()
    }

    pub(super) fn has_cached_highlights_impl(&self) -> bool {
        !self.chunks.borrow().is_empty()
    }

    /// Approximate heap bytes held by cached 128-line syntax highlight chunks and map buckets.
    pub fn highlight_bytes(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::highlight_bytes(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.highlight_bytes_impl()
    }

    pub(super) fn highlight_bytes_impl(&self) -> usize {
        let Ok(cache) = self.chunks.try_borrow() else {
            return 0;
        };
        let entry_size = std::mem::size_of::<(u32, Arc<HighlightChunk>)>();
        let chunks = cache
            .values()
            .fold(0usize, |acc, c| acc.saturating_add(c.estimated_bytes()));
        chunks.saturating_add(cache.capacity().saturating_mul(entry_size))
    }

    /// Whether a folded Find slab is currently retained or folding in the background.
    pub fn has_find_slab(&self) -> bool {
        !matches!(self.slab, Slab::Absent)
    }

    /// Approximate heap bytes held by a ready folded Find slab (lowercased copy + `u32` row ends).
    pub fn find_slab_bytes(&self) -> usize {
        if matches!(self.slab, Slab::Ready(_)) {
            self.source
                .text()
                .len()
                .saturating_add((self.source.len() as usize).saturating_mul(std::mem::size_of::<u32>()))
        } else {
            0
        }
    }

    /// Approximate heap bytes held by this document (path, source text, line index, line IDs,
    /// cached highlight chunks, Find slab, active Find matches, and sparse laid-out row heights).
    pub fn resident_bytes(&self) -> usize {
        let line_id_bytes = self.line_ids.heap_bytes();
        let match_bytes = self
            .matches
            .capacity()
            .saturating_mul(std::mem::size_of::<FileMatch>());
        self.path
            .capacity()
            .saturating_add(self.source.estimated_bytes())
            .saturating_add(line_id_bytes)
            .saturating_add(self.highlight_bytes())
            .saturating_add(self.find_slab_bytes())
            .saturating_add(match_bytes)
            .saturating_add(self.heights.estimated_bytes())
    }

    /// Drops all cached 128-line syntax highlight chunks and shrinks the map to `0` buckets,
    /// keeping `source`, `line_ids`, selection, scroll, and `rev` intact so switching back to
    /// this tab stays instant (only the visible viewport re-lexes lazily). Returns `true` if
    /// anything was freed.
    pub fn clear_highlights_off_ui(&mut self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::clear_highlights_off_ui(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.clear_highlights_off_ui_impl()
    }

    pub(super) fn clear_highlights_off_ui_impl(&mut self) -> bool {
        self.last_web_gen.set(rune_kit::syntax::web_ready_generation());
        self.reset_fallback_count();
        self.has_pending.set(false);
        remove_file_doc(self.syntax_doc.id());
        *self.recent.get_mut() = None;
        let mut cache = self.chunks.borrow_mut();
        if cache.is_empty() && cache.capacity() == 0 {
            return false;
        }
        let bytes: usize = cache.values().map(|c| c.estimated_bytes()).sum();
        let drained: Vec<Arc<HighlightChunk>> = cache.drain().map(|(_, c)| c).collect();
        cache.shrink_to_fit();
        drop(cache);
        if bytes >= OFF_UI_MIN_BYTES {
            crate::prepared::drop_off_ui(drained);
        }
        true
    }

    /// Releases a ready or in-flight folded Find slab while keeping `matches` intact.
    /// Re-showing the file calls `prepare_slab` to refold off-UI;
    /// editing the Find query also lazily rebuilds via `Slab::ready`. Returns `true` if dropped.
    pub fn drop_find_slab_off_ui(&mut self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::drop_find_slab_off_ui(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.drop_find_slab_off_ui_impl()
    }

    pub(super) fn drop_find_slab_off_ui_impl(&mut self) -> bool {
        if matches!(self.slab, Slab::Absent) {
            return false;
        }
        let bytes = self.find_slab_bytes();
        let old = std::mem::replace(&mut self.slab, Slab::Absent);
        if bytes >= OFF_UI_MIN_BYTES {
            crate::prepared::drop_off_ui(old);
        }
        true
    }

    /// Moves all heavy `Send` buffers (`source`, `line_ids`, `chunks`, `slab`, and Find matches)
    /// onto the background drop worker when large, resetting this doc to empty `Loading` state
    /// before removal.
    pub fn release_buffers_off_ui(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            super::split_bridge::release_buffers_off_ui(self);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.release_buffers_off_ui_impl();
    }

    pub(super) fn release_buffers_off_ui_impl(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            self.deferred_refind = false;
        }
        self.reset_fallback_count();
        self.has_pending.set(false);
        remove_file_doc(self.syntax_doc.id());
        let large = self.source.text().len() >= OFF_UI_MIN_BYTES
            || self.source.len() > 512
            || !self.chunks.borrow().is_empty()
            || !matches!(self.slab, Slab::Absent);
        *self.recent.get_mut() = None;
        let chunks: Vec<Arc<HighlightChunk>> = {
            let mut cache = self.chunks.borrow_mut();
            let out = cache.drain().map(|(_, c)| c).collect();
            cache.shrink_to_fit();
            out
        };
        let old_source = std::mem::take(&mut self.source);
        let old_ids = std::mem::take(&mut self.line_ids);
        self.replaced_bands = 0..0;
        let old_slab = std::mem::replace(&mut self.slab, Slab::Absent);
        let old_matches = std::mem::take(&mut self.matches);
        self.heights.clear();
        self.content = Content::Loading;
        if large {
            crate::prepared::drop_off_ui((old_source, old_ids, old_slab, old_matches, chunks));
        }
    }

    pub(super) fn reset_syntax_state(&mut self, floor: usize) {
        #[cfg(target_arch = "wasm32")]
        {
            super::split_bridge::reset_syntax_state(self, floor);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.reset_syntax_state_impl(floor);
    }

    pub(super) fn reset_syntax_state_impl(&mut self, floor: usize) {
        self.last_web_gen.set(rune_kit::syntax::web_ready_generation());
        self.reset_fallback_count();
        self.has_pending.set(false);
        remove_file_doc(self.syntax_doc.id());
        self.content_id = next_content_id();
        *self.recent.get_mut() = None;
        crate::clear_shrink_map(&mut self.chunks.borrow_mut(), floor);
    }

    pub(super) fn adopt_prepared_session(&mut self, prepared: &mut Prepared) {
        if self.syntax_doc.id() != prepared.doc_id {
            self.syntax_doc = FileDocGuard::from_id(prepared.doc_id);
        } else if prepared.session_guard.is_none() && self.content_id != prepared.content_id {
            remove_file_doc(self.syntax_doc.id());
        }
        if let Some(mut lease) = prepared.session_guard.take() {
            lease.disarm();
        }
        self.content_id = prepared.content_id;
    }

    pub(super) fn sync_pending_after_refresh(&mut self, max_pending_c: Option<u32>) {
        let Some(max_c) = max_pending_c else {
            self.has_pending.set(false);
            return;
        };
        let Some(lang) = self.lang else {
            self.has_pending.set(false);
            return;
        };
        // Record epoch before enqueueing so a fast worker completion cannot be missed.
        self.last_hl_epoch.set(settled_epoch());
        self.has_pending.set(true);
        let last_line = ((max_c + 1) * CHUNK_LINES).min(self.source.len().max(1));
        request_settle(
            SessionKey::File(self.syntax_doc.id()),
            lang,
            self.content_id,
            1,
            Some(self.source.text_arc()),
            last_line,
        );
    }

    #[inline]
    pub(super) fn reset_fallback_count(&self) {
        #[cfg(target_arch = "wasm32")]
        self.fallback_count.set(0);
    }

    #[inline]
    pub(super) fn sync_fallback_count(&self, cache: &crate::ChunkMap<u32>) {
        #[cfg(target_arch = "wasm32")]
        self.fallback_count
            .set(cache.values().filter(|ch| ch.is_fallback_auto()).count());
        #[cfg(not(target_arch = "wasm32"))]
        let _ = cache;
    }

    #[inline]
    fn has_fallback_auto_chunks(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.fallback_count.get() > 0
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            false
        }
    }

    /// Web syntax generation scoped to documents that actually hold temporary `Engine::Auto`
    /// fallback chunks, so unrelated RW01 Web Worker completions never invalidate settled files.
    #[inline]
    pub(crate) fn web_syntax_version(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            0
        }
        #[cfg(target_arch = "wasm32")]
        if self.fallback_count.get() > 0 {
            rune_kit::syntax::web_ready_generation()
        } else {
            0
        }
    }

    /// Drops settled `Engine::Auto` fallback chunks and pooled sessions when browser
    /// `highlights.wasm` finishes compiling (`rune_kit::syntax::web_ready_generation` advances).
    pub(super) fn sync_web_syntax_gen(&self) -> bool {
        let ready_gen = rune_kit::syntax::web_ready_generation();
        if self.last_web_gen.get() == ready_gen {
            return false;
        }
        self.last_web_gen.set(ready_gen);
        if !self.has_fallback_auto_chunks() {
            return false;
        }
        self.reset_fallback_count();
        self.has_pending.set(false);
        remove_file_doc(self.syntax_doc.id());
        *self.recent.borrow_mut() = None;
        let mut cache = self.chunks.borrow_mut();
        let had = !cache.is_empty();
        cache.clear();
        had
    }

    /// Whether any cached chunk in this document still holds `LineStatus::Pending` lines, or
    /// settled fallback chunks need upgrading after browser `highlights.wasm` becomes ready.
    pub fn has_pending_highlights(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::has_pending_highlights(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.has_pending_highlights_impl()
    }

    pub(super) fn has_pending_highlights_impl(&self) -> bool {
        self.has_pending.get()
            || (self.last_web_gen.get() != rune_kit::syntax::web_ready_generation()
                && self.has_fallback_auto_chunks())
    }

    pub(super) fn chunk_of_pooled(&self, line: u32) -> Option<Arc<HighlightChunk>> {
        let lang = self.lang?;
        let _ = self.sync_web_syntax_gen();
        let c = line.saturating_sub(1) / CHUNK_LINES;
        {
            let recent = self.recent.borrow();
            if let Some((cached_c, ch)) = recent.as_ref()
                && *cached_c == c
                && !ch.is_pending()
            {
                return Some(Arc::clone(ch));
            }
        }
        let epoch_before = settled_epoch();
        let existing = self.chunks.borrow().get(&c).cloned();
        if let Some(cached) = &existing
            && (!cached.is_pending() || self.last_hl_epoch.get() == epoch_before)
        {
            if !cached.is_pending() {
                *self.recent.borrow_mut() = Some((c, Arc::clone(cached)));
            }
            return Some(Arc::clone(cached));
        }
        let first_n = c * CHUNK_LINES + 1;
        let last_n = ((c + 1) * CHUNK_LINES).min(self.source.len().max(1));
        let built = ui_chunk(
            ChunkQuery {
                key: SessionKey::File(self.syntax_doc.id()),
                lang,
                content_id: self.content_id,
                base_line: 1,
                first: first_n,
                last: last_n,
                source_bytes_hint: self.source.text().len(),
                fallback: existing.as_ref(),
            },
            || self.source.text_arc(),
        );
        if built.is_pending() {
            self.last_hl_epoch.set(epoch_before);
            self.has_pending.set(true);
        }
        {
            let mut cache = self.chunks.borrow_mut();
            crate::insert_chunk(&mut cache, c, Arc::clone(&built), |&k| {
                k.abs_diff(c) <= crate::KEEP_CHUNK_RADIUS
            });
            self.sync_fallback_count(&cache);
            if !built.is_pending() && self.has_pending.get() {
                self.has_pending.set(cache.values().any(|ch| ch.is_pending()));
            }
        }
        *self.recent.borrow_mut() = (!built.is_pending()).then(|| (c, Arc::clone(&built)));
        Some(built)
    }

    /// Whether [`Self::poll_highlights`] has web-upgrade, settled, or recoverable work to run.
    pub fn needs_highlight_poll(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::needs_highlight_poll(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.needs_highlight_poll_impl()
    }

    pub(super) fn needs_highlight_poll_impl(&self) -> bool {
        if self.last_web_gen.get() != rune_kit::syntax::web_ready_generation()
            && self.has_fallback_auto_chunks()
        {
            return true;
        }
        if !self.has_pending.get() {
            return false;
        }
        settled_epoch() != self.last_hl_epoch.get()
            || (!has_job_for(SessionKey::File(self.syntax_doc.id()), self.content_id)
                && queue_has_capacity())
    }

    /// Refreshes cached `Pending` chunks whose lines settled in the background syntax worker.
    /// Returns `true` when at least one chunk changed (bumping `self.rev`).
    pub fn poll_highlights(&mut self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::poll_highlights(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_highlights_impl()
    }

    pub(super) fn poll_highlights_impl(&mut self) -> bool {
        if self.sync_web_syntax_gen() {
            self.rev = self.rev.wrapping_add(1);
            return true;
        }
        if !self.has_pending.get() {
            return false;
        }
        let key = SessionKey::File(self.syntax_doc.id());
        let epoch = settled_epoch();
        let job_live = has_job_for(key, self.content_id);
        let can_recover = !job_live && queue_has_capacity();
        if epoch == self.last_hl_epoch.get() && !can_recover {
            return false;
        }
        let Some(lang) = self.lang else {
            self.has_pending.set(false);
            return false;
        };
        let total = self.source.len().max(1);
        let (vis_lo, vis_hi) = self.mounted_range();
        let vis_c0 = vis_lo.saturating_sub(1) / CHUNK_LINES;
        let vis_c1 = vis_hi.saturating_sub(1) / CHUNK_LINES;

        let mut cache = self.chunks.borrow_mut();
        let pending_keys: Vec<u32> =
            cache.iter().filter_map(|(&c, ch)| ch.is_pending().then_some(c)).collect();
        if pending_keys.is_empty() {
            self.has_pending.set(false);
            self.last_hl_epoch.set(epoch);
            return false;
        }
        let prev_len = cache.len();
        let mut changed = false;
        let mut still_pending = false;
        let mut any_busy = false;
        let mut re_enqueue_last: Option<u32> = None;
        for c in pending_keys {
            let first_n = c * CHUNK_LINES + 1;
            let last_n = ((c + 1) * CHUNK_LINES).min(total);
            let prev = cache.get(&c).map(Arc::as_ref);
            match try_refresh_chunk(key, lang, self.content_id, 1, first_n, last_n, prev) {
                RefreshOutcome::Chunk(fresh) => {
                    let next_pending = fresh.is_pending();
                    if next_pending && !job_live {
                        if (vis_c0..=vis_c1).contains(&c) && worker_available() {
                            match cache.entry(c) {
                                Entry::Occupied(mut e) => {
                                    if !e.get().same_hashes(&fresh) {
                                        e.insert(fresh);
                                        changed = true;
                                    }
                                }
                                Entry::Vacant(v) => {
                                    v.insert(fresh);
                                    changed = true;
                                }
                            }
                            if can_recover {
                                re_enqueue_last = Some(re_enqueue_last.map_or(last_n, |m| m.max(last_n)));
                            }
                            still_pending = true;
                        } else {
                            cache.remove(&c);
                        }
                    } else {
                        match cache.entry(c) {
                            Entry::Occupied(mut e) => {
                                let old = e.get();
                                if !old.same_hashes(&fresh)
                                    || old.is_pending() != next_pending
                                    || old.is_fallback_auto() != fresh.is_fallback_auto()
                                {
                                    e.insert(fresh);
                                    changed = true;
                                }
                            }
                            Entry::Vacant(v) => {
                                v.insert(fresh);
                                changed = true;
                            }
                        }
                        still_pending |= next_pending;
                    }
                }
                RefreshOutcome::Busy => {
                    any_busy = true;
                    still_pending = true;
                }
                RefreshOutcome::Evicted => {
                    if job_live {
                        still_pending = true;
                    } else if (vis_c0..=vis_c1).contains(&c) && worker_available() {
                        if can_recover {
                            re_enqueue_last = Some(re_enqueue_last.map_or(last_n, |m| m.max(last_n)));
                        }
                        still_pending = true;
                    } else {
                        cache.remove(&c);
                    }
                }
            }
        }
        self.sync_fallback_count(&cache);
        let evicted = cache.len() != prev_len;
        drop(cache);
        if changed || evicted {
            *self.recent.get_mut() = None;
        }
        if !any_busy {
            self.last_hl_epoch.set(epoch);
        }
        if let Some(last_line) = re_enqueue_last {
            request_recovery(key, lang, self.content_id, 1, Some(self.source.text_arc()), last_line);
        }
        self.has_pending.set(still_pending);
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
        changed
    }
}
