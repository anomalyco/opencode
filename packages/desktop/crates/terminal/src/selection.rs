//! Selection operations and selection text/HTML formatting for [`VtCore`].

#![forbid(unsafe_code)]

use crate::core::{SnapshotDirty, VtCore};
use crate::ghostty::{PointCoordSpace, SelectionFormat};
use crate::types::{GridPoint, SelectionOp};

struct SelectionPoints {
    start: (u16, u32),
    end: (u16, u32),
    rectangular: bool,
}

impl VtCore {
    pub fn select(&mut self, op: SelectionOp) {
        self.snapshot_dirty = SnapshotDirty::Dirty;
        match op {
            SelectionOp::Clear => {
                self.term.clear_selection();
                self.has_selection = false;
            }
            SelectionOp::All => {
                if self.term.select_all() {
                    self.has_selection = true;
                }
            }
            SelectionOp::Word(pt) => {
                const WORD_BOUNDARIES: &[char] = &[
                    ' ', '\t', '\'', '"', ';', ':', ',', '(', ')', '[', ']', '{', '}', '<', '>',
                    '|', '&', '!', '?', '`', '$',
                ];
                if self.term.select_word(pt, WORD_BOUNDARIES) {
                    self.has_selection = true;
                }
            }
            SelectionOp::Line(pt) => {
                if self.term.select_line(pt) {
                    self.has_selection = true;
                }
            }
            SelectionOp::Range {
                start,
                end,
                rectangular,
            } => {
                if self.term.select_range(start, end, rectangular) {
                    self.has_selection = true;
                }
            }
            SelectionOp::Extend(to) => {
                let (Some(sel), Some(p)) = (self.selection_points(), self.screen_point(to)) else {
                    return;
                };
                let at = |q: (u16, u32)| (q.1, q.0);
                let (first, last) = if at(sel.start) <= at(sel.end) {
                    (sel.start, sel.end)
                } else {
                    (sel.end, sel.start)
                };
                let anchor = if at(p) < at(first) { last } else { first };
                self.select(SelectionOp::Range {
                    start: GridPoint::Screen {
                        col: anchor.0,
                        row: anchor.1,
                    },
                    end: GridPoint::Screen { col: p.0, row: p.1 },
                    rectangular: sel.rectangular,
                });
            }
            SelectionOp::Nudge { dx, dy } => {
                let Some(sel) = self.selection_points() else {
                    return;
                };
                let cols = self.term.cols();
                let bar = self.term.scrollbar().unwrap_or_default();
                let (cols, total) = (i64::from(cols.max(1)), (bar.total as i64).max(1));
                let cell = (i64::from(sel.end.1) * cols
                    + i64::from(sel.end.0)
                    + i64::from(dx)
                    + i64::from(dy) * cols)
                    .clamp(0, total * cols - 1);
                let end = GridPoint::Screen {
                    col: (cell % cols) as u16,
                    row: (cell / cols) as u32,
                };
                self.select(SelectionOp::Range {
                    start: GridPoint::Screen {
                        col: sel.start.0,
                        row: sel.start.1,
                    },
                    end,
                    rectangular: sel.rectangular,
                });
            }
        }
    }

    /// The selection's two ends as (column, row from the top of the scrollback), and whether
    /// it's a block.
    fn selection_points(&self) -> Option<SelectionPoints> {
        if !self.has_selection {
            return None;
        }
        let sel = self.term.selection()?;
        let start = sel.start().point(PointCoordSpace::Screen)?;
        let end = sel.end().point(PointCoordSpace::Screen)?;
        Some(SelectionPoints {
            start: (start.x, start.y),
            end: (end.x, end.y),
            rectangular: sel.is_rectangle(),
        })
    }

    fn screen_point(&self, p: GridPoint) -> Option<(u16, u32)> {
        let coord = self.term.grid_ref(p)?.point(PointCoordSpace::Screen)?;
        Some((coord.x, coord.y))
    }

    pub fn selected_text(&self) -> Option<String> {
        self.selection_as(SelectionFormat::Plain)
    }

    /// The selection as HTML, its colours and styles inline, for pasting into documents.
    pub fn selected_html(&self) -> Option<String> {
        self.selection_as(SelectionFormat::Html)
    }

    fn selection_as(&self, format: SelectionFormat) -> Option<String> {
        if !self.has_selection {
            return None;
        }
        let sel = self.term.selection()?;
        // A line the terminal wrapped copies as the one line the program wrote.
        let text = sel.format(format, true, true)?.to_string_lossy();
        (!text.is_empty()).then_some(text)
    }
}
