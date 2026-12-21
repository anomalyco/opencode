//! Finding text in a terminal's screen and scrollback, on libghostty-vt's own search
//! (`vt/search.h`): it follows the live screens through output, resizes, reflow, the alternate
//! screen and scrollback pruning, so the worker only sets the needle, moves the selected match
//! and reads the matches in view with each snapshot.

#![forbid(unsafe_code)]

use crate::core::{SnapshotDirty, VtCore};
use crate::ghostty::{PointCoordSpace, SelectionRef};
use crate::types::{FindHit, FindView};

impl VtCore {
    /// Starts finding `needle` (ASCII letters match either case), or stops with `None` or "".
    pub fn find(&mut self, needle: Option<&str>) {
        self.snapshot_dirty = SnapshotDirty::Dirty;
        if self.term.find_set_needle(needle) {
            // The newest match is the one to show first, as a find bar opened at the prompt does.
            self.find_step(true);
        }
    }

    /// Selects the next match toward older output (`older`) or toward newer, wrapping around,
    /// and scrolls it into view.
    pub fn find_step(&mut self, older: bool) {
        if self.term.find_select(older) {
            self.snapshot_dirty = SnapshotDirty::Dirty;
        }
    }

    /// What the find bar and the highlights show, caught up with the terminal; `None` while not
    /// finding.
    pub(crate) fn find_view(&mut self, cols: u16, rows: u16) -> Option<FindView> {
        let snap = self.term.find_snapshot()?;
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
        Some(FindView {
            total: snap.total(),
            selected: snap.selected_index(),
            hits,
        })
    }
}
