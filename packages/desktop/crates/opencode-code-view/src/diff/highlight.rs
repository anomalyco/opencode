//! Incremental [`SyntaxSessionPool`](rune_kit::syntax::SyntaxSessionPool)-backed highlighting for
//! [`DiffDocState`].

use std::sync::Arc;

use rune_kit::diff::Side;

use super::state::{DiffDocState, hunk_end, hunk_first};
use crate::highlight::{
    ChunkQuery, RefreshOutcome, SessionKey, has_any_diff_job, has_job_for, next_content_id,
    prewarm_diff_chunk, queue_has_capacity, remove_diff_doc, request_recovery, request_settle,
    settled_epoch, try_refresh_chunk, ui_chunk, worker_available,
};
use crate::{CHUNK_LINES, HighlightChunk, lang_for_path};

/// Maximum line span padded with empty lines when `full_texts` is not loaded for a diff file.
/// Kept at 16,384 lines so sparse diffs cannot allocate a single multi-tens-of-MiB session past
/// the 12 MiB pool cap; unloaded gap lines carry no multiline lexer context.
const MAX_SPARSE_DIFF_LINES: u32 = 16_384;

impl DiffDocState {
    pub(super) fn reset_syntax_state(&mut self, floor: usize) {
        self.has_pending.set(false);
        remove_diff_doc(self.syntax_doc.id());
        self.content_id = next_content_id();
        crate::clear_shrink_map(&mut self.chunks.borrow_mut(), floor);
    }

    /// Invalidates pooled diff sessions after `attach_file_text` while keeping existing cached
    /// chunks as colored `pending = true` fallbacks for affected paths (and untouched for
    /// unaffected files) so expanding review gaps does not flash plain text.
    pub(super) fn invalidate_syntax_for_paths(&mut self, changed_path: &str, evicted: &[String]) {
        remove_diff_doc(self.syntax_doc.id());
        self.content_id = next_content_id();
        let mut any_pending = false;
        {
            let mut cache = self.chunks.borrow_mut();
            for (&(f, _, _), chunk) in cache.iter_mut() {
                let affected = self.files.get(f as usize).is_some_and(|file| {
                    let fp = file.path();
                    fp == changed_path || evicted.iter().any(|e| e == fp)
                });
                if affected {
                    if !chunk.is_pending() {
                        *chunk = chunk.as_pending();
                    }
                    any_pending = true;
                } else if chunk.is_pending() {
                    any_pending = true;
                }
            }
        }
        if any_pending {
            self.last_hl_epoch.set(settled_epoch().wrapping_sub(1));
        }
        self.has_pending.set(any_pending);
    }

    /// Whether any cached chunk in this diff document still holds `LineStatus::Pending` lines.
    pub fn has_pending_highlights(&self) -> bool {
        self.has_pending.get()
    }

    fn side_bounds(&self, f: usize, side: Side) -> Option<(u32, u32, bool)> {
        let file = self.files.get(f)?;
        let full = self.full_texts.get(file.path());
        let has_full = full.is_some();
        let non_empty = |h: &&rune_kit::diff::Hunk| match side {
            Side::Old => h.old_count > 0,
            Side::New => h.new_count > 0,
        };
        let first_hunk = file.hunks.iter().find(non_empty).map(|h| hunk_first(h, side));
        let last_hunk = file
            .hunks
            .iter()
            .rev()
            .find(non_empty)
            .map(|h| hunk_end(h, side).saturating_sub(1));
        let last_full = full.and_then(|src| {
            let gap = self.gaps.get(f)?.last()?;
            let tail = src.len().saturating_add(1).saturating_sub(gap.new);
            let side_start = if side == Side::Old { gap.old } else { gap.new };
            Some(side_start.saturating_add(tail).saturating_sub(1))
        });
        let end = last_hunk.unwrap_or(0).max(last_full.unwrap_or(0));
        if end == 0 {
            return None;
        }
        let base = if has_full { 1 } else { first_hunk.unwrap_or(1).max(1) };
        (base <= end).then_some((base, end, has_full))
    }

    fn build_side_source(&self, f: usize, side: Side, base: u32, end: u32) -> Arc<String> {
        let mut total = 0usize;
        for m in base..=end {
            total = total.saturating_add(self.side_line(f, side, m).map_or(0, str::len) + 1);
        }
        let mut buf = String::with_capacity(total.saturating_sub(1));
        for m in base..=end {
            if m > base {
                buf.push('\n');
            }
            if let Some(line) = self.side_line(f, side, m) {
                buf.push_str(line);
            }
        }
        Arc::new(buf)
    }

    fn is_sparse_unloaded(base: u32, end: u32, has_full: bool) -> bool {
        !has_full && end.saturating_sub(base) > MAX_SPARSE_DIFF_LINES
    }

    fn highlight_isolated_chunk(&self, lang: &'static str, f: usize, side: Side, first: u32, last: u32) -> Arc<HighlightChunk> {
        let src = self.build_side_source(f, side, first, last);
        let count = last.saturating_sub(first).saturating_add(1);
        HighlightChunk::from_source(Some(lang), &src, 1, count)
    }

    pub(super) fn prewarm_visible_chunks_pooled(&mut self) {
        let mut seen = Vec::new();
        let mut pending_targets: Vec<(SessionKey, &'static str, u32, u32)> = Vec::new();
        let doc_id = self.syntax_doc.id();
        let content_id = self.content_id;
        let epoch_before = settled_epoch();

        for &r in self.rows.iter().take(96) {
            let f = r.file();
            let Some(lang) = lang_for_path(self.files[f].path()) else { continue };
            for side in [Side::Old, Side::New] {
                let Some(n) = self.row_line(r, side) else { continue };
                let c = n.saturating_sub(1) / CHUNK_LINES;
                let key = (f as u32, side, c);
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                let first_n = c * CHUNK_LINES + 1;
                let last_n = (c + 1) * CHUNK_LINES;
                let built = match self.side_bounds(f, side) {
                    None => HighlightChunk::empty(CHUNK_LINES as usize, false),
                    Some((base, end, has_full)) if Self::is_sparse_unloaded(base, end, has_full) => {
                        self.highlight_isolated_chunk(lang, f, side, first_n, last_n)
                    }
                    Some((base, end, _)) => {
                        let skey = SessionKey::Diff { doc: doc_id, file: f as u32, side };
                        let ch = prewarm_diff_chunk(skey, lang, content_id, base, first_n, last_n, || {
                            self.build_side_source(f, side, base, end)
                        });
                        if ch.is_pending() {
                            let capped = last_n.min(end);
                            if let Some(slot) = pending_targets.iter_mut().find(|t| t.0 == skey) {
                                slot.3 = slot.3.max(capped);
                            } else {
                                pending_targets.push((skey, lang, base, capped));
                            }
                        }
                        ch
                    }
                };
                self.chunks.borrow_mut().insert(key, built);
            }
        }
        if !pending_targets.is_empty() {
            self.last_hl_epoch.set(epoch_before);
            self.has_pending.set(true);
            for (skey, lang, base, last_line) in pending_targets {
                request_settle(skey, lang, content_id, base, None, last_line);
            }
        }
    }

    pub(super) fn chunk_of_pooled(&self, f: usize, side: Side, n: u32) -> Option<Arc<HighlightChunk>> {
        let lang = lang_for_path(self.files.get(f)?.path())?;
        let c = n.saturating_sub(1) / CHUNK_LINES;
        let key = (f as u32, side, c);
        let epoch_before = settled_epoch();
        let existing = self.chunks.borrow().get(&key).cloned();
        if let Some(cached) = &existing
            && (!cached.is_pending() || self.last_hl_epoch.get() == epoch_before)
        {
            return Some(Arc::clone(cached));
        }
        let first_n = c * CHUNK_LINES + 1;
        let last_n = (c + 1) * CHUNK_LINES;
        let built = match self.side_bounds(f, side) {
            None => HighlightChunk::empty(CHUNK_LINES as usize, false),
            Some((base, end, has_full)) if Self::is_sparse_unloaded(base, end, has_full) => {
                self.highlight_isolated_chunk(lang, f, side, first_n, last_n)
            }
            Some((base, end, _)) => {
                let hint = self
                    .full_texts
                    .get(self.files[f].path())
                    .map_or(0, |src| src.text().len());
                ui_chunk(
                    ChunkQuery {
                        key: SessionKey::Diff { doc: self.syntax_doc.id(), file: f as u32, side },
                        lang,
                        content_id: self.content_id,
                        base_line: base,
                        first: first_n,
                        last: last_n,
                        source_bytes_hint: hint,
                        fallback: existing.as_ref(),
                    },
                    || self.build_side_source(f, side, base, end),
                )
            }
        };
        if built.is_pending() {
            self.last_hl_epoch.set(epoch_before);
            self.has_pending.set(true);
        }
        let mut cache = self.chunks.borrow_mut();
        crate::insert_chunk(&mut cache, key, Arc::clone(&built), |&(kf, _, kc)| {
            kf == f as u32 && kc.abs_diff(c) <= crate::KEEP_CHUNK_RADIUS
        });
        if !built.is_pending() && self.has_pending.get() {
            self.has_pending.set(cache.values().any(|ch| ch.is_pending()));
        }
        Some(built)
    }

    fn is_chunk_near_viewport(&self, f: u32, c: u32) -> bool {
        if self.only.is_some_and(|only| only == f as usize) && self.visible_rows.is_empty() {
            return true;
        }
        let range = if self.visible_rows.is_empty() {
            0..self.rows.len().min(96)
        } else {
            self.visible_rows.start.min(self.rows.len())..self.visible_rows.end.min(self.rows.len())
        };
        for &r in &self.rows[range] {
            if r.file() as u32 != f {
                continue;
            }
            for side in [Side::Old, Side::New] {
                if let Some(ln) = self.row_line(r, side)
                    && (ln.saturating_sub(1) / CHUNK_LINES).abs_diff(c) <= 1
                {
                    return true;
                }
            }
        }
        false
    }

    /// Refreshes cached `Pending` diff chunks settled by the background syntax worker.
    /// Returns `true` when at least one chunk changed (bumping `self.rev`).
    pub fn poll_highlights(&mut self) -> bool {
        if !self.has_pending.get() {
            return false;
        }
        let doc_id = self.syntax_doc.id();
        let content_id = self.content_id;
        let epoch = settled_epoch();
        if epoch == self.last_hl_epoch.get()
            && (has_any_diff_job(doc_id, content_id) || !queue_has_capacity())
        {
            return false;
        }
        let pending_keys: Vec<(u32, Side, u32)> = self
            .chunks
            .borrow()
            .iter()
            .filter_map(|(&k, ch)| ch.is_pending().then_some(k))
            .collect();
        if pending_keys.is_empty() {
            self.has_pending.set(false);
            self.last_hl_epoch.set(epoch);
            return false;
        }
        let mut changed = false;
        let mut still_pending = false;
        let mut any_busy = false;
        let mut re_enqueue: Vec<(usize, Side, &'static str, u32, u32, u32)> = Vec::new();
        {
            let mut cache = self.chunks.borrow_mut();
            for key @ (f, side, c) in pending_keys {
                let fi = f as usize;
                let Some(lang) = self.files.get(fi).and_then(|file| lang_for_path(file.path())) else {
                    cache.remove(&key);
                    continue;
                };
                let Some((base, end, has_full)) = self.side_bounds(fi, side) else {
                    cache.remove(&key);
                    continue;
                };
                if Self::is_sparse_unloaded(base, end, has_full) {
                    cache.remove(&key);
                    continue;
                }
                let first_n = c * CHUNK_LINES + 1;
                let last_n = (c + 1) * CHUNK_LINES;
                let skey = SessionKey::Diff { doc: doc_id, file: f, side };
                let job_live = has_job_for(skey, content_id);
                let prev = cache.get(&key).map(Arc::as_ref);
                match try_refresh_chunk(skey, lang, content_id, base, first_n, last_n, prev) {
                    RefreshOutcome::Chunk(fresh) => {
                        let next_pending = fresh.is_pending();
                        if next_pending && !job_live {
                            if self.is_chunk_near_viewport(f, c) && worker_available() {
                                if cache.get(&key).is_none_or(|old| !old.same_hashes(&fresh)) {
                                    cache.insert(key, fresh);
                                    changed = true;
                                }
                                if queue_has_capacity() {
                                    let capped = last_n.min(end);
                                    if let Some(slot) = re_enqueue.iter_mut().find(|r| r.0 == fi && r.1 == side) {
                                        slot.5 = slot.5.max(capped);
                                    } else {
                                        re_enqueue.push((fi, side, lang, base, end, capped));
                                    }
                                }
                                still_pending = true;
                            } else {
                                cache.remove(&key);
                            }
                        } else {
                            let differs = cache.get(&key).is_none_or(|old| {
                                !old.same_hashes(&fresh) || old.is_pending() != next_pending
                            });
                            if differs {
                                cache.insert(key, fresh);
                                changed = true;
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
                        } else if self.is_chunk_near_viewport(f, c) && worker_available() {
                            if queue_has_capacity() {
                                let capped = last_n.min(end);
                                if let Some(slot) = re_enqueue.iter_mut().find(|r| r.0 == fi && r.1 == side) {
                                    slot.5 = slot.5.max(capped);
                                } else {
                                    re_enqueue.push((fi, side, lang, base, end, capped));
                                }
                            }
                            still_pending = true;
                        } else {
                            cache.remove(&key);
                        }
                    }
                }
            }
        }
        if !any_busy {
            self.last_hl_epoch.set(epoch);
        }
        for (fi, side, lang, base, end, capped) in re_enqueue {
            if !queue_has_capacity() {
                break;
            }
            let src = self.build_side_source(fi, side, base, end);
            request_recovery(
                SessionKey::Diff { doc: doc_id, file: fi as u32, side },
                lang,
                content_id,
                base,
                Some(src),
                capped,
            );
        }
        self.has_pending.set(still_pending);
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
        changed
    }
}