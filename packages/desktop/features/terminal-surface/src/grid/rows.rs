//! Per-row shaped `rune::GridRow` cache and vector-art / span builder for terminal screens.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use opencode_ui::palette::Pal;
use rune::time::Instant;
use rune::{Color, GridRow, LineCap, Shape, Span, TextStyle};
use terminal::{CellFlags, RenderedCell, TerminalRow, TerminalSnapshot, UnderlineKind};

use crate::draw::{draw_cell_art, draw_special_underline};
use crate::{TerminalPane, panel_key};

/// Rows key: the terminal row's id and content hash, the font and cell, and the theme.
type RowKey = (u128, u64, (u8, u32, u32, u32, u32), bool);

struct CachedGridRow {
    row: Rc<GridRow>,
    est_bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabVis {
    /// Tab is visible in a wide/story pane (`narrow == false`), or was drawn in narrow mode at `at`.
    Shown { at: Instant, narrow: bool },
    /// Tab has been hidden since `since`; eligible for eviction once `now >= since + delay`.
    Hidden { since: Instant },
}

struct TabGridCache {
    /// Pre-built `"terminal:{tab_id}"` panel key for zero-allocation visibility checks.
    panel_key: String,
    vis: TabVis,
    rows: HashMap<RowKey, CachedGridRow>,
}

thread_local! {
    /// Each terminal's shaped rows from its last frame, by tab: a row that is still on screen
    /// unchanged is handed back to the grid as it was.
    static GRID_ROWS: RefCell<HashMap<String, TabGridCache>> = RefCell::new(HashMap::new());
}

fn shrink_outer(cache: &mut HashMap<String, TabGridCache>) {
    if cache.is_empty() {
        cache.shrink_to(0);
    } else if cache.capacity() > cache.len().saturating_mul(2).max(4) {
        cache.shrink_to(cache.len().max(4));
    }
}

fn pane_owns_tab(pane: &TerminalPane, tab_id: &str) -> bool {
    pane.workspaces.values().any(|ws| ws.tabs.iter().any(|t| t.id == tab_id))
}

/// Drops cached `GRID_ROWS` for every tab where `is_visible(tab_id)` returns `false`,
/// keeping active visible tabs 100% warm. Returns the number of evicted tab caches.
pub fn trim_hidden_rows(is_visible: impl Fn(&str) -> bool) -> usize {
    GRID_ROWS.with_borrow_mut(|cache| {
        let before = cache.len();
        cache.retain(|tab_id, _| is_visible(tab_id));
        let dropped = before.saturating_sub(cache.len());
        if dropped > 0 {
            shrink_outer(cache);
        }
        dropped
    })
}

/// Drops cached `GRID_ROWS` for every tab except `keep_tab` (or all tabs when `None`).
/// Returns the number of evicted tab caches.
pub fn clear_idle_rows(keep_tab: Option<&str>) -> usize {
    trim_hidden_rows(|tab_id| keep_tab.is_some_and(|keep| keep == tab_id))
}

/// Immediately drops cached `GRID_ROWS` for a closed, exited, or LRU-evicted tab.
pub(crate) fn evict_tab_rows(tab_id: &str) {
    GRID_ROWS.with_borrow_mut(|cache| {
        if cache.remove(tab_id).is_some() {
            shrink_outer(cache);
        }
    });
}

/// Marks `tab_id` as actively rendered in narrow mobile mode so wide-pane visibility checks do
/// not evict it while shown.
pub(crate) fn mark_tab_narrow_shown(tab_id: &str) {
    GRID_ROWS.with_borrow_mut(|cache| {
        if let Some(entry) = cache.get_mut(tab_id) {
            entry.vis = TabVis::Shown { at: Instant::now(), narrow: true };
        }
    });
}

fn vis_is_active(vis: TabVis, now: Instant) -> bool {
    match vis {
        TabVis::Shown { narrow: false, .. } => true,
        TabVis::Shown { at, narrow: true } => now < at + crate::memory::HIDDEN_GRID_TRIM_DELAY,
        TabVis::Hidden { .. } => false,
    }
}

/// Whether `tab_id` was recently drawn in narrow mobile mode (within `HIDDEN_GRID_TRIM_DELAY`).
pub(crate) fn is_tab_narrow_shown(tab_id: &str) -> bool {
    let now = Instant::now();
    GRID_ROWS.with_borrow(|cache| {
        cache.get(tab_id).is_some_and(|e| {
            matches!(e.vis, TabVis::Shown { at, narrow: true } if now < at + crate::memory::HIDDEN_GRID_TRIM_DELAY)
        })
    })
}

/// Whether `tab_id` is currently marked shown in `GRID_ROWS` (any window or recent narrow view).
pub(crate) fn is_tab_active_in_grid(tab_id: &str) -> bool {
    let now = Instant::now();
    GRID_ROWS.with_borrow(|cache| cache.get(tab_id).is_some_and(|e| vis_is_active(e.vis, now)))
}

/// Drops cached `GRID_ROWS` for `tab_id` unless another window or narrow view currently shows it.
pub(crate) fn evict_tab_rows_if_hidden(tab_id: &str) {
    let now = Instant::now();
    GRID_ROWS.with_borrow_mut(|cache| {
        if cache.get(tab_id).is_some_and(|e| !vis_is_active(e.vis, now)) {
            cache.remove(tab_id);
            shrink_outer(cache);
        }
    });
}

/// Whether `GRID_ROWS` currently retains any cached tab rows.
pub(crate) fn has_cached_rows() -> bool {
    GRID_ROWS.with_borrow(|cache| !cache.is_empty())
}

/// Zero-allocation visibility scan across tabs owned by `pane` (tabs owned by other windows in a
/// multi-window session are left untouched). Returns `(has_expired, next_future_expiry)`.
pub(crate) fn scan_hidden_rows(
    pane: &TerminalPane,
    is_host_visible: impl Fn(&str, &str) -> bool,
    now: Instant,
    delay: Duration,
) -> (bool, Option<Instant>) {
    GRID_ROWS.with_borrow_mut(|cache| {
        let mut has_expired = false;
        let mut next_future: Option<Instant> = None;
        for (tab_id, entry) in cache.iter_mut() {
            if !pane_owns_tab(pane, tab_id) {
                continue;
            }
            if is_host_visible(tab_id.as_str(), entry.panel_key.as_str()) {
                entry.vis = TabVis::Shown { at: now, narrow: false };
                continue;
            }
            let expire = match entry.vis {
                TabVis::Shown { at, narrow: true } => at + delay,
                TabVis::Shown { narrow: false, .. } => {
                    entry.vis = TabVis::Hidden { since: now };
                    now + delay
                }
                TabVis::Hidden { since } => since + delay,
            };
            if now >= expire {
                has_expired = true;
            } else {
                next_future = Some(next_future.map_or(expire, |prev| prev.min(expire)));
            }
        }
        (has_expired, next_future)
    })
}

/// Evicts expired hidden tabs owned by `pane`, preserving active visible tabs and tabs belonging
/// to other windows. Returns the number of evicted tab caches.
pub(crate) fn evict_expired_rows(pane: &TerminalPane, now: Instant, delay: Duration) -> usize {
    GRID_ROWS.with_borrow_mut(|cache| {
        let before = cache.len();
        cache.retain(|tab_id, entry| {
            if !pane_owns_tab(pane, tab_id) {
                return true;
            }
            match entry.vis {
                TabVis::Shown { narrow: false, .. } => true,
                TabVis::Shown { at, narrow: true } => now < at + delay,
                TabVis::Hidden { since } => now < since + delay,
            }
        });
        let dropped = before.saturating_sub(cache.len());
        if dropped > 0 {
            shrink_outer(cache);
        }
        dropped
    })
}

/// Drops cached `GRID_ROWS` for every tab owned by `pane` where `is_visible(tab_id, panel_key)`
/// returns `false`, preserving visible tabs and tabs belonging to other windows.
pub(crate) fn trim_hidden_rows_for_pane(
    pane: &TerminalPane,
    is_visible: impl Fn(&str, &str) -> bool,
    now: Instant,
    narrow_grace: Duration,
) -> usize {
    GRID_ROWS.with_borrow_mut(|cache| {
        let before = cache.len();
        cache.retain(|tab_id, entry| {
            if !pane_owns_tab(pane, tab_id) {
                return true;
            }
            is_visible(tab_id.as_str(), entry.panel_key.as_str())
                || matches!(entry.vis, TabVis::Shown { at, narrow: true } if now < at + narrow_grace)
        });
        let dropped = before.saturating_sub(cache.len());
        if dropped > 0 {
            shrink_outer(cache);
        }
        dropped
    })
}

/// Approximate heap bytes retained by thread-local `GRID_ROWS` caches on the UI thread.
pub(crate) fn estimated_bytes() -> usize {
    GRID_ROWS.with_borrow(|cache| {
        let mut total = cache
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, TabGridCache)>() + 8);
        for (tab_id, entry) in cache {
            total = total
                .saturating_add(tab_id.capacity())
                .saturating_add(entry.panel_key.capacity())
                .saturating_add(
                    entry
                        .rows
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(RowKey, CachedGridRow)>() + 8),
                );
            for cached in entry.rows.values() {
                total = total.saturating_add(cached.est_bytes);
            }
        }
        total
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_rows(
    tab_id: &str,
    snap: &TerminalSnapshot,
    p: &Pal,
    style: TextStyle,
    style_key: (u8, u32, u32, u32, u32),
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    slot_rows: usize,
    shown: bool,
) -> Vec<Rc<GridRow>> {
    let now = Instant::now();
    GRID_ROWS.with_borrow_mut(|cache| {
        let tab_cache = cache.entry(tab_id.to_owned()).or_insert_with(|| TabGridCache {
            panel_key: panel_key(tab_id),
            vis: if shown { TabVis::Shown { at: now, narrow: false } } else { TabVis::Hidden { since: now } },
            rows: HashMap::new(),
        });
        if shown {
            tab_cache.vis = TabVis::Shown { at: now, narrow: false };
        } else if matches!(tab_cache.vis, TabVis::Shown { .. }) {
            tab_cache.vis = TabVis::Hidden { since: now };
        }
        let mut kept: HashMap<RowKey, CachedGridRow> = HashMap::with_capacity(slot_rows);
        let key_of = |id: u128, hash: u64| (id, hash, style_key, p.dark);
        let rows: Vec<Rc<GridRow>> = (0..slot_rows)
            .map(|idx| {
                let key = snap.screen_rows.get(idx).map_or(key_of(0, 0), |r| key_of(r.id, r.content_hash));
                let cached = tab_cache
                    .rows
                    .remove(&key)
                    .or_else(|| {
                        kept.get(&key).map(|c| CachedGridRow {
                            row: c.row.clone(),
                            est_bytes: c.est_bytes,
                        })
                    })
                    .unwrap_or_else(|| {
                        let (row, est_bytes) = snap.screen_rows.get(idx).map_or_else(
                            || (GridRow::new(String::new(), Vec::new(), style), std::mem::size_of::<GridRow>()),
                            |r| grid_row(r, p, cell_w, cell_h, scale, style),
                        );
                        CachedGridRow { row: Rc::new(row), est_bytes }
                    });
                let row = cached.row.clone();
                kept.insert(key, cached);
                row
            })
            .collect();
        tab_cache.rows = kept;
        rows
    })
}

/// A terminal row as the grid draws it: background and selection runs, the narrow cells' text
/// in one styled line, cells that must sit exactly on their column (wide, emoji, other scripts)
/// on their own, and box drawing, curly and double underlines and strikethrough as vectors.
fn grid_row(
    row_data: &TerminalRow,
    p: &Pal,
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    base_style: TextStyle,
) -> (GridRow, usize) {
    let mut shape = Shape::new();
    let mut line_text = String::with_capacity(row_data.cells.len());
    let mut line_spans: Vec<Span> = Vec::new();
    let mut pinned: Vec<(u16, u16, String, TextStyle, Color)> = Vec::new();
    let mut shape_ops = 0usize;

    for (idx, cell) in row_data.cells.iter().enumerate() {
        let col_idx = idx as u16;
        if cell.flags.contains(CellFlags::WIDE_SPACER_TAIL) || cell.flags.contains(CellFlags::INVISIBLE) {
            line_text.push(' ');
            continue;
        }
        let fg = cell_fg_color(cell);
        if cell.flags.contains(CellFlags::STRIKETHROUGH) {
            let x0 = f32::from(col_idx) * cell_w;
            let x1 = x0 + f32::from(cell.width.max(1)) * cell_w;
            let ym = (cell_h * 0.52).round();
            shape = shape.line([x0, ym], [x1, ym], 1.0, LineCap::Butt, fg);
            shape_ops += 1;
        }
        if !matches!(cell.underline, UnderlineKind::None | UnderlineKind::Single) {
            let ul_c = cell.underline_color.map_or(fg, |c| c.to_rune());
            shape = draw_special_underline(
                shape,
                cell.underline,
                f32::from(col_idx) * cell_w,
                f32::from(cell.width.max(1)) * cell_w,
                cell_h,
                ul_c,
            );
            shape_ops += 1;
        }
        let single = cell.grapheme.single_char();
        if let Some(ch) = single
            && draw_cell_art(&mut shape, ch, f32::from(col_idx) * cell_w, cell_w, cell_h, scale, fg)
        {
            line_text.push(' ');
            shape_ops += 1;
            continue;
        }
        // Wide glyphs, emoji and other scripts sit exactly on their cells, so a fallback font's
        // advances can't move the columns after them.
        if cell.width != 1 || !is_grid_safe_monospaced(single) {
            line_text.push(' ');
            if !cell.grapheme.is_empty() && single != Some(' ') {
                let mut cell_style = base_style;
                if cell.flags.contains(CellFlags::BOLD) {
                    cell_style.weight = 700.0;
                }
                if cell.flags.contains(CellFlags::ITALIC) {
                    cell_style.italic = true;
                }
                pinned.push((col_idx, u16::from(cell.width.max(1)), row_data.cell_string(cell), cell_style, fg));
            }
            continue;
        }
        let byte_start = line_text.len();
        if let Some(ch) = single {
            line_text.push(ch);
        } else {
            line_text.push(' ');
        }
        let byte_end = line_text.len();
        let weight = cell.flags.contains(CellFlags::BOLD).then_some(700.0);
        let italic = cell.flags.contains(CellFlags::ITALIC);
        let underline = (cell.underline == UnderlineKind::Single)
            .then(|| cell.underline_color.map_or(fg, |c| c.to_rune()));
        if let Some(last) = line_spans.last_mut()
            && last.end as usize == byte_start
            && last.color == Some(fg)
            && last.weight == weight
            && last.italic == italic
            && last.underline == underline
        {
            last.end = byte_end as u32;
        } else {
            let mut sp = Span::new(byte_start, byte_end).color(fg);
            sp.weight = weight;
            sp.italic = italic;
            sp.underline = underline;
            line_spans.push(sp);
        }
    }
    let trimmed_len = line_text.trim_end_matches(' ').len();
    line_text.truncate(trimmed_len);
    line_spans.retain_mut(|sp| {
        if sp.start as usize >= trimmed_len {
            return false;
        }
        sp.end = sp.end.min(trimmed_len as u32);
        sp.end > sp.start
    });

    let est_bytes = std::mem::size_of::<GridRow>()
        .saturating_add(line_text.capacity())
        .saturating_add(line_spans.capacity().saturating_mul(std::mem::size_of::<Span>()))
        .saturating_add(row_data.bg_spans.len().saturating_mul(32))
        .saturating_add(shape_ops.saturating_mul(64))
        .saturating_add(
            pinned
                .iter()
                .map(|(_, _, t, _, _)| t.capacity().saturating_add(std::mem::size_of::<(u16, u16, String, TextStyle, Color)>()))
                .fold(0usize, usize::saturating_add),
        );

    // A line the terminal wrapped at the edge reads on into the next row as one line.
    let mut row = GridRow::new(line_text, line_spans, base_style).wraps(row_data.wrapped);
    for span in &row_data.bg_spans {
        if let Some(bg) = span.color {
            row = row.fill(span.start_col, span.end_col, bg.to_rune());
        }
        if span.selected {
            row = row.fill(span.start_col, span.end_col, p.selection);
        }
    }
    for (col, width, text, style, fg) in pinned {
        row = row.cell(col, width, text, style, fg);
    }
    (row.shape(shape), est_bytes)
}

pub(super) fn cell_fg_color(cell: &RenderedCell) -> Color {
    let c = cell.fg.to_rune();
    if cell.flags.contains(CellFlags::FAINT) {
        c.alpha(0.55)
    } else {
        c
    }
}

fn is_grid_safe_monospaced(single: Option<char>) -> bool {
    let Some(ch) = single else { return false };
    ch.is_ascii_graphic() || ch == ' ' || ('\u{00A0}'..='\u{024F}').contains(&ch)
}
