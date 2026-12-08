//! Memory accounting and rebuildable-cache eviction helpers for [`CodeDocState`].
//!
//! Hidden file tabs drop cached syntax-highlight chunks and folded Find slabs while keeping
//! their raw source text intact so switching back stays instant (only the visible viewport's
//! 128-line chunk re-highlights, in `< 1 ms`). Large evicted or closed buffers drop on the
//! shared off-UI background worker ([`crate::drop_off_ui`]).

use std::ops::Range;
use std::sync::Arc;

use super::state::{CodeDocState, Content, Slab};
use crate::HighlightChunk;

/// Minimum estimated heap bytes before handing dropped buffers to the off-UI drop worker.
const OFF_UI_MIN_BYTES: usize = 64 * 1024;

impl CodeDocState {
    /// Whether any 128-line syntax highlight chunk is currently cached.
    pub fn has_cached_highlights(&self) -> bool {
        !self.chunks.borrow().is_empty()
    }

    /// Approximate heap bytes held by cached 128-line syntax highlight chunks and map buckets.
    pub fn highlight_bytes(&self) -> usize {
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

    /// Approximate heap bytes held by a ready folded Find slab (lowercased copy + row ends).
    pub fn find_slab_bytes(&self) -> usize {
        if matches!(self.slab, Slab::Ready(_)) {
            self.source
                .text()
                .len()
                .saturating_add((self.source.len() as usize).saturating_mul(std::mem::size_of::<usize>()))
        } else {
            0
        }
    }

    /// Approximate heap bytes held by this document (source text, line index, line IDs,
    /// cached highlight chunks, Find slab, and active Find matches).
    pub fn resident_bytes(&self) -> usize {
        let lines = self.source.len() as usize;
        let line_tables = lines.saturating_mul(
            std::mem::size_of::<(u32, u32)>() + std::mem::size_of::<u64>(),
        );
        let match_bytes = self
            .matches
            .capacity()
            .saturating_mul(std::mem::size_of::<(u32, Range<usize>)>());
        self.source
            .text()
            .len()
            .saturating_add(line_tables)
            .saturating_add(self.highlight_bytes())
            .saturating_add(self.find_slab_bytes())
            .saturating_add(match_bytes)
    }

    /// Drops all cached 128-line syntax highlight chunks and shrinks the map to `0` buckets,
    /// keeping `source`, `line_ids`, selection, scroll, and `rev` intact so switching back to
    /// this tab stays instant (only the visible viewport re-lexes lazily). Returns `true` if
    /// anything was freed.
    pub fn clear_highlights_off_ui(&mut self) -> bool {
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

    /// Releases a ready or in-flight folded Find slab while keeping `matches` and
    /// `by_line_matches` intact. Re-showing the file calls `prepare_slab` to refold off-UI;
    /// editing the Find query also lazily rebuilds via `Slab::ready`. Returns `true` if dropped.
    pub fn drop_find_slab_off_ui(&mut self) -> bool {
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

    /// Moves all heavy `Send` buffers (`source`, `line_ids`, `row_keys`, `chunks`, `slab`, and
    /// Find matches) onto the background drop worker when large, resetting this doc to empty
    /// `Loading` state before removal.
    pub fn release_buffers_off_ui(&mut self) {
        let large = self.source.text().len() >= OFF_UI_MIN_BYTES
            || self.source.len() > 512
            || !self.chunks.borrow().is_empty()
            || !matches!(self.slab, Slab::Absent);
        let chunks: Vec<Arc<HighlightChunk>> = {
            let mut cache = self.chunks.borrow_mut();
            let out = cache.drain().map(|(_, c)| c).collect();
            cache.shrink_to_fit();
            out
        };
        let old_source = std::mem::take(&mut self.source);
        let old_ids = std::mem::replace(&mut self.line_ids, Arc::from([]));
        let old_keys = std::mem::replace(&mut self.row_keys, Arc::from([]));
        let old_slab = std::mem::replace(&mut self.slab, Slab::Absent);
        let old_matches = (
            std::mem::take(&mut self.matches),
            std::mem::take(&mut self.by_line_matches),
        );
        self.heights.clear();
        self.content = Content::Loading;
        if large {
            crate::prepared::drop_off_ui((old_source, old_ids, old_keys, old_slab, old_matches, chunks));
        }
    }
}
