//! Edge-to-edge background extension for full-screen (`alt_screen`) terminal apps.
//!
//! Paints outer cell background colors from full-width rows into the viewport's fixed inset
//! (`PAD_X` / `pad_y`) and any leftover sub-cell space, including live splitter-drag growth while
//! `terminal_drag_exempt` holds the grid's `pane_size` at the drag-start dimensions and transient
//! resize gaps before the PTY catches up. Runs inside its own `RetainedRegion`
//! (`terminal-edge-region`) pinned to `terminal-viewport` beneath `marks`, `canvas_layer`, and
//! `scrollbar`, using `El::shape_with` so right/bottom fills track the live laid-out viewport size
//! with zero view rebuilds during drags and skip rebuilding when edge colors are unchanged.

use std::hash::{DefaultHasher, Hash, Hasher};

use rune::{El, Shape, Transition, el};
use terminal::{Rgb, TerminalRow, TerminalSnapshot};

use crate::TerminalSurfaceHost;

#[derive(Clone)]
pub(super) struct EdgeIslandCfg {
    pub ws_key: String,
    pub tab_id: String,
    pub pad_x: f32,
    pub pad_y: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub scale: f32,
    pub fit_cols: u16,
    pub vis_rows: u16,
    pub shown: bool,
}

/// Coalesced outer-edge background runs captured by `shape_with` (without retaining the full
/// `TerminalSnapshot`).
struct EdgeRuns {
    pad_x: f32,
    pad_y: f32,
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    cols: u16,
    row_count: usize,
    left: Box<[(u16, u16, Rgb)]>,
    right: Box<[(u16, u16, Rgb)]>,
    top: Box<[(u16, u16, Rgb)]>,
    bottom: Box<[(u16, u16, Rgb)]>,
}

impl EdgeRuns {
    fn is_empty(&self) -> bool {
        self.left.is_empty()
            && self.right.is_empty()
            && self.top.is_empty()
            && self.bottom.is_empty()
    }

    fn to_shape(&self, pane_w: f32, pane_h: f32, paint_scale: f32) -> Shape {
        if !(pane_w > 0.0 && pane_h > 0.0) {
            return Shape::default();
        }
        let scale = if paint_scale > 0.0 {
            paint_scale
        } else if self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        // Tuck 1 device pixel beneath the opaque grid edge to prevent hairline seams at fractional DPI.
        let seam_x = (1.0 / scale).min(self.cell_w * 0.5);
        let seam_y = (1.0 / scale).min(self.cell_h * 0.5);
        let grid_right = self.pad_x + f32::from(self.cols) * self.cell_w;
        let grid_bottom = self.pad_y + (self.row_count as f32) * self.cell_h;
        let cap = self.left.len() + self.right.len() + self.top.len() + self.bottom.len();
        let mut shape = Shape::with_capacity(cap);
        let mut push_rect = |x: f32, y: f32, w: f32, h: f32, color: Rgb| {
            if w > 0.0 && h > 0.0 {
                shape = std::mem::take(&mut shape).rect([x, y, w, h], color.to_rune());
            }
        };

        if self.pad_x > 0.0 {
            let left_w = self.pad_x + seam_x;
            for &(start, end, c) in &self.left {
                let y0 = self.pad_y + f32::from(start) * self.cell_h;
                let y1 = self.pad_y + f32::from(end) * self.cell_h;
                push_rect(0.0, y0, left_w, y1 - y0, c);
            }
        }
        if pane_w > grid_right {
            let right_x = (grid_right - seam_x).max(0.0);
            let right_w = pane_w - right_x;
            for &(start, end, c) in &self.right {
                let y0 = self.pad_y + f32::from(start) * self.cell_h;
                let y1 = self.pad_y + f32::from(end) * self.cell_h;
                push_rect(right_x, y0, right_w, y1 - y0, c);
            }
        }

        let far_right = pane_w.max(grid_right);
        if self.pad_y > 0.0 {
            let h = self.pad_y + seam_y;
            for &(start, end, c) in &self.top {
                let x0 = if start == 0 { 0.0 } else { self.pad_x + f32::from(start) * self.cell_w };
                let x1 = if end == self.cols { far_right } else { self.pad_x + f32::from(end) * self.cell_w };
                push_rect(x0, 0.0, x1 - x0, h, c);
            }
        }
        if pane_h > grid_bottom {
            let y = (grid_bottom - seam_y).max(0.0);
            let h = pane_h - y;
            for &(start, end, c) in &self.bottom {
                let x0 = if start == 0 { 0.0 } else { self.pad_x + f32::from(start) * self.cell_w };
                let x1 = if end == self.cols { far_right } else { self.pad_x + f32::from(end) * self.cell_w };
                push_rect(x0, y, x1 - x0, h, c);
            }
        }
        shape
    }
}

/// Content digest of the outer cell backgrounds that [`build_edge_el`] paints.
/// Returns `0` whenever nothing is extended (normal screen or no full-width colored rows);
/// any non-empty digest has its low bit set so it never collides with `0`.
pub(crate) fn hash_edges(
    snap: &TerminalSnapshot,
    row_offset: u16,
    vis_rows: u16,
    fit_cols: u16,
) -> u64 {
    if !snap.alt_screen {
        return 0;
    }
    let cols = snap.cols.min(fit_cols);
    let rows = visible_rows(snap, row_offset, vis_rows);
    if cols == 0 || rows.is_empty() {
        return 0;
    }
    let mut h = DefaultHasher::new();
    let mut any = false;
    (cols, rows.len()).hash(&mut h);
    let last_idx = rows.len() - 1;
    for (i, row) in rows.iter().enumerate() {
        let edges = row_edge_colors(row, cols);
        edges.hash(&mut h);
        if edges.is_some() {
            any = true;
            if i == 0 || i == last_idx {
                for_each_horiz_run(row, cols, |start, end, color| {
                    (start, end, color).hash(&mut h);
                });
            }
        }
    }
    if any { h.finish() | 1 } else { 0 }
}

/// Builds the live edge-fill layer for `terminal-edge-region`.
#[inline(never)]
pub(super) fn build_edge_island_dyn(host: &dyn TerminalSurfaceHost, cfg: &EdgeIslandCfg) -> El {
    let pane = host.terminal_untracked();
    let Some(tab) = pane
        .workspaces
        .get(&cfg.ws_key)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == cfg.tab_id))
    else {
        return empty_el("terminal-edge-live");
    };
    // Match `build_screen_island_dyn`'s `snapshot()` call when shown: this island precedes the
    // screen island in tree order, so pulling a pending `Show` frame here keeps both in sync.
    let snap = if cfg.shown {
        tab.session.snapshot()
    } else {
        tab.session.peek()
    };
    let row_offset = crate::retained::visible_row_offset(&snap, cfg.vis_rows);
    tab.retained
        .last_edge_hash
        .set(hash_edges(&snap, row_offset, cfg.vis_rows, cfg.fit_cols));
    build_edge_el("terminal-edge-live", &snap, cfg, row_offset)
}

/// Builds the inert, full-viewport edge-fill element (shared by the retained and a11y paths).
#[inline(never)]
pub(super) fn build_edge_el(
    key: &'static str,
    snap: &TerminalSnapshot,
    cfg: &EdgeIslandCfg,
    row_offset: u16,
) -> El {
    let base = empty_el(key);
    if !snap.alt_screen {
        return base;
    }
    let cols = snap.cols.min(cfg.fit_cols);
    let rows = visible_rows(snap, row_offset, cfg.vis_rows);
    if cols == 0 || rows.is_empty() {
        return base;
    }

    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut left_run: Option<(u16, Rgb)> = None;
    let mut right_run: Option<(u16, Rgb)> = None;
    let mut top_covered = false;
    let mut bottom_covered = false;
    let last_idx = rows.len() - 1;
    let row_count_u16 = rows.len() as u16;

    for (i, row) in rows.iter().enumerate() {
        let edges = row_edge_colors(row, cols);
        if i == 0 {
            top_covered = edges.is_some();
        }
        if i == last_idx {
            bottom_covered = edges.is_some();
        }
        let (l, r) = match edges {
            Some((l, r)) => (Some(l), Some(r)),
            None => (None, None),
        };
        let row_u16 = i as u16;
        if cfg.pad_x > 0.0 {
            step_vert_run(&mut left_run, row_u16, l, |s, e, c| left.push((s, e, c)));
        }
        step_vert_run(&mut right_run, row_u16, r, |s, e, c| right.push((s, e, c)));
    }
    if cfg.pad_x > 0.0 && let Some((start, c)) = left_run {
        left.push((start, row_count_u16, c));
    }
    if let Some((start, c)) = right_run {
        right.push((start, row_count_u16, c));
    }

    let mut top = Vec::new();
    if top_covered && cfg.pad_y > 0.0 {
        for_each_horiz_run(&rows[0], cols, |s, e, c| top.push((s, e, c)));
    }
    let mut bottom = Vec::new();
    if bottom_covered {
        for_each_horiz_run(&rows[last_idx], cols, |s, e, c| bottom.push((s, e, c)));
    }

    let runs = EdgeRuns {
        pad_x: cfg.pad_x,
        pad_y: cfg.pad_y,
        cell_w: cfg.cell_w,
        cell_h: cfg.cell_h,
        scale: cfg.scale,
        cols,
        row_count: rows.len(),
        left: left.into_boxed_slice(),
        right: right.into_boxed_slice(),
        top: top.into_boxed_slice(),
        bottom: bottom.into_boxed_slice(),
    };
    if runs.is_empty() {
        return base;
    }
    base.instant_changes()
        .transition(Transition::none())
        .shape_with(move |[w, h], scale| runs.to_shape(w, h, scale))
}

fn empty_el(key: &'static str) -> El {
    el().key(key).w_full().h_full().a11y_hidden().inert()
}

fn visible_rows(
    snap: &TerminalSnapshot,
    row_offset: u16,
    vis_rows: u16,
) -> &[std::sync::Arc<TerminalRow>] {
    let start = usize::from(row_offset).min(snap.screen_rows.len());
    let rest = &snap.screen_rows[start..];
    &rest[..rest.len().min(usize::from(vis_rows.max(1)))]
}

/// Returns `(left, right)` cell background colors when every column in `0..cols` carries an
/// explicit background color (so partial highlights such as search matches or `less`'s `(END)`
/// badge never bleed into the margin).
fn row_edge_colors(row: &TerminalRow, cols: u16) -> Option<(Rgb, Rgb)> {
    let mut covered = 0u16;
    let mut first = None;
    for span in &*row.bg_spans {
        if span.start_col >= cols {
            break;
        }
        let color = span.color?;
        if span.start_col > covered {
            return None;
        }
        let left = *first.get_or_insert(color);
        covered = span.end_col.min(cols);
        if covered == cols {
            return Some((left, color));
        }
    }
    None
}

fn step_vert_run(
    run: &mut Option<(u16, Rgb)>,
    row: u16,
    color: Option<Rgb>,
    mut emit: impl FnMut(u16, u16, Rgb),
) {
    match (*run, color) {
        (Some((_, prev)), Some(next)) if prev == next => {}
        (Some((start, prev)), next) => {
            emit(start, row, prev);
            *run = next.map(|c| (row, c));
        }
        (None, Some(next)) => *run = Some((row, next)),
        (None, None) => {}
    }
}

/// Visits contiguous explicit-background runs in `0..cols`, merging spans split only by selection.
fn for_each_horiz_run(row: &TerminalRow, cols: u16, mut emit: impl FnMut(u16, u16, Rgb)) {
    let mut cur: Option<(u16, u16, Rgb)> = None;
    for span in &*row.bg_spans {
        if span.start_col >= cols {
            break;
        }
        let Some(color) = span.color else { continue };
        let start = span.start_col;
        let end = span.end_col.min(cols);
        if end <= start {
            continue;
        }
        match cur {
            Some((s, e, prev)) if e == start && prev == color => cur = Some((s, end, prev)),
            Some((s, e, prev)) => {
                emit(s, e, prev);
                cur = Some((start, end, color));
            }
            None => cur = Some((start, end, color)),
        }
    }
    if let Some((s, e, prev)) = cur {
        emit(s, e, prev);
    }
}
