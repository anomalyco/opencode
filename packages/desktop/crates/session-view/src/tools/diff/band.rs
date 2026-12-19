//! Band-coalesced rendering for contiguous unwrapped inline diff lines (`tools::diff`).
//!
//! Coalesces runs of up to [`BAND_LINES`] (`16`) contiguous pure-ASCII diff/context lines proven
//! to fit within the measured diff card width under a verified fixed-pitch monospace font into:
//! - ONE multi-line right-aligned gutter `El::text` (`1` `parley::Layout<Ink>` instead of up to `16`),
//! - ONE multi-line syntax/word-highlighted code `El::text` (`1` `parley::Layout<Ink>` instead of
//!   up to `16`),
//! - Merged add/del background and 2 px left-bar rects per contiguous run, plus per-row hover
//!   strips for neutral rows (`hover_passes_below` on the selectable code text).
//!
//! Unmeasured cards, proportional custom code fonts, lines with font-weight overrides, long lines,
//! non-ASCII lines, and all-empty runs stay on the existing per-row `.wrap_anywhere()` path.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::{Align, Color, ColorSpan, El, Span, col, el, row, text};
use rune_kit::diff::{FileDiff, LineKind};
use rune_kit::syntax::{Paint, SyntaxTheme};
use rustc_hash::{FxHashMap, FxHasher};

use super::super::diff_cache::{DiffLineHighlights, Item, PreparedDiff};
use super::keys::fmt_line_no;
use super::{Look, ROW, TAB, TabStops, expand_tabs};
use crate::style::{INSTANT, readable};

/// Maximum logical lines coalesced into one unwrapped inline diff band (matches
/// `tools/console.rs` and `opencode-code-view/src/prepared.rs`).
pub(super) const BAND_LINES: usize = 16;
const LAST_BUCKET_CAP: usize = 256;

/// `(MediaStore::id, card scope)`: isolates buckets per `(window, server)` store and card frame.
type BucketKey = (u64, u64);

#[derive(Clone, Copy)]
pub(in super::super) enum DiffEntry {
    Single(usize),
    Band { start: usize, len: usize },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowTone {
    Neutral,
    Added,
    Removed,
}

thread_local! {
    /// Cached `(font_epoch, verified_cell_advance)` for `CODE.lh(ROW)` so fixed-pitch monospace
    /// verification runs once per font-epoch change rather than per diff card.
    static MONO_ADVANCE: Cell<(u64, Option<f32>)> = const { Cell::new((u64::MAX, None)) };
    /// Last live 16-pt width bucket per `(store_id, scope)`, reused while `timeline-estimate-width`
    /// holds layout during a horizontal divider drag or width spring.
    static LAST_BUCKET: RefCell<FxHashMap<BucketKey, u32>> = RefCell::new(FxHashMap::default());
    static LAST_BUCKET_REST_HOOK: Cell<bool> = const { Cell::new(false) };
    /// Sync scratch slot filled by [`seed_width_bucket`] so a cold mount mid-flight seeds once.
    static SEEDED_BUCKET: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Clears cached diff-card width buckets and releases table capacity on rest.
pub(in super::super) fn clear_on_rest() {
    LAST_BUCKET
        .try_with(|c| {
            if let Ok(mut m) = c.try_borrow_mut() {
                m.clear();
                m.shrink_to_fit();
            }
        })
        .ok();
    SEEDED_BUCKET.try_with(|c| c.set(None)).ok();
}

#[inline]
fn width_bucket(r: [f32; 4]) -> u32 {
    if r[2].is_finite() && r[2] > 0.0 {
        (r[2] / 16.0).floor() as u32
    } else {
        0
    }
}

fn seed_width_bucket(r: [f32; 4]) -> bool {
    let b = width_bucket(r);
    SEEDED_BUCKET.try_with(|c| c.set(Some(b))).ok();
    b > 0
}

fn peek_and_keep_bucket(card_key: &str) -> Option<u32> {
    SEEDED_BUCKET.try_with(|c| c.set(None)).ok();
    let ok = rune::memo::layout_with(card_key, seed_width_bucket).unwrap_or(false);
    SEEDED_BUCKET
        .try_with(Cell::take)
        .ok()
        .flatten()
        .filter(|&b| ok && b > 0)
}

fn read_bucket(key: BucketKey) -> Option<u32> {
    LAST_BUCKET
        .try_with(|c| c.try_borrow().ok().and_then(|m| m.get(&key).copied()))
        .ok()
        .flatten()
}

fn write_bucket(key: BucketKey, value: Option<u32>) {
    if value.is_some() {
        LAST_BUCKET_REST_HOOK
            .try_with(|d| {
                if !d.replace(true) {
                    rune::register_thread_rest_hook(clear_on_rest);
                }
            })
            .ok();
    }
    LAST_BUCKET
        .try_with(|c| {
            let Ok(mut m) = c.try_borrow_mut() else {
                return;
            };
            let Some(b) = value else {
                m.remove(&key);
                return;
            };
            if m.len() >= LAST_BUCKET_CAP && !m.contains_key(&key) {
                m.clear();
            }
            m.insert(key, b);
        })
        .ok();
}

/// Verified fixed-pitch cell advance (`widest` across all 95 printable ASCII glyphs) for `font`,
/// or `None` when fonts are unmeasured or the active code font is proportional (`!fixed_pitch`).
fn verified_mono_advance(font: rune::TextStyle) -> Option<f32> {
    let ep = rune::text::font_epoch();
    MONO_ADVANCE.with(|cell| {
        let (cached_ep, cached_adv) = cell.get();
        if cached_ep == ep {
            return cached_adv;
        }
        let (advances, widest, fixed_pitch) = rune::text::ascii_metrics(font)?;
        let verified = if fixed_pitch && widest.is_finite() && widest > 0.0 {
            let max_adv = advances.iter().copied().fold(0.0f32, f32::max);
            (max_adv.is_finite() && max_adv > 0.0).then(|| widest.max(max_adv))
        } else {
            None
        };
        cell.set((ep, verified));
        verified
    })
}

/// Conservative ASCII column budget guaranteed to fit on a single visual line inside this mounted
/// diff card (`card_key`) without wrapping.
///
/// Requires both:
/// 1. A verified fixed-pitch monospace code font via [`rune::text::ascii_metrics`] (falling back
///    to `0` for proportional custom code fonts), and
/// 2. A real laid-out width for `card_key` via `rune::memo::layout_with` (floored in 16-pt
///    buckets; returns `0` when unmeasured so lines never clip on cold frame 0).
pub(super) fn max_unwrapped_cols(store_id: u64, scope: u64, card_key: &str, look: &Look) -> usize {
    if look.assistive {
        return 0;
    }
    let Some(mono_adv) = verified_mono_advance(look.font) else {
        return 0;
    };
    if !look.ch.is_finite() || look.ch <= 0.0 {
        return 0;
    }
    let cell_adv = mono_adv.max(look.ch);
    // Ensure gutter digits also fit strictly inside `look.numbers` without wrapping.
    if look.numbers < (look.digits as f32 + 1.0) * cell_adv {
        return 0;
    }
    let key: BucketKey = (store_id, scope);
    let b = if crate::timeline::held_width().is_some() {
        if let Some(cached) = read_bucket(key) {
            let _ = crate::timeline::keep_layout_rect(card_key);
            Some(cached)
        } else {
            // Cold mount or cleared/evicted bucket mid-flight: seed once from any available rect
            // via a positive-bucket (`b > 0`) `Same::Static` projection so later width steps stay frozen.
            let seeded = peek_and_keep_bucket(card_key);
            if seeded.is_some() {
                write_bucket(key, seeded);
            }
            seeded
        }
    } else {
        let live = rune::memo::layout_with(card_key, width_bucket).filter(|&b| b > 0);
        write_bucket(key, live);
        live
    };
    let Some(b) = b else {
        return 0;
    };
    let card_w = (b as f32) * 16.0;
    let code_w = (card_w - look.numbers - 3.0 * look.ch).max(0.0);
    if code_w <= 2.0 * cell_adv {
        0
    } else {
        ((code_w / cell_adv).floor() as usize).saturating_sub(2)
    }
}

/// True iff `raw` is pure printable ASCII (plus `'\t'`) whose tab-expanded width fits strictly
/// within `max_cols`, guaranteeing fixed `1 * ROW` height in a verified fixed-pitch monospace font.
#[inline]
fn line_fits_unwrapped(raw: &str, max_cols: usize) -> bool {
    if max_cols == 0 {
        return false;
    }
    let mut cols = 0usize;
    for b in raw.bytes() {
        if b == b'\t' {
            cols += TAB.len();
        } else if (0x20..=0x7e).contains(&b) {
            cols += 1;
        } else {
            return false;
        }
        if cols > max_cols {
            return false;
        }
    }
    true
}

#[inline]
fn has_weight_override(theme: &SyntaxTheme, highlights: DiffLineHighlights<'_>) -> bool {
    highlights
        .iter()
        .any(|(_, _, paint)| matches!(paint, Paint::Kind(k) if theme.weight(k).is_some()))
}

#[inline]
fn item_text<'a>(item: Item, fd: &'a FileDiff, prepared: &PreparedDiff) -> Option<&'a str> {
    match item {
        Item::Line(hi, li) => Some(fd.hunks[hi].lines[li].text.as_str()),
        Item::GapLine(gi, off) => {
            let gap = prepared.gaps()[gi];
            let (old_no, new_no) = (
                gap.old_start.saturating_add(off as u32),
                gap.new_start.saturating_add(off as u32),
            );
            Some(fd.context_line(old_no, new_no).unwrap_or(""))
        }
        Item::Separator(_) | Item::Gap(_) | Item::GapCollapse(_) => None,
    }
}

#[inline]
fn item_highlights<'a>(
    item: Item,
    fd: &FileDiff,
    prepared: &'a PreparedDiff,
) -> DiffLineHighlights<'a> {
    match item {
        Item::Line(hi, li) => prepared.hunk_line_highlights(hi, &fd.hunks[hi], li),
        Item::GapLine(gi, off) => prepared.gap_line_highlights(gi, fd, off),
        Item::Separator(_) | Item::Gap(_) | Item::GapCollapse(_) => DiffLineHighlights::EMPTY,
    }
}

#[inline]
fn item_text_and_highlights<'a>(
    item: Item,
    fd: &'a FileDiff,
    prepared: &'a PreparedDiff,
) -> Option<(&'a str, DiffLineHighlights<'a>)> {
    let raw = item_text(item, fd, prepared)?;
    Some((raw, item_highlights(item, fd, prepared)))
}

/// Partitions `items` into coalesced unwrapped bands (`2..=BAND_LINES`) and single-row items
/// (gaps, separators, wrapped/non-ASCII/weighted lines, all-empty runs, and isolated 1-line runs).
pub(super) fn plan_entries(
    items: &[Item],
    fd: &FileDiff,
    prepared: &PreparedDiff,
    theme: &SyntaxTheme,
    max_cols: usize,
) -> Vec<DiffEntry> {
    if max_cols == 0 {
        return (0..items.len()).map(DiffEntry::Single).collect();
    }
    let check_weights = theme.has_weights() && prepared.has_syntax();
    // Check raw text and width before querying highlights so unweighted themes, plain-text diffs,
    // empty lines, and non-fitting lines never force lazy off-screen chunk lexing.
    let eligible = |idx: usize| -> Option<bool> {
        let item = items[idx];
        let raw = item_text(item, fd, prepared)?;
        if !line_fits_unwrapped(raw, max_cols) {
            return None;
        }
        let non_empty = !raw.is_empty();
        // `diff_cache::chunks` emits zero spans for empty lines (`at == end`), so only non-empty
        // lines can carry a weighted token when `check_weights` is `true`.
        if check_weights
            && non_empty
            && has_weight_override(theme, item_highlights(item, fd, prepared))
        {
            return None;
        }
        Some(non_empty)
    };
    let mut out = Vec::with_capacity(items.len().div_ceil(4).max(1));
    let mut i = 0;
    while i < items.len() {
        let Some(first_non_empty) = eligible(i) else {
            out.push(DiffEntry::Single(i));
            i += 1;
            continue;
        };
        let limit = (i + BAND_LINES).min(items.len());
        let mut end = i + 1;
        let mut has_non_empty = first_non_empty;
        let mut last_non_empty = first_non_empty.then_some(i);
        while end < limit {
            let Some(ne) = eligible(end) else { break };
            if ne {
                has_non_empty = true;
                last_non_empty = Some(end);
            }
            end += 1;
        }
        // Never coalesce an all-empty run (every line `""`), and when hitting the `BAND_LINES` cap
        // with more eligible lines following, back off trailing empty lines so they start the next
        // band instead of ending this one with trailing newlines.
        if !has_non_empty {
            for idx in i..end {
                out.push(DiffEntry::Single(idx));
            }
            i = end;
            continue;
        }
        if end == limit
            && end < items.len()
            && eligible(end).is_some()
            && let Some(lne) = last_non_empty
            && lne + 1 < end
            && lne + 1 - i >= 2
        {
            end = lne + 1;
        }
        let len = end - i;
        if len >= 2 {
            out.push(DiffEntry::Band { start: i, len });
            i = end;
        } else {
            out.push(DiffEntry::Single(i));
            i += 1;
        }
    }
    out
}

/// Whether `highlights` over a `len`-byte line can be emitted as compact 24-byte [`ColorSpan`]s
/// (ordered, disjoint, in-bounds, and carrying no font-weight override under `theme`).
pub(super) fn is_color_span_eligible(
    theme: &SyntaxTheme,
    len: usize,
    highlights: DiffLineHighlights<'_>,
) -> bool {
    if u32::try_from(len).is_err() {
        return false;
    }
    if highlights.is_empty() {
        return true;
    }
    let check_weights = theme.has_weights();
    let mut prev_end = 0usize;
    for (start, end, paint) in highlights.iter() {
        if start > end || end > len || start < prev_end {
            return false;
        }
        if check_weights
            && let Paint::Kind(k) = paint
            && theme.weight(k).is_some()
        {
            return false;
        }
        prev_end = end;
    }
    true
}

/// Builds a single color-span-eligible diff line without allocating a `String` on untabbed lines
/// (~99% of source lines): borrows `raw` directly into `text` and skips span allocation when
/// `highlights` is empty. Tabbed lines delegate to [`push_expanded_color_spans`] so tab expansion
/// and byte-offset shifting stay in one place.
pub(super) fn single_line_color_text(
    raw: &str,
    highlights: DiffLineHighlights<'_>,
    theme: &SyntaxTheme,
) -> El {
    if !raw.contains('\t') {
        let t = text(raw);
        if highlights.is_empty() {
            return t;
        }
        let spans: Rc<[ColorSpan]> = highlights
            .iter()
            .filter_map(|(start, end, paint)| {
                (start < end).then(|| ColorSpan::new(start as u32, end as u32, theme.paint(paint)))
            })
            .collect();
        return if spans.is_empty() {
            t
        } else {
            t.color_spans_shared(spans)
        };
    }
    let mut shown = String::with_capacity(raw.len() + super::INLINE_TABS);
    let mut cspans = Vec::with_capacity(highlights.len());
    push_expanded_color_spans(raw, highlights, theme, &mut shown, &mut cspans);
    if cspans.is_empty() {
        text(shown)
    } else {
        text(shown).color_spans_shared(Rc::from(cspans))
    }
}

/// Appends tab-expanded `raw` into `out_text` and pushes shifted compact [`ColorSpan`]s for
/// `highlights` directly into `out_spans` with zero intermediate per-line allocations.
fn push_expanded_color_spans(
    raw: &str,
    highlights: DiffLineHighlights<'_>,
    theme: &SyntaxTheme,
    out_text: &mut String,
    out_spans: &mut Vec<ColorSpan>,
) {
    let base = out_text.len();
    if !raw.contains('\t') {
        out_text.push_str(raw);
        for (start, end, paint) in highlights.iter() {
            if start < end {
                out_spans.push(ColorSpan::new(
                    (base + start) as u32,
                    (base + end) as u32,
                    theme.paint(paint),
                ));
            }
        }
        return;
    }
    let mut stops = TabStops::new();
    let mut last = 0;
    for (t, _) in raw.match_indices('\t') {
        out_text.push_str(&raw[last..t]);
        out_text.push_str(TAB);
        stops.push(t as u32);
        last = t + 1;
    }
    out_text.push_str(&raw[last..]);
    let tabs = stops.as_slice();
    let shift = |at: usize| -> u32 {
        let at32 = at as u32;
        (base + at) as u32 + (TAB.len() as u32 - 1) * tabs.partition_point(|&t| t < at32) as u32
    };
    for (start, end, paint) in highlights.iter() {
        if start < end {
            let s = shift(start);
            let e = shift(end);
            if s < e {
                out_spans.push(ColorSpan::new(s, e, theme.paint(paint)));
            }
        }
    }
}

/// Hashes all content inputs of a virtualized band for `rune::memo` invalidation.
pub(super) fn band_memo_hash(items: &[Item], fd: &FileDiff, prepared: &PreparedDiff) -> u64 {
    let mut h = FxHasher::default();
    let gaps = prepared.gaps();
    for &item in items {
        match item {
            Item::Line(hi, li) => {
                let l = &fd.hunks[hi].lines[li];
                let num = if l.kind == LineKind::Removed {
                    l.old
                } else {
                    l.new
                };
                (0u8, hi, li, num, l.changes.as_slice()).hash(&mut h);
            }
            Item::GapLine(gi, off) => {
                (2u8, gi, off, gaps[gi].new_start.saturating_add(off as u32)).hash(&mut h);
            }
            _ => {}
        }
    }
    h.finish()
}

/// Renders a contiguous band of `2..=BAND_LINES` unwrapped `Item::Line` / `Item::GapLine` rows
/// using ONE coalesced gutter `Layout<Ink>`, ONE coalesced code `Layout<Ink>`, merged add/del
/// backgrounds & left bars, and per-row hover highlights for neutral lines.
pub(super) fn band_el(
    look: &Look,
    fd: &FileDiff,
    prepared: &PreparedDiff,
    slice: &[Item],
    bottom_r: f32,
) -> El {
    let p = &look.p;
    let len = slice.len().min(BAND_LINES);
    let slice = &slice[..len];
    let band_h = len as f32 * ROW;

    let mut tones = [RowTone::Neutral; BAND_LINES];
    let mut num_buf = String::with_capacity(len * 6);
    let mut num_spans: Vec<ColorSpan> = Vec::new();
    let mut active_num: Option<(u32, u32, Color)> = None;
    let mut tmp_num = [0u8; 16];
    let mut code_cap = len;
    let mut use_color_spans = true;

    for (j, &item) in slice.iter().enumerate() {
        if j > 0 {
            num_buf.push('\n');
        }
        let line_start = num_buf.len() as u32;
        let (tone, number, raw, highlights, has_word_changes) = match item {
            Item::Line(hi, li) => {
                let h = &fd.hunks[hi];
                let l = &h.lines[li];
                let hl = prepared.hunk_line_highlights(hi, h, li);
                let (tone, number, has_word) = match l.kind {
                    LineKind::Added if look.plain_add => (RowTone::Neutral, l.new, false),
                    LineKind::Added => (RowTone::Added, l.new, !l.changes.is_empty()),
                    LineKind::Removed => (RowTone::Removed, l.old, !l.changes.is_empty()),
                    _ => (RowTone::Neutral, l.new, false),
                };
                (tone, number, l.text.as_str(), hl, has_word)
            }
            Item::GapLine(gi, off) => {
                let gap = prepared.gaps()[gi];
                let (old_no, new_no) = (
                    gap.old_start.saturating_add(off as u32),
                    gap.new_start.saturating_add(off as u32),
                );
                let hl = prepared.gap_line_highlights(gi, fd, off);
                (
                    RowTone::Neutral,
                    Some(new_no),
                    fd.context_line(old_no, new_no).unwrap_or(""),
                    hl,
                    false,
                )
            }
            _ => (RowTone::Neutral, None, "", DiffLineHighlights::EMPTY, false),
        };
        tones[j] = tone;
        code_cap += raw.len();
        if use_color_spans
            && (has_word_changes || !is_color_span_eligible(&look.theme, raw.len(), highlights))
        {
            use_color_spans = false;
        }
        match number {
            Some(n) => num_buf.push_str(fmt_line_no(n, &mut tmp_num)),
            None => num_buf.push(' '),
        }
        let line_end = num_buf.len() as u32;
        let ink = match tone {
            RowTone::Added => Some(p.diff.add_bar),
            RowTone::Removed => Some(p.diff.del_bar),
            RowTone::Neutral => None,
        };
        match (ink, active_num) {
            (Some(c), Some((s0, _, cur))) if c == cur => active_num = Some((s0, line_end, cur)),
            (Some(c), prev) => {
                if let Some((s0, e0, cur)) = prev
                    && s0 < e0
                {
                    num_spans.push(ColorSpan::new(s0, e0, cur));
                }
                active_num = Some((line_start, line_end, c));
            }
            (None, prev) => {
                if let Some((s0, e0, cur)) = prev
                    && s0 < e0
                {
                    num_spans.push(ColorSpan::new(s0, e0, cur));
                }
                active_num = None;
            }
        }
    }
    if let Some((s0, e0, cur)) = active_num
        && s0 < e0
    {
        num_spans.push(ColorSpan::new(s0, e0, cur));
    }

    let mut code_buf = String::with_capacity(code_cap);
    let mut code_txt = if use_color_spans {
        let mut cspans: Vec<ColorSpan> = Vec::new();
        for (j, &item) in slice.iter().enumerate() {
            if j > 0 {
                code_buf.push('\n');
            }
            let (raw, highlights) = item_text_and_highlights(item, fd, prepared)
                .unwrap_or(("", DiffLineHighlights::EMPTY));
            push_expanded_color_spans(raw, highlights, &look.theme, &mut code_buf, &mut cspans);
        }
        let trailing_nl = code_buf.bytes().rev().take_while(|&b| b == b'\n').count();
        let t = if cspans.is_empty() {
            text(code_buf)
        } else {
            text(code_buf).color_spans_shared(Rc::from(cspans))
        };
        apply_copy_breaks(t.font(look.font).color(p.syntax.parameter), trailing_nl)
    } else {
        let mut spans: Vec<Span> = Vec::new();
        for (j, &item) in slice.iter().enumerate() {
            if j > 0 {
                code_buf.push('\n');
            }
            let base = code_buf.len() as u32;
            let (raw, highlights, changes, word): (
                &str,
                DiffLineHighlights<'_>,
                &[Range<usize>],
                Option<(Color, Color)>,
            ) = match item {
                Item::Line(hi, li) => {
                    let h = &fd.hunks[hi];
                    let l = &h.lines[li];
                    let word = match l.kind {
                        LineKind::Added if !look.plain_add => {
                            Some((p.diff.add_word, p.diff.add_word_text))
                        }
                        LineKind::Removed => Some((p.diff.del_word, p.diff.del_word_text)),
                        _ => None,
                    };
                    (
                        l.text.as_str(),
                        prepared.hunk_line_highlights(hi, h, li),
                        l.changes.as_slice(),
                        word,
                    )
                }
                Item::GapLine(gi, off) => {
                    let gap = prepared.gaps()[gi];
                    let (old_no, new_no) = (
                        gap.old_start.saturating_add(off as u32),
                        gap.new_start.saturating_add(off as u32),
                    );
                    (
                        fd.context_line(old_no, new_no).unwrap_or(""),
                        prepared.gap_line_highlights(gi, fd, off),
                        &[],
                        None,
                    )
                }
                _ => ("", DiffLineHighlights::EMPTY, &[], None),
            };
            let mut line_spans = highlights.to_spans(&look.theme);
            if let Some(word) = word {
                line_spans.extend(
                    changes
                        .iter()
                        .map(|r| Span::new(r.start, r.end).bg(word.0, 0.0).color(word.1)),
                );
            }
            let (shown, shifted) = expand_tabs(raw, line_spans);
            code_buf.push_str(&shown);
            spans.extend(shifted.into_iter().map(|mut sp| {
                sp.start = sp.start.saturating_add(base);
                sp.end = sp.end.saturating_add(base);
                sp
            }));
        }
        let trailing_nl = code_buf.bytes().rev().take_while(|&b| b == b'\n').count();
        apply_copy_breaks(
            text(code_buf)
                .font(look.font)
                .color(p.syntax.parameter)
                .spans(spans)
                .span_radius(3.0),
            trailing_nl,
        )
    };
    // Let hover fall through the selectable text to the neutral-row hover strips underneath while
    // keeping pointer press/drag text selection and I-beam cursor intact.
    code_txt = readable(p, code_txt)
        .key("c")
        .hover_passes_below()
        .grow(1.0)
        .min_w(0.0)
        .pl(2.0 * look.ch)
        .pr(look.ch);

    let mut gutter_txt = text(num_buf)
        .font(look.font)
        .color(p.faint)
        .w_full()
        .wrap()
        .align(Align::End);
    if !num_spans.is_empty() {
        gutter_txt = gutter_txt.color_spans_shared(Rc::from(num_spans));
    }
    let gutter_col = col()
        .key("n")
        .w(look.numbers)
        .h(band_h)
        .inert()
        .child(gutter_txt);

    let mut band = row().w_full().h(band_h).items_start();
    // Background layer painted strictly behind gutter & code:
    // - Added / Removed sub-runs coalesce into one fill + one 2 px bar rect.
    // - Neutral rows keep individual hover strips (`lineHoverHighlight: "both"`).
    let mut run_start = 0usize;
    while run_start < len {
        let tone = tones[run_start];
        if tone == RowTone::Neutral {
            let mut hov = el()
                .absolute(0.0, run_start as f32 * ROW)
                .w_full()
                .h(ROW)
                .hover(p.diff.hover)
                .hover_motion(INSTANT, INSTANT);
            if run_start + 1 == len && bottom_r > 0.0 {
                hov = hov.corners([0.0, 0.0, bottom_r, bottom_r]);
            }
            band = band.child(hov);
            run_start += 1;
            continue;
        }
        let mut run_end = run_start + 1;
        while run_end < len && tones[run_end] == tone {
            run_end += 1;
        }
        let (fill, bar) = match tone {
            RowTone::Added => (p.diff.add_line, p.diff.add_bar),
            RowTone::Removed => (p.diff.del_line, p.diff.del_bar),
            RowTone::Neutral => unreachable!(),
        };
        let run_y = run_start as f32 * ROW;
        let run_h = (run_end - run_start) as f32 * ROW;
        let round_here = run_end == len && bottom_r > 0.0;
        let mut bg = el()
            .absolute(0.0, run_y)
            .w_full()
            .h(run_h)
            .fill(fill)
            .inert();
        if round_here {
            bg = bg.corners([0.0, 0.0, bottom_r, bottom_r]);
        }
        let bar_h = if round_here {
            (run_h - bottom_r * 0.5).max(0.0)
        } else {
            run_h
        };
        band = band
            .child(bg)
            .child(el().absolute(0.0, run_y).w(2.0).h(bar_h).fill(bar).inert());
        run_start = run_end;
    }

    band = band.child(gutter_col).child(code_txt);
    if bottom_r > 0.0 {
        band.corners([0.0, 0.0, bottom_r, bottom_r])
    } else {
        band
    }
}

/// Preserves trailing blank lines at a band boundary when Rune's `CopyJoin` joins this band with a
/// following selectable text: because every band contains at least one non-empty line, the buffer
/// ends with `<non-newline>` + `trailing_nl` `'\n'` bytes, so asking for `trailing_nl + 1` breaks
/// after guarantees `CopyJoin` emits the one inter-band separator newline instead of eating it.
#[inline]
fn apply_copy_breaks(el: El, trailing_nl: usize) -> El {
    if trailing_nl > 0 {
        el.copy_breaks(1, (trailing_nl + 1).min(u8::MAX as usize) as u8)
    } else {
        el
    }
}
