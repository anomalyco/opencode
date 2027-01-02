//! Edge-to-edge background extension for full-screen (`alt_screen`) terminal apps.
//!
//! Paints outer cell background colors from full-width rows into the viewport's fixed inset
//! (`PAD_X` / `pad_y`) and any leftover sub-cell space (including transient resize gaps before the
//! PTY catches up). Runs inside its own fixed-footprint `RetainedRegion` (`terminal-edge-region`)
//! mounted beneath `marks`, `canvas_layer`, and `scrollbar`, so it never overflows the screen
//! island's bounds and skips rebuilding when edge colors are unchanged.

use std::hash::{DefaultHasher, Hash, Hasher};

use rune::{El, Shape, Transition, el};
use terminal::{Rgb, TerminalRow, TerminalSnapshot};

use crate::TerminalSurfaceHost;

#[derive(Clone)]
pub(super) struct EdgeIslandCfg {
    pub ws_key: String,
    pub tab_id: String,
    pub pane_w: f32,
    pub pane_h: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub scale: f32,
    pub fit_cols: u16,
    pub vis_rows: u16,
    pub shown: bool,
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
        return empty_el("terminal-edge-live", cfg);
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
    let base = empty_el(key, cfg);
    if !snap.alt_screen {
        return base;
    }
    let cols = snap.cols.min(cfg.fit_cols);
    let rows = visible_rows(snap, row_offset, cfg.vis_rows);
    if cols == 0 || rows.is_empty() {
        return base;
    }

    let scale = if cfg.scale > 0.0 { cfg.scale } else { 1.0 };
    // Tuck 1 device pixel beneath the opaque grid edge to prevent hairline seams at fractional DPI.
    let seam_x = (1.0 / scale).min(cfg.cell_w * 0.5);
    let seam_y = (1.0 / scale).min(cfg.cell_h * 0.5);
    let grid_right = cfg.pad_x + f32::from(cols) * cfg.cell_w;
    let grid_bottom = cfg.pad_y + (rows.len() as f32) * cfg.cell_h;
    let draw_left = cfg.pad_x > 0.0;
    let draw_right = cfg.pane_w > grid_right;
    let left_w = cfg.pad_x + seam_x;
    let right_x = (grid_right - seam_x).max(0.0);
    let right_w = cfg.pane_w - right_x;

    let mut shape = Shape::with_capacity(8);
    let mut count = 0usize;
    let mut left_run: Option<(usize, Rgb)> = None;
    let mut right_run: Option<(usize, Rgb)> = None;
    let mut top_covered = false;
    let mut bottom_covered = false;
    let last_idx = rows.len() - 1;

    let mut push_rect = |x: f32, y: f32, w: f32, h: f32, color: Rgb| {
        if w > 0.0 && h > 0.0 {
            shape = std::mem::take(&mut shape).rect([x, y, w, h], color.to_rune());
            count += 1;
        }
    };

    for (i, row) in rows.iter().enumerate() {
        let edges = row_edge_colors(row, cols);
        if i == 0 {
            top_covered = edges.is_some();
        }
        if i == last_idx {
            bottom_covered = edges.is_some();
        }
        let (left, right) = match edges {
            Some((l, r)) => (Some(l), Some(r)),
            None => (None, None),
        };
        if draw_left {
            step_vert_run(&mut left_run, i, left, |start, end, c| {
                let y0 = cfg.pad_y + (start as f32) * cfg.cell_h;
                let y1 = cfg.pad_y + (end as f32) * cfg.cell_h;
                push_rect(0.0, y0, left_w, y1 - y0, c);
            });
        }
        if draw_right {
            step_vert_run(&mut right_run, i, right, |start, end, c| {
                let y0 = cfg.pad_y + (start as f32) * cfg.cell_h;
                let y1 = cfg.pad_y + (end as f32) * cfg.cell_h;
                push_rect(right_x, y0, right_w, y1 - y0, c);
            });
        }
    }
    if draw_left && let Some((start, c)) = left_run {
        let y0 = cfg.pad_y + (start as f32) * cfg.cell_h;
        push_rect(0.0, y0, left_w, grid_bottom - y0, c);
    }
    if draw_right && let Some((start, c)) = right_run {
        let y0 = cfg.pad_y + (start as f32) * cfg.cell_h;
        push_rect(right_x, y0, right_w, grid_bottom - y0, c);
    }

    let far_right = cfg.pane_w.max(grid_right);
    if top_covered && cfg.pad_y > 0.0 {
        let h = cfg.pad_y + seam_y;
        for_each_horiz_run(&rows[0], cols, |start, end, c| {
            let x0 = if start == 0 { 0.0 } else { cfg.pad_x + f32::from(start) * cfg.cell_w };
            let x1 = if end == cols { far_right } else { cfg.pad_x + f32::from(end) * cfg.cell_w };
            push_rect(x0, 0.0, x1 - x0, h, c);
        });
    }
    if bottom_covered && cfg.pane_h > grid_bottom {
        let y = (grid_bottom - seam_y).max(0.0);
        let h = cfg.pane_h - y;
        for_each_horiz_run(&rows[last_idx], cols, |start, end, c| {
            let x0 = if start == 0 { 0.0 } else { cfg.pad_x + f32::from(start) * cfg.cell_w };
            let x1 = if end == cols { far_right } else { cfg.pad_x + f32::from(end) * cfg.cell_w };
            push_rect(x0, y, x1 - x0, h, c);
        });
    }

    if count == 0 {
        return base;
    }
    base.instant_changes()
        .transition(Transition::none())
        .shape(shape)
}

fn empty_el(key: &'static str, cfg: &EdgeIslandCfg) -> El {
    el().key(key)
        .w(cfg.pane_w)
        .h(cfg.pane_h)
        .a11y_hidden()
        .inert()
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
    run: &mut Option<(usize, Rgb)>,
    row: usize,
    color: Option<Rgb>,
    mut emit: impl FnMut(usize, usize, Rgb),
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
