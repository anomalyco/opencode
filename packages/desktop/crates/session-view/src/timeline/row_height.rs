//! Resting-height seeds are opt-in per row. Prose and settled user prompts dominate remount
//! cost; folding tool, footer and Working rows deliberately use Rune's estimate until laid out.
//! Never key a historical row on the transcript revision or another tab's disclosures.
mod inner;
mod summary;
mod text_scan;
mod text_scan_bytes;

use opencode_kit::model::Transcript;
use opencode_kit::model::md_scan::{
    CANONICAL_COL_W_TENTHS, ESTIMATE_MAX_BYTES, MarkdownSink, cap_utf8, code_line_tenths,
    plain_visible_tenths, scan_markdown, wrapped_lines,
};
use crate::{TimelineHost, palette::Pal};
use super::RowSpec;

pub(super) use text_scan::{
    FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_IMG, FLAG_INDENT_FENCE, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_PIPE,
    FLAG_SES, FLAG_SES_RAW, FLAG_TABLE, FLAG_TICK, FLAG_UI, FLAG_VIDEO, TextScan, reply_facts, thought_facts, with_reply, text_scan, text_scan_prefix, text_scan_prose,
};

/// Minimum column width (pt) below which cold estimation bails out rather than clamping upward.
const MIN_ESTIMATE_COL_W: f32 = 160.0;
const MIN_ROW_ESTIMATE: f32 = PROSE_LINE_H;
const MAX_ESTIMATE: f32 = 4096.0;
// Conservative per-line floors (pt), strictly below actual typography:
// prose `MD` 22.4 / `MD_H` 21.0..25.5 (>= 19.0 pt after `prose_bottom_trim`),
// code `CODE` 20.0 (+24 pad omitted), table header 34.0 / body 36.0, bubble `BUBBLE` 21.0 (+16 pad).
const PROSE_LINE_H: f32 = 18.0;
const CODE_LINE_H: f32 = 18.0;
const TABLE_ROW_H: f32 = 18.0;
const USER_LINE_H: f32 = 19.0;
const USER_PAD_Y: f32 = 12.0;
/// Strictly below the real folded user-bubble height (`8 * 21 + 26 toggle + 16 pad = 210 pt`).
const USER_FOLDED_CAP: f32 = (crate::fold::SHOW as f32) * USER_LINE_H + 20.0;

#[derive(Clone, Copy)]
pub(super) struct LayoutInfo { pub(super) hash: u64, pub(super) widthless: u64, pub(super) col_w: Option<f32> }

/// Layout key published by `panels::view::resize_handle` while a horizontal divider drag or
/// sidebar/side-region width spring is in flight.
pub(super) const ESTIMATE_WIDTH_KEY: &str = "timeline-estimate-width";

fn held_width_bits(r: [f32; 4]) -> u32 {
    r[2].to_bits()
}

fn keep_rect_unit(_: [f32; 4]) {}

/// Pre-flight timeline width while a horizontal divider drag or width spring is active. Uses a
/// single non-capturing `Same::Static` projection so all readers share one `LayoutRead` entry and
/// invalidate only on hold entry or exit.
#[inline]
pub(crate) fn held_width() -> Option<f32> {
    rune::memo::layout_with(ESTIMATE_WIDTH_KEY, held_width_bits)
        .map(f32::from_bits)
        .filter(|w| w.is_finite())
}

/// Keeps `key` warm in Rune's layout-read cache without tracking geometry changes, returning
/// whether `key` currently has a recorded rect.
#[inline]
pub(crate) fn keep_layout_rect(key: &str) -> bool {
    rune::memo::layout_with(key, keep_rect_unit).is_some()
}

/// Returns `true` when `timeline-estimate-width` is active and keeps every key in `keys` warm in
/// Rune's layout-read cache without tracking width or position changes until settle.
#[inline]
pub(crate) fn hold_layout_rects(keys: &[&str]) -> bool {
    if held_width().is_none() {
        return false;
    }
    for &key in keys {
        let _ = keep_layout_rect(key);
    }
    true
}

/// 4 pt bucketed column width for wrap-sensitive `Calls::Files` height-shape checks.
#[inline]
pub(super) fn files_col_bucket<S: TimelineHost>(s: &S, session: &str) -> Option<u32> {
    inner::files_col_bucket(s, session)
}

#[inline]
pub(super) fn layout<S: TimelineHost>(s: &S, p: &Pal, scroll_key: &str, primary: bool) -> LayoutInfo {
    inner::layout(s, p, scroll_key, primary)
}

thread_local! {
    /// UI-thread `Tracked` cell touched when `crate::poll_math` reports a finished LaTeX render,
    /// so `VirtualList::sync_known_heights_checked` invalidates cached scans for timelines with
    /// resting math rows even while the enclosing `timeline-fade` region is reused.
    static MATH_GEN: rune::Tracked<()> = rune::Tracked::new(());
}

/// Records that at least one background display-math render finished on this thread.
pub(crate) fn note_math_changed() {
    MATH_GEN.with(rune::Tracked::touch);
}

#[inline]
fn record_math_read() {
    MATH_GEN.with(|m| rune::Tracked::token(m).record());
}

#[inline]
fn math_version() -> u64 {
    MATH_GEN.with(rune::Tracked::version)
}

/// Reads and subscribes the active memo/region to `MATH_GEN`, bumped whenever `poll_math` lands a
/// finished background LaTeX rasterization.
#[inline]
pub(crate) fn math_version_tracked() -> u64 {
    record_math_read();
    math_version()
}

/// Subscribes the active memo/region to `MATH_GEN` and returns row `key`'s per-row math version.
#[inline]
pub(super) fn math_row_version_tracked(key: &str) -> u64 {
    record_math_read();
    rune_kit::math::version(key)
}

/// Version stamp for `El::virtual_row_heights_version`.
///
/// Pauses `Tracked` recording so reading version inputs never subscribes the enclosing
/// `timeline-fade` region to extra cells (`media_store`, `speech`, etc.). Covers every
/// non-`Tracked` / session-wide input read inside `.virtual_row_heights(...)`,
/// `Marks::height_for`, `layout`, and `shape` so steady-state commits (composer keystrokes,
/// `plugin:perf` ticks, live scrolling, warm tab returns) skip scanning `0..specs.len()`.
/// `marks.resting_stamp()` is decoupled from live layout rect updates, new mark insertions,
/// and LRU evictions so scrolling never triggers `invalidate_generation()` storms.
///
/// Tail content and appended row count deliberately do not enter the stamp: the newest span
/// of a busy turn has no supplied known heights, so Rune measures it while keeping the prefix. Edits
/// before that span and new turn boundaries advance `Projection::heights_generation`.
///
/// Includes per-session stamps for untracked `TimelineHost` accessors (`expanded`, `working_state`,
/// `line_hold`, `code_wrap_session_stamp`) so warm `RecentVirtuals` height scans stay reactive without
/// subscribing to global `Tracked` cells across unrelated tabs.
#[inline]
pub(super) fn heights_version<S: TimelineHost>(
    s: &S,
    session: &str,
    specs: &super::Projection,
    marks: &crate::recall::Marks,
    layout: u64,
) -> u64 {
    inner::heights_version(s, session, specs, marks, layout)
}

/// Whether `TurnText` row `row_key` on `session` is currently in `Handoff::Settling`.
/// Reads `working_state` tracked so `VirtualList::row_reads` invalidates on `Settling -> Settled`.
#[inline]
pub(super) fn is_turn_text_settling<S: TimelineHost>(s: &S, session: &str, row_key: &str) -> bool {
    s.working_state().is_settling_row_key(session, row_key)
}

#[inline]
pub(super) fn shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> {
    inner::shape(s, t, r, layout, false)
}

/// Prefix edits have their own revision; pause reveal/working reads to keep the suffix cache hot.
#[inline]
pub(super) fn prefix_shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> {
    inner::shape(s, t, r, layout, true)
}

/// Version stamp for `El::virtual_row_estimates_version`: omits `marks.resting_stamp()` and async
/// media/math versions so recalled writes, image decodes, and tail token deltas never trigger a
/// `0..specs.len()` scan. Rune skips already-measured rows even when this version bumps.
#[inline]
pub(super) fn estimates_version<S: TimelineHost>(s: &S, session: &str, specs: &super::Projection, layout: u64, settling: Option<&str>) -> u64 {
    inner::estimates_version(s, session, specs, layout, settling)
}

/// Active `Handoff::Settling` `TurnText` row key on `session` (if any), snapshotted once per
/// timeline build under `Paused` so `estimate` skips only that settling row in O(1).
#[inline]
pub(super) fn settling_row<S: TimelineHost>(s: &S, session: &str) -> Option<Box<str>> {
    let _paused = rune::tracked::Paused::new();
    (!s.is_session_live(session)).then(|| s.working_state().settling_row_key(session).map(Box::from)).flatten()
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    text_scan::rest_trim(has_active, full_rest); summary::rest_trim(has_active, full_rest);
    super::user_markdown::rest_trim(has_active, full_rest); crate::fold::rest_trim(has_active, full_rest);
}
pub(super) fn cache_bytes() -> usize {
    text_scan::cache_bytes().saturating_add(summary::cache_bytes()).saturating_add(super::user_markdown::cache_bytes()).saturating_add(crate::fold::cache_bytes())
}

/// Conservative unmeasured-only lower-bound row height estimate for `El::virtual_row_estimates`.
/// Only estimates `User` prompts and settled `TurnText` rows; collapsible/media rows return `None`.
/// Caller (`timeline/mod.rs`) holds `rune::tracked::Paused` around this call.
#[inline]
pub(super) fn estimate<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, col_w: f32, fold_user: bool, wrap_code: bool, settling_row: Option<&str>,
) -> Option<f32> {
    inner::estimate(s, t, r, col_w, fold_user, wrap_code, settling_row)
}


#[inline]
fn finalize_estimate(h: f32) -> Option<f32> {
    (h.is_finite() && h > 0.0).then(|| h.clamp(MIN_ROW_ESTIMATE, MAX_ESTIMATE))
}


fn estimate_user(id: &str, text: &str, col_w: f32, fold_user: bool, oversized: bool) -> Option<f32> {
    let slice = cap_utf8(text, ESTIMATE_MAX_BYTES).trim_end();
    // Narrow comment-card bubbles use a fixed 342 pt width (`parts.rs`, > `col_w * 0.82` when `col_w < 417.1`).
    if slice.is_empty() || (!oversized && slice.contains("ses_")) || !opencode_kit::mention::user_mentions(id).is_empty()
        || (col_w * 0.82 < 342.0 && !opencode_kit::model::user_comments(id).is_empty()) { return None; }
    let bubble_w = (col_w * 0.82).min(crate::style::bubble_max()) - 24.0;
    if !bubble_w.is_finite() || bubble_w <= 0.0 { return None; }
    let bubble_w_tenths = (bubble_w * 10.0).ceil() as usize;
    if bubble_w_tenths == 0 { return None; }
    let (cap, mut lines) = (if fold_user { USER_FOLDED_CAP } else { MAX_ESTIMATE }, 0usize);
    for raw in slice.split('\n') {
        lines = lines.saturating_add(wrapped_lines(plain_visible_tenths(raw.strip_suffix('\r').unwrap_or(raw)), bubble_w_tenths));
        if (lines as f32) * USER_LINE_H + USER_PAD_Y >= cap { return finalize_estimate(cap); }
    }
    finalize_estimate(((lines as f32) * USER_LINE_H + USER_PAD_Y).min(cap))
}


struct DirectTotals { col_w_tenths: usize, wrap_code: bool, prose_lines: usize, code_lines: usize, table_rows: usize }
impl MarkdownSink for DirectTotals {
    #[inline]
    fn push_prose(&mut self, tenths: usize) {
        if tenths > 0 { self.prose_lines = self.prose_lines.saturating_add(wrapped_lines(tenths, self.col_w_tenths)); }
    }
    #[inline]
    fn push_code(&mut self, wrappable: bool, body: &str) {
        let n = if self.wrap_code && wrappable { wrapped_lines(code_line_tenths(body), self.col_w_tenths) } else { 1 };
        self.code_lines = self.code_lines.saturating_add(n);
    }
    #[inline]
    fn push_table_row(&mut self) { self.table_rows = self.table_rows.saturating_add(1); }
}

fn estimate_markdown(body: &str, col_w_tenths: usize, wrap_code: bool) -> Option<f32> {
    let mut totals = DirectTotals { col_w_tenths, wrap_code, prose_lines: 0, code_lines: 0, table_rows: 0 };
    if !scan_markdown(body, &mut totals) { return None; }
    finalize_estimate((totals.prose_lines as f32) * PROSE_LINE_H + (totals.code_lines as f32) * CODE_LINE_H + (totals.table_rows as f32) * TABLE_ROW_H)
}

const _: () = {
    assert!((opencode_ui::style::CONTENT_W * 10.0) as usize == CANONICAL_COL_W_TENTHS);
    assert!(PROSE_LINE_H == CODE_LINE_H && CODE_LINE_H == TABLE_ROW_H);
};
