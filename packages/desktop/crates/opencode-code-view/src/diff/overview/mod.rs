//! Click-to-jump and drag-to-scrub Review overview & hunk navigator rail (`~0 KiB` texture RAM).
//!
//! Projects visible [`DiffState`] hunks, saved line comments, and Find matches into a bounded,
//! fixed-bucket summary (`<= 128` merged hunk bands, `<= 64` comment ticks, `<= 64` find ticks;
//! `<= ~3.2 KiB` cached heap per viewer, `0` textures, `0` off-screen shaping) indexed in logical
//! displayed diff rows so collapsing files, switching split/unified mode, toggling `show_only`,
//! and expanding context gaps all remap automatically.

mod index;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod split_bridge;
mod view;

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use rune::{Live, ScrollPos, Tx};
use rune_kit::diff::{DiffRowKind, DiffState, LineRef, Side};

use index::{CommentedLines, OverviewIndex, SavedCommentsVersion, build_index, compute_key};
#[cfg(target_arch = "wasm32")]
use split_bridge::ops;
#[cfg(target_arch = "wasm32")]
pub(crate) use split_bridge::build_rail;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use view::build_rail;

use super::state::DiffDocState;
#[cfg(not(target_arch = "wasm32"))]
use super::state::state_ops;
#[cfg(not(target_arch = "wasm32"))]
use crate::notes::LineNotes;

/// Width of the overview navigator rail along the right edge of wide Review.
pub const RAIL_W: f32 = 14.0;

/// Fixed vertical projection resolution (`<= 128` merged vertical hunk bands guaranteed).
pub(super) const BUCKETS: usize = 128;
/// Maximum deduplicated vertical ticks for comments and Find matches respectively.
pub(super) const MAX_TICKS: usize = 64;
/// Hide on empty or tiny diffs that fit comfortably without navigation chrome.
pub(super) const MIN_OVERVIEW_ROWS: usize = 24;
/// Hide when the diff host is squeezed too narrow to spare [`RAIL_W`].
pub(super) const MIN_VIEW_W: f32 = 240.0;
/// Minimum visual height of the live viewport lens on very long diffs.
const MIN_THUMB_H: f32 = 16.0;
/// Vertical bucket size (in points) for rebuilding static overview marker bands while the live
/// viewport thumb continues tracking exact sub-pixel track height.
pub(super) const RAIL_H_BUCKET: f32 = 16.0;

/// Semantic change classification for a merged vertical hunk band.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BandKind {
    Added,
    Removed,
    Mixed,
}

/// One merged vertical hunk band in `[start_bucket..end_bucket)` out of [`BUCKETS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverviewBand {
    pub start_bucket: u8,
    pub end_bucket: u8,
    pub kind: BandKind,
    pub anchor_row: u32,
    pub adds: u16,
    pub dels: u16,
}

/// One deduplicated comment or Find-match tick in `0..MAX_TICKS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverviewTick {
    pub bucket: u8,
    pub active: bool,
    pub anchor_row: u32,
}

/// Explicit interaction state machine for the overview rail (`Idle | Hovering | Scrubbing`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum RailMode {
    #[default]
    Idle,
    Hovering {
        /// Normalized pointer position along the rail track (`0.0..=1.0`).
        frac: f32,
        /// Target logical row index in `0..row_count`.
        row: usize,
    },
    Scrubbing {
        /// Normalized pointer position along the rail track (`0.0..=1.0`).
        frac: f32,
        /// Last logical row scrolled to during this drag gesture.
        last_row: usize,
    },
}

/// Events driving [`step_rail`].
#[derive(Clone, Copy, Debug)]
pub enum RailEvent {
    PointerMove { frac: f32, row: usize },
    PointerLeave,
    Press { frac: f32, row: usize },
    DragMove { frac: f32, row: usize },
    DragEnd { cancelled: bool },
    Reset,
}

/// Effects emitted by [`step_rail`] for the caller to execute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RailEffects {
    /// Scroll the owning diff viewport to this logical row.
    pub jump_row: Option<usize>,
    /// Rebuild the rail view (hover preview, crosshair, or scrubbing highlight changed).
    pub redraw: bool,
}

/// Pure transition function for [`RailMode`].
pub fn step_rail(mode: &mut RailMode, ev: RailEvent) -> RailEffects {
    #[cfg(target_arch = "wasm32")]
    { split_bridge::step_rail(mode, ev) }
    #[cfg(not(target_arch = "wasm32"))]
    step_rail_impl(mode, ev)
}

fn step_rail_impl(mode: &mut RailMode, ev: RailEvent) -> RailEffects {
    match ev {
        RailEvent::Press { frac, row } => {
            *mode = RailMode::Scrubbing { frac, last_row: row };
            RailEffects { jump_row: Some(row), redraw: true }
        }
        RailEvent::DragMove { frac, row } => match *mode {
            RailMode::Scrubbing { frac: old_frac, last_row } => {
                let jump = (row != last_row).then_some(row);
                let redraw = jump.is_some() || (frac - old_frac).abs() >= 0.008;
                if redraw { *mode = RailMode::Scrubbing { frac, last_row: row }; }
                RailEffects { jump_row: jump, redraw }
            }
            _ => {
                *mode = RailMode::Scrubbing { frac, last_row: row };
                RailEffects { jump_row: Some(row), redraw: true }
            }
        },
        RailEvent::DragEnd { cancelled: _ } | RailEvent::Reset => {
            let redraw = !matches!(*mode, RailMode::Idle);
            *mode = RailMode::Idle;
            RailEffects { jump_row: None, redraw }
        }
        RailEvent::PointerMove { frac, row } => match *mode {
            RailMode::Scrubbing { .. } => RailEffects::default(),
            RailMode::Idle => {
                *mode = RailMode::Hovering { frac, row };
                RailEffects { jump_row: None, redraw: true }
            }
            RailMode::Hovering { frac: old_frac, row: old_row } => {
                if row == old_row && (frac - old_frac).abs() < 0.008 { return RailEffects::default(); }
                *mode = RailMode::Hovering { frac, row };
                RailEffects { jump_row: None, redraw: true }
            }
        },
        RailEvent::PointerLeave => match *mode {
            RailMode::Hovering { .. } => {
                *mode = RailMode::Idle;
                RailEffects { jump_row: None, redraw: true }
            }
            RailMode::Idle | RailMode::Scrubbing { .. } => RailEffects::default(),
        },
    }
}

#[cfg(target_arch = "wasm32")] const GATE_PENDING: u8 = 1;
#[cfg(target_arch = "wasm32")] const GATE_WIDE: u8 = 2;
#[cfg(target_arch = "wasm32")] const GATE_OVERFLOW: u8 = 4;
#[cfg(target_arch = "wasm32")] const GATE_READY: u8 = GATE_PENDING | GATE_WIDE | GATE_OVERFLOW;

/// Shared 180 Hz scroll-driven viewport lens handle updated directly from
/// [`rune_kit::diff::DiffView::on_scroll_offset`] with zero view rebuilds.
pub(crate) struct ViewportLive {
    pub(super) rail_h: Cell<f32>,
    last_scroll: Cell<Option<(f32, f32, f32)>>,
    pub(super) thumb_rect: Live<[f32; 4]>,
    #[cfg(target_arch = "wasm32")]
    gate: Cell<u8>,
}

impl Default for ViewportLive {
    fn default() -> Self {
        Self {
            rail_h: Cell::new(0.0),
            last_scroll: Cell::new(None),
            thumb_rect: Live::new([1.0, 0.0, RAIL_W - 2.0, 0.0]),
            #[cfg(target_arch = "wasm32")]
            gate: Cell::new(0),
        }
    }
}

impl ViewportLive {
    /// Drives the viewport thumb directly from `DiffView::on_scroll_offset` on every wheel,
    /// momentum, scrollbar drag, programmatic scroll, and resize frame before paint.
    pub(crate) fn on_scroll(&self, pos: ScrollPos) {
        let max_y = if pos.max[1].is_finite() {
            pos.max[1].max(0.0)
        } else {
            0.0
        };
        let raw_view = if pos.drawn[1] > 0.0 {
            pos.drawn[1]
        } else {
            pos.viewport[1]
        };
        let view_y = if raw_view.is_finite() {
            raw_view.max(0.0)
        } else {
            0.0
        };
        let off_y = if pos.offset[1].is_finite() {
            pos.offset[1].clamp(0.0, max_y)
        } else {
            0.0
        };
        self.last_scroll.set(Some((off_y, max_y, view_y)));
        #[cfg(target_arch = "wasm32")]
        if view_y > 0.0 && max_y > crate::LINE_H {
            self.note_gate(GATE_OVERFLOW, true);
        }
        self.apply_scroll(off_y, max_y, view_y, false);
    }

    #[cfg(target_arch = "wasm32")]
    fn clear_gate(&self) { self.gate.set(0); }

    #[cfg(target_arch = "wasm32")]
    fn arm_gate(&self, wide: bool, overflow: bool) {
        self.gate.set(GATE_PENDING | if wide { GATE_WIDE } else { 0 } | if overflow { GATE_OVERFLOW } else { 0 });
    }

    #[cfg(target_arch = "wasm32")]
    fn note_gate(&self, bit: u8, ok: bool) {
        let cur = self.gate.get();
        if (cur & GATE_PENDING) == 0 { return; }
        if !ok { self.gate.set(0); return; }
        let next = cur | bit;
        if next == GATE_READY {
            self.gate.set(0);
            split_bridge::on_eligible_ready();
        } else {
            self.gate.set(next);
        }
    }

    fn apply_scroll(&self, off_y: f32, max_y: f32, view_y: f32, snap: bool) {
        let rail_h = self.rail_h.get();
        if rail_h <= 1.0 || view_y <= 0.0 {
            return;
        }
        self.write_thumb(scroll_viewport_rect(off_y, max_y, view_y, rail_h), snap);
    }

    fn write_thumb(&self, next: [f32; 4], snap: bool) {
        let cur = self.thumb_rect.get();
        if (cur[1] - next[1]).abs() >= 0.25 || (cur[3] - next[3]).abs() >= 0.25 {
            if snap {
                self.thumb_rect.snap(next);
            } else {
                self.thumb_rect.set(next);
            }
        }
    }

    pub(super) fn last_scroll(&self) -> Option<(f32, f32, f32)> {
        self.last_scroll.get()
    }

    pub(super) fn preview_scroll(&self, off_y: f32, max_y: f32, view_y: f32, rail_h: f32) {
        self.last_scroll.set(Some((off_y, max_y, view_y)));
        if rail_h > 1.0 && view_y > 0.0 {
            ops::viewport_snap_thumb(self, ops::viewport_scroll_rect(off_y, max_y, view_y, rail_h));
        }
    }

    fn clear(&self) {
        self.last_scroll.set(None);
        self.thumb_rect.snap([1.0, 0.0, RAIL_W - 2.0, 0.0]);
    }
}

/// Active pointer-grab state held across one overview rail drag gesture.
#[derive(Clone, Copy, Debug)]
pub(super) struct ScrubDrag {
    /// Pointer distance in points below the painted thumb's top edge (`0.0..=thumb_h`).
    pub(super) grab: f32,
    /// Track height in points locked on `Phase::Down` so `Down` and `Move` share one scale.
    pub(super) rail_h: f32,
    /// Pointer `y` on a thumb grab before the first vertical move (suppresses 0-dy drift).
    pub(super) hold_y: Option<f32>,
}

#[cfg(not(target_arch = "wasm32"))]
type CacheSlot = OverviewIndex;
// Type-erased on `wasm32` so `DiffOverview::drop` and `Default` keep zero static edge to `OverviewIndex`.
#[cfg(target_arch = "wasm32")]
type CacheSlot = Box<dyn std::any::Any>;

/// Cached overview projection and interaction state owned by [`DiffDocState`].
pub struct DiffOverview {
    cache: RefCell<Option<CacheSlot>>,
    mode: RailMode,
    scrub: Option<ScrubDrag>,
    view_w: Cell<f32>,
    overflowing: Cell<Option<bool>>,
    viewport: Rc<ViewportLive>,
}

impl Default for DiffOverview {
    fn default() -> Self {
        Self {
            cache: RefCell::new(None),
            mode: RailMode::Idle,
            scrub: None,
            view_w: Cell::new(0.0),
            overflowing: Cell::new(None),
            viewport: Rc::new(ViewportLive::default()),
        }
    }
}

impl DiffOverview {
    fn with_cache<R>(&self, f: impl FnOnce(Option<&OverviewIndex>) -> R) -> R {
        let borrow = self.cache.borrow();
        #[cfg(not(target_arch = "wasm32"))]
        let idx = borrow.as_ref();
        #[cfg(target_arch = "wasm32")]
        let idx = borrow.as_ref().and_then(|boxed| {
            let raw: &dyn std::any::Any = boxed.as_ref();
            raw.downcast_ref::<OverviewIndex>()
        });
        f(idx)
    }

    fn set_cache(&self, idx: OverviewIndex) {
        #[cfg(not(target_arch = "wasm32"))]
        { *self.cache.borrow_mut() = Some(idx); }
        #[cfg(target_arch = "wasm32")]
        { *self.cache.borrow_mut() = Some(Box::new(idx)); }
    }

    /// Drops the cached overview buckets and resets interaction state.
    pub fn clear(&mut self) {
        #[cfg(target_arch = "wasm32")]
        { split_bridge::clear(self); }
        #[cfg(not(target_arch = "wasm32"))]
        self.clear_impl();
    }

    #[cfg(target_arch = "wasm32")]
    fn clear_unloaded(&mut self) {
        self.scrub = None;
        self.mode = RailMode::Idle;
        self.overflowing.set(None);
        self.viewport.clear_gate();
        self.viewport.last_scroll.set(None);
    }

    fn clear_impl(&mut self) {
        self.cache.borrow_mut().take();
        self.scrub = None;
        let _effects = step_rail_impl(&mut self.mode, RailEvent::Reset);
        #[cfg(target_arch = "wasm32")]
        self.viewport.clear_gate();
        self.overflowing.set(None);
        ops::viewport_clear(&self.viewport);
    }

    /// Current interaction mode.
    pub fn mode(&self) -> RailMode {
        self.mode
    }

    /// Heap bytes retained by the cached overview buckets (`<= ~3.2 KiB`, `0` when unused).
    pub fn estimated_bytes(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        { split_bridge::estimated_bytes(self) }
        #[cfg(not(target_arch = "wasm32"))]
        self.estimated_bytes_impl()
    }

    fn estimated_bytes_impl(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        let boxed = size_of::<OverviewIndex>();
        #[cfg(not(target_arch = "wasm32"))]
        let boxed = 0usize;
        self.with_cache(|idx| idx.map_or(0, |c| boxed.saturating_add(c.estimated_bytes())))
    }

    /// Cheap clone of the live viewport handle for [`rune_kit::diff::DiffView::on_scroll_offset`].
    pub(crate) fn viewport_handle(&self) -> Rc<ViewportLive> {
        Rc::clone(&self.viewport)
    }

    /// Records the laid-out width of the diff host; returns `true` only when the narrow hide
    /// threshold is crossed so steady resizes stay `Tx::live_only()`.
    pub(crate) fn on_host_width(&self, w: f32) -> bool {
        if !w.is_finite() || w <= 0.0 {
            return false;
        }
        let prev = self.view_w.replace(w);
        #[cfg(target_arch = "wasm32")]
        self.viewport.note_gate(GATE_WIDE, w >= MIN_VIEW_W);
        (prev > 0.0 && prev < MIN_VIEW_W) != (w < MIN_VIEW_W)
    }

    /// Tracks `DiffView::on_visible_rows` and returns `true` ONLY when overflow visibility flips
    /// so normal scrolling performs zero view rebuilds while resizes into/out of overflow
    /// auto-show or auto-hide the rail cleanly.
    pub(crate) fn on_visible_rows_changed(&self, rows: Range<usize>, total: usize) -> bool {
        #[cfg(target_arch = "wasm32")]
        if total < MIN_OVERVIEW_ROWS { self.viewport.clear_gate(); }
        if rows.is_empty() || total < MIN_OVERVIEW_ROWS {
            return false;
        }
        let now_overflow = rows.start > 0 || rows.end < total;
        #[cfg(target_arch = "wasm32")]
        self.viewport.note_gate(GATE_OVERFLOW, now_overflow);
        let prev = self.overflowing.replace(Some(now_overflow));
        prev != Some(now_overflow)
    }

    /// Records the exact laid-out height of the overview track and snaps the live viewport thumb
    /// in place; returns `true` only when crossing visibility (`<= 1.0pt`) or a [`RAIL_H_BUCKET`]
    /// boundary so continuous drag-resizes stay `Tx::live_only()`.
    pub(super) fn on_rail_height(&self, h: f32, st: &DiffState) -> bool {
        if !h.is_finite() || h < 0.0 {
            return false;
        }
        let prev = self.viewport.rail_h.get();
        self.viewport.rail_h.set(h);
        self.sync_viewport_fallback(st, true);
        (prev <= 1.0) != (h <= 1.0)
            || (prev / RAIL_H_BUCKET).floor() as i32 != (h / RAIL_H_BUCKET).floor() as i32
    }

    /// Seeds or re-snaps the viewport lens using the latest scroll offset if available, else
    /// falls back to `st.visible_rows()` on initial mount before the first scroll callback fires.
    pub(super) fn sync_viewport_fallback(&self, st: &DiffState, snap: bool) {
        if let Some((off_y, max_y, view_y)) = self.viewport.last_scroll.get() {
            ops::viewport_apply_scroll(&self.viewport, off_y, max_y, view_y, snap);
            return;
        }
        let rail_h = self.viewport.rail_h.get();
        let total = ops::row_count(st);
        if rail_h <= 1.0 || total == 0 { return; }
        let vis = ops::visible_rows(st);
        let (start, end) = if vis.is_empty() {
            (0, ((rail_h / crate::LINE_H).ceil() as usize).clamp(1, total))
        } else {
            (vis.start.min(total), vis.end.min(total))
        };
        ops::viewport_write_thumb(&self.viewport, row_viewport_rect(start, end, total, rail_h), snap);
    }

    /// Immediately positions the live viewport lens around `row` during click/drag scrubbing.
    fn preview_viewport_at(&self, st: &DiffState, row: usize) {
        let rail_h = self.viewport.rail_h.get();
        let total = ops::row_count(st);
        if rail_h <= 1.0 || total == 0 { return; }
        let vis = ops::visible_rows(st);
        let span = if vis.is_empty() {
            ((rail_h / crate::LINE_H).ceil() as usize).clamp(1, total)
        } else {
            vis.len().clamp(1, total)
        };
        let start = row.min(total.saturating_sub(span));
        ops::viewport_snap_thumb(
            &self.viewport,
            row_viewport_rect(start, (start + span).min(total), total, rail_h),
        );
    }

    #[inline(never)]
    fn ensure_index_inner(
        &self,
        doc: &DiffDocState,
        saved_comments_version: Option<SavedCommentsVersion<'_>>,
        commented_lines: Option<CommentedLines<'_>>,
    ) {
        let key = compute_key(doc, saved_comments_version);
        if self.with_cache(|c| c.is_some_and(|idx| idx.key == key)) { return; }
        self.set_cache(build_index(doc, commented_lines, key));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn ensure_index<S>(
        &self,
        s: &S,
        doc: &DiffDocState,
        notes: Option<&dyn LineNotes<S>>,
    ) {
        match notes {
            Some(n) => {
                let mut version = |path: &str| n.saved_comments_version(s, path);
                let mut lines = |path: &str| n.commented_lines(s, path);
                let version: SavedCommentsVersion<'_> = &mut version;
                let lines: CommentedLines<'_> = &mut lines;
                self.ensure_index_inner(doc, Some(version), Some(lines));
            }
            None => self.ensure_index_inner(doc, None, None),
        }
    }

    /// Returns the exact painted `(thumb_top, thumb_h, overflows)` in track-local points for a
    /// track `rail_h` tall, sharing `scroll_viewport_rect` / `row_viewport_rect` with paint so
    /// hit-testing matches every pixel of the drawn thumb.
    pub(super) fn current_thumb(&self, st: &DiffState, rail_h: f32) -> (f32, f32, bool) {
        if !rail_h.is_finite() || rail_h <= 1.0 {
            return (0.0, 0.0, false);
        }
        if let Some((off_y, max_y, view_y)) = self.viewport.last_scroll.get() {
            if max_y <= 0.5 || view_y <= 0.0 {
                return (0.0, rail_h, false);
            }
            let rect = ops::viewport_scroll_rect(off_y, max_y, view_y, rail_h);
            return (rect[1], rect[3], (rail_h - rect[3]) > 0.5);
        }
        let total = ops::row_count(st);
        if total <= 1 { return (0.0, rail_h, false); }
        let vis = ops::visible_rows(st);
        let (start, end) = if vis.is_empty() {
            (
                0,
                ((rail_h / crate::LINE_H).ceil() as usize).clamp(1, total),
            )
        } else {
            (vis.start.min(total), vis.end.min(total))
        };
        if start == 0 && end >= total {
            return (0.0, rail_h, false);
        }
        let rect = row_viewport_rect(start, end, total, rail_h);
        (rect[1], rect[3], (rail_h - rect[3]) > 0.5)
    }

    /// Snaps `frac` (`0.0..=1.0`) to a nearby comment tick, Find tick, or narrow hunk band.
    pub(super) fn resolve_marker_row(&self, doc: &DiffDocState, frac: f32) -> Option<usize> {
        let total = ops::row_count(&doc.state);
        if total <= 1 || !frac.is_finite() { return None; }
        let f = frac.clamp(0.0, 1.0);
        self.with_cache(|borrow| {
            let idx = borrow.filter(|c| c.row_count == total)?;
            let tb = frac_to_tick_bucket(f);
            if let Some(t) = nearest_tick(&idx.comments, tb) {
                return Some((t.anchor_row as usize).min(total - 1));
            }
            if let Some(t) = nearest_tick(&idx.finds, tb) {
                return Some((t.anchor_row as usize).min(total - 1));
            }
            let b = frac_to_bucket(f);
            if let Some(band) = nearest_band(&idx.bands, b)
                && band.end_bucket.saturating_sub(band.start_bucket) <= 4
            {
                return Some((band.anchor_row as usize).min(total - 1));
            }
            None
        })
    }

    /// Resolves a pointer position to a logical row, snapping `marker_frac` (`0.0..=1.0`) in the
    /// bucketed marker layout to nearby narrow hunk bands, comment ticks, or Find ticks and using
    /// exact proportional mapping on `scrub_frac` inside wide hunks or context regions.
    pub(super) fn resolve_click_row(&self, doc: &DiffDocState, marker_frac: f32, scrub_frac: f32) -> usize {
        self.resolve_marker_row(doc, marker_frac)
            .unwrap_or_else(|| resolve_scrub_row(ops::row_count(&doc.state), scrub_frac))
    }
}

fn painted_thumb_rect(ratio: f32, frac: f32, rail_h: f32) -> [f32; 4] {
    let w = (RAIL_W - 2.0).max(2.0);
    if !rail_h.is_finite() || rail_h <= 1.0 {
        return [1.0, 0.0, w, 0.0];
    }
    let h = (ratio * rail_h)
        .max(MIN_THUMB_H)
        .min(rail_h)
        .round()
        .max(2.0)
        .min(rail_h);
    let travel = (rail_h - h).max(0.0);
    let f = if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let top = (f * travel).clamp(0.0, travel).round().clamp(0.0, travel);
    [1.0, top, w, h]
}

fn scroll_viewport_rect(off_y: f32, max_y: f32, view_y: f32, rail_h: f32) -> [f32; 4] {
    let content_h = (max_y + view_y).max(1.0);
    let frac = if max_y > 0.5 && off_y.is_finite() {
        (off_y / max_y).clamp(0.0, 1.0)
    } else {
        0.0
    };
    painted_thumb_rect(view_y / content_h, frac, rail_h)
}

fn row_viewport_rect(start: usize, end: usize, total: usize, rail_h: f32) -> [f32; 4] {
    let tf = total.max(1) as f32;
    let span = end.saturating_sub(start).min(total);
    let max_start = total.saturating_sub(span);
    let frac = if max_start > 0 {
        (start.min(max_start) as f32 / max_start as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ops::viewport_painted_rect(span as f32 / tf, frac, rail_h)
}

#[inline]
pub(super) fn row_to_bucket(row: usize, total: usize) -> usize {
    if total == 0 {
        0
    } else {
        (row.saturating_mul(BUCKETS) / total).min(BUCKETS - 1)
    }
}

#[inline]
pub(super) fn row_to_tick_bucket(row: usize, total: usize) -> usize {
    if total == 0 {
        0
    } else {
        (row.saturating_mul(MAX_TICKS) / total).min(MAX_TICKS - 1)
    }
}

#[inline]
pub(super) fn frac_to_bucket(frac: f32) -> u8 {
    ((frac.clamp(0.0, 1.0) * BUCKETS as f32).floor() as usize).min(BUCKETS - 1) as u8
}

#[inline]
pub(super) fn frac_to_tick_bucket(frac: f32) -> u8 {
    ((frac.clamp(0.0, 1.0) * MAX_TICKS as f32).floor() as usize).min(MAX_TICKS - 1) as u8
}

#[inline]
pub(super) fn resolve_scrub_row(total: usize, frac: f32) -> usize {
    if total <= 1 || !frac.is_finite() {
        0
    } else {
        ((frac.clamp(0.0, 1.0) * (total - 1) as f32).round() as usize).min(total - 1)
    }
}

pub(super) fn nearest_tick(ticks: &[OverviewTick], target: u8) -> Option<&OverviewTick> {
    ticks
        .iter()
        .filter(|t| t.bucket.abs_diff(target) <= 1)
        .min_by_key(|t| (t.bucket.abs_diff(target), !t.active))
}

pub(super) fn nearest_band(bands: &[OverviewBand], target: u8) -> Option<&OverviewBand> {
    if let Some(exact) = bands
        .iter()
        .find(|b| target >= b.start_bucket && target < b.end_bucket)
    {
        return Some(exact);
    }
    bands
        .iter()
        .filter(|b| {
            let end_incl = b.end_bucket.saturating_sub(1);
            target.abs_diff(b.start_bucket) <= 1 || target.abs_diff(end_incl) <= 1
        })
        .min_by_key(|b| {
            let end_incl = b.end_bucket.saturating_sub(1);
            target
                .abs_diff(b.start_bucket)
                .min(target.abs_diff(end_incl))
        })
}

/// Jumps `doc` to logical displayed `row`, honoring sticky file headers without expanding
/// collapsed files or folded context gaps.
pub fn jump_to_row(doc: &mut DiffDocState, row: usize, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    { split_bridge::jump_to_row(doc, row, tx); }
    #[cfg(not(target_arch = "wasm32"))]
    jump_to_row_impl(doc, row, tx);
}

fn jump_to_row_impl(doc: &mut DiffDocState, row: usize, tx: &mut Tx) {
    let total = ops::row_count(&doc.state);
    if total == 0 { return; }
    let target = row.min(total - 1);
    let Some(meta) = ops::row_meta(&doc.state, target) else { return; };
    tx.instant();
    match meta.kind {
        DiffRowKind::FileHeader => ops::scroll_to_file(&mut doc.state, meta.file, tx),
        DiffRowKind::Line => {
            if let Some(n) = meta.new_line {
                ops::scroll_to_line(&mut doc.state, meta.file, LineRef::new(Side::New, n), tx);
            } else if let Some(o) = meta.old_line {
                ops::scroll_to_line(&mut doc.state, meta.file, LineRef::new(Side::Old, o), tx);
            } else {
                ops::scroll_to_file(&mut doc.state, meta.file, tx);
            }
        }
        DiffRowKind::Gap(_) | DiffRowKind::FileNote => {
            if let Some(lr) = nearest_visible_line(doc, target, meta.file) {
                ops::scroll_to_line(&mut doc.state, meta.file, lr, tx);
            } else {
                ops::scroll_to_file(&mut doc.state, meta.file, tx);
            }
        }
    }
    doc.overview.preview_viewport_at(&doc.state, target);
}

fn nearest_visible_line(doc: &DiffDocState, from: usize, file: usize) -> Option<LineRef> {
    let total = ops::row_count(&doc.state);
    for d in 1..=32usize {
        for cand in [from.checked_add(d).filter(|&r| r < total), from.checked_sub(d)] {
            if let Some(r) = cand
                && let Some(m) = ops::row_meta(&doc.state, r)
                && m.file == file
                && m.kind == DiffRowKind::Line
            {
                if let Some(n) = m.new_line {
                    return Some(LineRef::new(Side::New, n));
                }
                if let Some(o) = m.old_line {
                    return Some(LineRef::new(Side::Old, o));
                }
            }
        }
    }
    None
}

pub(super) fn apply_rail_event(doc: &mut DiffDocState, ev: RailEvent, tx: &mut Tx) {
    let effects = step_rail_impl(&mut doc.overview.mode, ev);
    if let Some(row) = effects.jump_row {
        jump_to_row_impl(doc, row, tx);
    }
    if !effects.redraw && effects.jump_row.is_none() {
        tx.live_only();
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod ops {
    use std::ops::Range;
    use rune::Tx;
    use rune_kit::diff::{DiffMode, DiffRowMeta, DiffState, FileDiff, LineRef, Side};
    use super::{DiffDocState, ViewportLive, painted_thumb_rect, scroll_viewport_rect, state_ops};
    #[inline] pub(super) fn row_count(st: &DiffState) -> usize { state_ops::row_count(st) }
    #[inline] pub(super) fn visible_rows(st: &DiffState) -> Range<usize> { state_ops::visible_rows(st) }
    #[inline] pub(super) fn files(st: &DiffState) -> &[FileDiff] { state_ops::files(st) }
    #[inline] pub(super) fn files_ptr(st: &DiffState) -> usize { st.files_ptr() }
    #[inline] pub(super) fn file_path(f: &FileDiff) -> &str { f.path() }
    #[inline] pub(super) fn keys_rev(st: &DiffState) -> u64 { state_ops::keys_rev(st) }
    #[inline] pub(super) fn mode(st: &DiffState) -> DiffMode { state_ops::mode(st) }
    #[inline] pub(super) fn only(st: &DiffState) -> Option<usize> { state_ops::only(st) }
    #[inline] pub(super) fn collapsed(st: &DiffState, f: usize) -> bool { state_ops::collapsed(st, f) }
    #[inline] pub(super) fn row_meta(st: &DiffState, i: usize) -> Option<DiffRowMeta> { state_ops::row_meta(st, i) }
    #[inline] pub(super) fn row_of_line(st: &DiffState, f: usize, side: Side, line: u32) -> Option<usize> { state_ops::row_of_line(st, f, side, line) }
    #[inline] pub(super) fn scroll_to_file(st: &mut DiffState, f: usize, tx: &mut Tx) { state_ops::scroll_to_file(st, f, tx); }
    #[inline] pub(super) fn scroll_to_line(st: &mut DiffState, f: usize, lr: LineRef, tx: &mut Tx) { state_ops::scroll_to_line(st, f, lr, tx); }
    #[inline] pub(super) fn find_rev(doc: &DiffDocState) -> u64 { doc.find_rev() }
    #[inline] pub(super) fn for_each_find_hit(doc: &DiffDocState, mut f: impl FnMut(usize, Side, u32, bool)) { for (a, b, c, d) in doc.find_hit_lines() { f(a, b, c, d); } }
    #[inline] pub(super) fn viewport_apply_scroll(vp: &ViewportLive, o: f32, m: f32, v: f32, s: bool) { vp.apply_scroll(o, m, v, s); }
    #[inline] pub(super) fn viewport_write_thumb(vp: &ViewportLive, n: [f32; 4], s: bool) { vp.write_thumb(n, s); }
    #[inline] pub(super) fn viewport_snap_thumb(vp: &ViewportLive, n: [f32; 4]) { vp.thumb_rect.snap(n); }
    #[inline] pub(super) fn viewport_thumb_h(vp: &ViewportLive) -> f32 { vp.thumb_rect.get()[3] }
    #[inline] pub(super) fn viewport_scroll_rect(o: f32, m: f32, v: f32, h: f32) -> [f32; 4] { scroll_viewport_rect(o, m, v, h) }
    #[inline] pub(super) fn viewport_painted_rect(r: f32, f: f32, h: f32) -> [f32; 4] { painted_thumb_rect(r, f, h) }
    #[inline] pub(super) fn viewport_clear(vp: &ViewportLive) { vp.clear(); }
    #[inline] pub(super) fn path_split(path: &str) -> (&str, &str) { opencode_kit::path::split(path) }
    #[inline] pub(super) fn diff_label() -> &'static str { opencode_i18n::t!("rune.diff.label") }
}
