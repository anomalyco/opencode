//! Finding text in a terminal's screen and scrollback, on libghostty-vt's own search
//! (`vt/search.h`): it follows the live screens through output, resizes, reflow, the alternate
//! screen and scrollback pruning, so the worker only sets the needle, moves the selected match
//! and reads the matches in view with each snapshot.

#![forbid(unsafe_code)]

use crate::core::{CachedFind, FindCacheKey, SnapshotDirty, VtCore};
use crate::ghostty::{PointCoordSpace, SelectionRef};
use crate::types::{FindHit, FindView};

impl VtCore {
    /// Starts finding `needle` (ASCII letters match either case), or stops with `None` or "".
    pub fn find(&mut self, needle: Option<&str>) {
        let had_find_heap = self.last_find.take().is_some_and(|c| c.view.hits.capacity() > 0);
        let prev_scratch = self.term.search_scratch_bytes();
        self.snapshot_dirty = SnapshotDirty::Dirty;
        if self.term.find_set_needle(needle) {
            // The newest match is the one to show first, as a find bar opened at the prompt does.
            self.find_step(true);
        }
        if had_find_heap || self.term.search_scratch_bytes() != prev_scratch {
            self.cache_bytes_dirty = true;
        }
    }

    /// Selects the next match toward older output (`older`) or toward newer, wrapping around,
    /// and scrolls it into view.
    pub fn find_step(&mut self, older: bool) {
        if self.term.find_select(older) {
            if self.last_find.take().is_some_and(|c| c.view.hits.capacity() > 0) {
                self.cache_bytes_dirty = true;
            }
            self.snapshot_dirty = SnapshotDirty::Dirty;
        }
    }

    /// What the find bar and the highlights show, caught up with the terminal; `None` while not
    /// finding.
    pub(crate) fn find_view(
        &mut self,
        cols: u16,
        rows: u16,
        scroll_offset: u64,
        scroll_total: u64,
    ) -> Option<FindView> {
        let Some(search_gen) = self.term.find_gen() else {
            if self.last_find.take().is_some_and(|c| c.view.hits.capacity() > 0) {
                self.cache_bytes_dirty = true;
            }
            return None;
        };
        let key = FindCacheKey {
            written: self.written,
            search_gen,
            grid_gen: self.grid_gen,
            cols,
            rows,
            scroll_offset,
            scroll_total,
        };
        if let Some(cached) = &self.last_find
            && cached.key == key
        {
            return Some(cached.view.clone());
        }
        let prev_find_cap = self.last_find.as_ref().map_or(0, |c| c.view.hits.capacity());
        let prev_scratch = self.term.search_scratch_bytes();
        let Some(snap) = self.term.find_snapshot(
            self.written,
            self.grid_gen,
            cols,
            rows,
            scroll_offset,
            scroll_total,
        ) else {
            if prev_find_cap > 0 || self.term.search_scratch_bytes() != prev_scratch {
                self.cache_bytes_dirty = true;
            }
            self.last_find = None;
            return None;
        };
        let bounds = |sel: SelectionRef<'_>| {
            let a = sel.start().point(PointCoordSpace::Viewport)?;
            let b = sel.end().point(PointCoordSpace::Viewport)?;
            Some(((a.x, a.y), (b.x, b.y)))
        };
        let chosen = snap.selected_match().and_then(bounds);
        let mut hits = Vec::new();
        for m in snap.viewport_matches() {
            let Some((a, b)) = bounds(m) else {
                continue;
            };
            let is_selected = chosen == Some((a, b));
            for y in a.1..=b.1.min(u32::from(rows).saturating_sub(1)) {
                let start = if y == a.1 { a.0 } else { 0 };
                let end = if y == b.1 { b.0 } else { cols.saturating_sub(1) };
                hits.push(FindHit {
                    row: y as u16,
                    start,
                    end,
                    selected: is_selected,
                });
            }
        }
        let complete = snap.is_complete();
        let view = FindView {
            total: snap.total(),
            selected: snap.selected_index(),
            hits,
        };
        let next_find = complete.then(|| CachedFind { key, view: view.clone() });
        let next_find_cap = next_find.as_ref().map_or(0, |c| c.view.hits.capacity());
        self.last_find = next_find;
        if next_find_cap != prev_find_cap || self.term.search_scratch_bytes() != prev_scratch {
            self.cache_bytes_dirty = true;
        }
        Some(view)
    }
}
