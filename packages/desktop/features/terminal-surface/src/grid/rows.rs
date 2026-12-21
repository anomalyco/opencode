//! Per-row shaped `rune::GridRow` cache and vector-art / span builder for terminal screens.
//!
//! Uses a 4-tier O(1) viewport-bounded row cache (`TabGridCache`) per tab:
//! - Tier 0: identical `(snap_gen, snap_ptr, RowStyleSig, slot_rows)` — zero row hashing or rebuilds
//!   (hits on cursor blink, hover, bell, and unrelated full-tree commits).
//! - Tier 1: in-place `slots[idx]` `(row.id, row.content_hash)` match — 2 integer compares.
//! - Tier 2: scroll-shifted `slots[idx + delta]` match — 2 integer compares on streaming scroll
//!   (`cargo build`, `cat big.log`), keeping `Rc<GridRow>` pointer identity for Rune `DrawnRow` replay.
//! - Tier 3: reusable fallback `HashMap` populated lazily only on arbitrary viewport jumps.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};
use std::time::Duration;

use opencode_ui::palette::Pal;
use rune::time::Instant;
use rune::{Color, Family, GridRow, LineCap, Shape, Span, TextStyle};
use rustc_hash::FxHashMap;
use terminal::{CellFlags, RenderedCell, TerminalRow, TerminalSnapshot, UnderlineKind};

use crate::draw::{draw_cell_art, draw_special_underline};
use crate::{TerminalPane, panel_key};

/// Style, font family/epoch, and palette signature governing shaped `GridRow` validity.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RowStyleSig {
    style_key: (u8, u32, u32, u32, u32),
    family_tag: u8,
    family_ptr: usize,
    font_epoch: u64,
    dark: bool,
    selection_rgba: [u32; 4],
}

impl RowStyleSig {
    #[inline]
    fn new(style_key: (u8, u32, u32, u32, u32), style: TextStyle, p: &Pal) -> Self {
        let (family_tag, family_ptr) = match style.family {
            Family::Named(list) => (1, list.as_ptr().addr()),
            Family::SystemMono => (2, 0),
            Family::Mono => (3, 0),
            Family::Sans => (4, 0),
        };
        Self {
            style_key,
            family_tag,
            family_ptr,
            font_epoch: rune::text::font_epoch(),
            dark: p.dark,
            selection_rgba: [
                p.selection.r.to_bits(),
                p.selection.g.to_bits(),
                p.selection.b.to_bits(),
                p.selection.a.to_bits(),
            ],
        }
    }
}

struct CachedGridRow {
    row: Rc<GridRow>,
    est_bytes: usize,
}

struct SlotRow {
    id: u128,
    hash: u64,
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
    style_sig: Option<RowStyleSig>,
    last_gen: u64,
    last_row_offset: usize,
    last_snap: Weak<TerminalSnapshot>,
    /// Viewport-indexed rows from the previous build (`len <= slot_rows`).
    slots: Vec<SlotRow>,
    /// Double-buffered next-frame row vec (cleared immediately after swap so evicted `Rc`s drop).
    scratch: Vec<SlotRow>,
    /// Lazily populated fallback index when a row misses both in-place and scroll-delta probes.
    lookup: FxHashMap<(u128, u64), usize>,
    /// Shared blank `GridRow` reused across all trailing pad rows (`idx >= screen_rows.len()`).
    empty_row: Option<CachedGridRow>,
}

thread_local! {
    /// Each terminal's shaped rows from its last frame, by tab: a row that is still on screen
    /// unchanged is handed back to the grid as it was.
    static GRID_ROWS: RefCell<FxHashMap<String, TabGridCache>> = RefCell::new(FxHashMap::default());
}

fn shrink_outer(cache: &mut FxHashMap<String, TabGridCache>) {
    if cache.is_empty() {
        cache.shrink_to(0);
    } else if cache.capacity() > cache.len().saturating_mul(2).max(4) {
        cache.shrink_to(cache.len().max(4));
    }
}

fn shrink_vec_hysteresis<T>(v: &mut Vec<T>, target: usize) {
    let cap_floor = target.saturating_mul(2).max(32);
    if v.capacity() > cap_floor {
        v.shrink_to(target.max(32));
    }
}

fn pane_owns_tab(pane: &TerminalPane, tab_id: &str) -> bool {
    pane.workspaces.values().any(|ws| ws.tabs.iter().any(|t| t.id == tab_id))
}

/// Drops cached `GRID_ROWS` for every tab where `is_visible(tab_id)` returns `false`,
/// keeping active visible tabs 100% warm. Returns the number of evicted tab caches.
pub fn trim_hidden_rows(is_visible: impl Fn(&str) -> bool) -> usize {
    super::hover_cache::retain_tabs(&is_visible);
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
    super::hover_cache::evict_tab(tab_id);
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
    let evict = GRID_ROWS.with_borrow_mut(|cache| {
        let active = cache.get(tab_id).is_some_and(|e| vis_is_active(e.vis, now));
        if !active && cache.remove(tab_id).is_some() {
            shrink_outer(cache);
        }
        !active
    });
    if evict {
        super::hover_cache::evict_tab(tab_id);
    }
}

/// Whether `GRID_ROWS` currently retains any cached tab rows.
pub(crate) fn has_cached_rows() -> bool {
    GRID_ROWS.with_borrow(|cache| !cache.is_empty())
}

/// Whether `GRID_ROWS` holds only `tab_id` and it is already marked wide/story-visible.
pub(crate) fn only_cached_tab_is_shown(tab_id: &str) -> bool {
    GRID_ROWS.with_borrow(|cache| {
        cache.len() == 1
            && cache
                .get(tab_id)
                .is_some_and(|e| matches!(e.vis, TabVis::Shown { narrow: false, .. }))
    })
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
            let keep = match entry.vis {
                TabVis::Shown { narrow: false, .. } => true,
                TabVis::Shown { at, narrow: true } => now < at + delay,
                TabVis::Hidden { since } => now < since + delay,
            };
            if !keep {
                super::hover_cache::evict_tab(tab_id);
            }
            keep
        });
        let dropped = before.saturating_sub(cache.len());
        if dropped > 0 {
            shrink_outer(cache);
        }
        dropped
    })
}

/// Approximate heap bytes retained by thread-local `GRID_ROWS` and hover caches on the UI thread.
pub(crate) fn estimated_bytes() -> usize {
    let rows_bytes = GRID_ROWS.with_borrow(|cache| {
        let mut total = cache
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, TabGridCache)>() + 8);
        for (tab_id, entry) in cache {
            total = total
                .saturating_add(tab_id.capacity())
                .saturating_add(entry.panel_key.capacity())
                .saturating_add(entry.slots.capacity().saturating_mul(std::mem::size_of::<SlotRow>()))
                .saturating_add(entry.scratch.capacity().saturating_mul(std::mem::size_of::<SlotRow>()))
                .saturating_add(
                    entry
                        .lookup
                        .capacity()
                        .saturating_mul(std::mem::size_of::<((u128, u64), usize)>() + 8),
                );
            let empty_ptr = entry.empty_row.as_ref().map(|e| {
                total = total.saturating_add(e.est_bytes);
                Rc::as_ptr(&e.row)
            });
            for slot in &entry.slots {
                if empty_ptr.is_some_and(|p| std::ptr::eq(p, Rc::as_ptr(&slot.row))) {
                    continue;
                }
                total = total.saturating_add(slot.est_bytes);
            }
        }
        total
    });
    rows_bytes.saturating_add(super::hover_cache::estimated_bytes())
}

#[inline]
fn find_scroll_delta(prev: &[SlotRow], idx: usize, id: u128, hash: u64) -> Option<isize> {
    let found = prev.iter().position(|s| s.id == id && s.hash == hash)?;
    Some(found as isize - idx as isize)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_rows(
    tab_id: &str,
    snap_gen: u64,
    snap: &Arc<TerminalSnapshot>,
    p: &Pal,
    style: TextStyle,
    style_key: (u8, u32, u32, u32, u32),
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    slot_rows: usize,
    row_offset: usize,
    shown: bool,
    narrow: bool,
) -> Vec<Rc<GridRow>> {
    let now = Instant::now();
    let style_sig = RowStyleSig::new(style_key, style, p);
    GRID_ROWS.with_borrow_mut(|cache| {
        let tab_cache = if let Some(existing) = cache.get_mut(tab_id) {
            existing
        } else {
            cache.entry(tab_id.to_owned()).or_insert_with(|| TabGridCache {
                panel_key: panel_key(tab_id),
                vis: if shown {
                    TabVis::Shown { at: now, narrow }
                } else {
                    TabVis::Hidden { since: now }
                },
                style_sig: None,
                last_gen: u64::MAX,
                last_row_offset: 0,
                last_snap: Weak::new(),
                slots: Vec::with_capacity(slot_rows),
                scratch: Vec::with_capacity(slot_rows),
                lookup: FxHashMap::default(),
                empty_row: None,
            })
        };
        if shown {
            tab_cache.vis = TabVis::Shown { at: now, narrow };
        } else if matches!(tab_cache.vis, TabVis::Shown { .. }) {
            tab_cache.vis = TabVis::Hidden { since: now };
        }

        // Tier 0: identical live snapshot Arc (via Weak to prevent ABA reuse) + generation + offset + style + row count.
        if tab_cache.style_sig == Some(style_sig)
            && tab_cache.last_gen == snap_gen
            && tab_cache.last_row_offset == row_offset
            && tab_cache.last_snap.upgrade().is_some_and(|prev| Arc::ptr_eq(&prev, snap))
            && tab_cache.slots.len() == slot_rows
        {
            return tab_cache.slots.iter().map(|s| Rc::clone(&s.row)).collect();
        }

        if tab_cache.style_sig != Some(style_sig) {
            tab_cache.slots.clear();
            tab_cache.empty_row = None;
            tab_cache.lookup.clear();
            tab_cache.last_snap = Weak::new();
            tab_cache.style_sig = Some(style_sig);
        }

        let TabGridCache { slots, scratch, lookup, empty_row, .. } = tab_cache;
        scratch.clear();
        scratch.reserve(slot_rows.saturating_sub(scratch.capacity()));
        lookup.clear();
        let mut lookup_built = false;
        let mut scroll_delta: Option<isize> = None;
        let mut rows = Vec::with_capacity(slot_rows);

        for idx in 0..slot_rows {
            let Some(row_data) = snap.screen_rows.get(row_offset.saturating_add(idx)) else {
                let blank = empty_row.get_or_insert_with(|| CachedGridRow {
                    row: Rc::new(GridRow::new(String::new(), Vec::new(), style)),
                    est_bytes: std::mem::size_of::<GridRow>(),
                });
                let rc = Rc::clone(&blank.row);
                scratch.push(SlotRow { id: 0, hash: 0, row: Rc::clone(&rc), est_bytes: blank.est_bytes });
                rows.push(rc);
                continue;
            };

            let (id, hash) = (row_data.id, row_data.content_hash);
            // Tier 1: O(1) in-place slot hit (typing, spinner, partial TUI updates).
            let hit_idx = if slots.get(idx).is_some_and(|s| s.id == id && s.hash == hash) {
                Some(idx)
            } else {
                // Tier 2: O(1) scroll-delta hit (`cargo build`, `cat big.log` scrolling).
                if scroll_delta.is_none() && !slots.is_empty() {
                    scroll_delta = find_scroll_delta(slots, idx, id, hash);
                }
                let shifted = scroll_delta
                    .and_then(|d| idx.checked_add_signed(d))
                    .filter(|&j| slots.get(j).is_some_and(|s| s.id == id && s.hash == hash));
                if shifted.is_some() {
                    shifted
                } else if !slots.is_empty() {
                    // Tier 3: lazy fallback lookup for arbitrary non-uniform reorders.
                    if !lookup_built {
                        lookup.reserve(slots.len().saturating_sub(lookup.capacity()));
                        for (j, s) in slots.iter().enumerate() {
                            if s.id != 0 {
                                lookup.entry((s.id, s.hash)).or_insert(j);
                            }
                        }
                        lookup_built = true;
                    }
                    lookup.get(&(id, hash)).copied()
                } else {
                    None
                }
            };

            let (rc, est_bytes) = if let Some(j) = hit_idx {
                let prev = &slots[j];
                (Rc::clone(&prev.row), prev.est_bytes)
            } else {
                let (built, bytes) = grid_row(row_data, p, cell_w, cell_h, scale, style);
                (Rc::new(built), bytes)
            };

            scratch.push(SlotRow { id, hash, row: Rc::clone(&rc), est_bytes });
            rows.push(rc);
        }

        std::mem::swap(slots, scratch);
        scratch.clear();
        lookup.clear();
        shrink_vec_hysteresis(slots, slot_rows);
        shrink_vec_hysteresis(scratch, slot_rows);
        if lookup.capacity() > slot_rows.saturating_mul(2).max(16) {
            lookup.shrink_to(0);
        }
        tab_cache.last_gen = snap_gen;
        tab_cache.last_row_offset = row_offset;
        tab_cache.last_snap = Arc::downgrade(snap);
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
    let text_end = row_data
        .cells
        .iter()
        .rposition(|cell| {
            !cell.flags.contains(CellFlags::WIDE_SPACER_TAIL)
                && !cell.flags.contains(CellFlags::INVISIBLE)
                && cell.width == 1
                && cell
                    .grapheme
                    .single_char()
                    .is_some_and(|ch| ch != ' ' && is_grid_safe_monospaced(Some(ch)))
        })
        .map_or(0, |i| i + 1);
    let mut shape = Shape::new();
    let mut line_text = String::with_capacity(text_end);
    let mut line_spans: Vec<Span> = Vec::new();
    let mut pinned: Vec<(u16, u16, String, TextStyle, Color)> = Vec::new();
    let mut shape_ops = 0usize;

    for (idx, cell) in row_data.cells.iter().enumerate() {
        let col_idx = idx as u16;
        if cell.flags.contains(CellFlags::WIDE_SPACER_TAIL) || cell.flags.contains(CellFlags::INVISIBLE) {
            if idx < text_end {
                line_text.push(' ');
            }
            continue;
        }
        let fg = cell_fg_color(cell);
        if cell.flags.contains(CellFlags::STRIKETHROUGH) {
            let x0 = f32::from(col_idx) * cell_w;
            let x1 = x0 + f32::from(cell.width.max(1)) * cell_w;
            let ym = (cell_h * 0.52).round();
            shape = shape.segment([x0, ym], [x1, ym], 1.0, LineCap::Butt, fg);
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
            if idx < text_end {
                line_text.push(' ');
            }
            shape_ops += 1;
            continue;
        }
        // Wide glyphs, emoji and other scripts sit exactly on their cells, so a fallback font's
        // advances can't move the columns after them.
        if cell.width != 1 || !is_grid_safe_monospaced(single) {
            if idx < text_end {
                line_text.push(' ');
            }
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
        if idx >= text_end {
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
    for span in &*row_data.bg_spans {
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