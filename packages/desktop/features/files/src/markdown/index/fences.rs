//! Virtualized band splitting, incremental syntax highlighting, and fence-aware scanning for
//! tall fenced `Block::Code` / `Block::Diff` blocks inside Files Markdown (`#3653`).

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{CODE, UI_SMALL, text_mark};
use rune::{Color, ColorSpan, Direction, El, Span, TextHighlight, Tx, col, el, icon, rich, row, text};
use rune_kit::markdown::{Block, Inline, parse_cached_with, parse_with};
use rune_kit::syntax::{Highlight, Paint, StepBudget, Syntax, SyntaxSession, SyntaxTheme, known};
use rune_theme_opencode::icons as ic;

use super::super::blocks::{
    LineMeta, fence_open, is_atx_heading, is_fence_close, scan_atx_or_setext_offsets, unpad_inline,
};
use super::{HeadingEntry, RowEntry, VirtualDoc};
use crate::FilesHost;
use crate::links::slug;

/// Minimum line count for splitting a top-level fenced `Block::Code` / `Block::Diff` across
/// virtual rows (`48`-line bands).
pub(in crate::markdown) const MIN_SPLIT_FENCE_LINES: usize = 64;
/// Lines per virtualized fence band piece.
pub(in crate::markdown) const FENCE_BAND_LINES: usize = 48;
/// Lower-bound monospace line height in points matching `opencode_ui::style::CODE` (`lh(20.0)`).
pub(in crate::markdown) const FENCE_LINE_MIN_H: f32 = 20.0;
/// Top/bottom code-frame padding in points matching `MarkdownStyle::code_block_pad`.
pub(in crate::markdown) const FENCE_PAD_Y: f32 = 12.0;

const SHELLS: [&str; 7] = ["bash", "sh", "shell", "zsh", "fish", "console", "terminal"];
const PLAIN_TEXT: [&str; 4] = ["text", "txt", "plain", "plaintext"];

/// Discriminates split `Block::Code` vs `Block::Diff` fences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::markdown) enum SplitFenceKind {
    Code,
    Diff,
}

/// Compact per-fence metadata stored on [`VirtualDoc::split_fences`].
#[derive(Clone, Debug)]
pub(in crate::markdown) struct SplitFenceMeta {
    /// Start UTF-8 byte offset of the whole fenced block in `split.body`.
    pub src_start: u32,
    /// End UTF-8 byte offset of the whole fenced block in `split.body`.
    pub src_end: u32,
    /// Start UTF-8 byte offset of the first code content line in `split.body`.
    pub body_start: u32,
    /// End UTF-8 byte offset of the code content (before closing fence, or `src_end`).
    pub body_end: u32,
    /// Number of virtual band pieces (`>= 2`).
    pub band_count: u32,
    /// Fence language tag (first whitespace token after opening fence), empty when omitted.
    pub lang: Box<str>,
    /// Code vs diff fence rendering mode.
    pub kind: SplitFenceKind,
}

impl SplitFenceMeta {
    #[inline]
    pub(in crate::markdown) fn body_range(&self) -> Range<usize> {
        self.body_start as usize..self.body_end as usize
    }

    #[inline]
    pub(in crate::markdown) fn estimated_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.lang.len())
    }
}

/// Split plan returned by [`split_fence_band_ranges`].
pub(super) struct SplitFencePlan {
    pub body_start: usize,
    pub body_end: usize,
    pub lang: Box<str>,
    /// Monotonic `(row_src_range, line_count)` entries partitioning `fence_range`.
    pub bands: Vec<(Range<usize>, usize)>,
}

/// Whether `block` is a top-level code or diff block tall enough to split into virtual bands.
pub(super) fn is_splittable_fence_block(block: &Block) -> bool {
    match block {
        Block::Code(code) | Block::Diff(code) => {
            code.lines().take(MIN_SPLIT_FENCE_LINES).count() >= MIN_SPLIT_FENCE_LINES
        }
        _ => false,
    }
}

/// Emits `48`-line band [`RowEntry`] items for a tall top-level fenced `Block::Code` / `Block::Diff`.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_split_fence(
    src: &str,
    src_range: Range<usize>,
    kind: SplitFenceKind,
    top_margin: f32,
    flags: u8,
    fence_flag: u8,
    counters: (u32, u32, u32),
    split_fences: &mut Vec<SplitFenceMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    if split_fences.len() >= u16::MAX as usize {
        return false;
    }
    let Some(plan) = split_fence_band_ranges(src, src_range.clone()) else {
        return false;
    };
    let fence_idx = split_fences.len() as u16;
    let band_count = plan.bands.len() as u32;
    let fence_flags = flags | fence_flag;
    split_fences.push(SplitFenceMeta {
        src_start: src_range.start as u32,
        src_end: src_range.end as u32,
        body_start: plan.body_start as u32,
        body_end: plan.body_end as u32,
        band_count,
        lang: plan.lang,
        kind,
    });
    for (ordinal, (piece, line_count)) in plan.bands.into_iter().enumerate() {
        let is_top = ordinal == 0;
        let is_bottom = ordinal + 1 == band_count as usize;
        let piece_top = if is_top { top_margin } else { 0.0 };
        let pad = if is_top { FENCE_PAD_Y } else { 0.0 } + if is_bottom { FENCE_PAD_Y } else { 0.0 };
        let piece_min = (piece_top + pad + (line_count as f32) * FENCE_LINE_MIN_H).max(1.0);
        rows.push(RowEntry {
            src_start: piece.start as u32,
            src_end: piece.end as u32,
            top_margin: piece_top,
            min_height: piece_min,
            source_idx: counters.0,
            diff_idx: counters.1,
            task_idx: counters.2,
            heading_idx: u32::MAX,
            piece_ordinal: ordinal as u32,
            piece_idx: fence_idx,
            flags: fence_flags,
        });
    }
    true
}

/// Splits a top-level column-0 fenced `Block::Code` / `Block::Diff` span into monotonic `48`-line
/// virtual band ranges covering `fence_range.start..fence_range.end`. Returns `None` for indented
/// code blocks, fences with opening indent `> 0`, bare `\r` endings, or blocks below
/// [`MIN_SPLIT_FENCE_LINES`].
pub(super) fn split_fence_band_ranges(src: &str, fence_range: Range<usize>) -> Option<SplitFencePlan> {
    let slice = src.get(fence_range.clone())?;
    let mut raw_lines: Vec<Range<usize>> = Vec::new();
    let mut at = fence_range.start;
    for raw in slice.split_inclusive('\n') {
        let start = at;
        let end = at + raw.len();
        at = end;
        raw_lines.push(start..end);
    }
    if raw_lines.len() < MIN_SPLIT_FENCE_LINES + 1 {
        return None;
    }
    let open_range = raw_lines.first()?.clone();
    let open_line = src[open_range.clone()].trim_end_matches(['\n', '\r']);
    if open_line.starts_with([' ', '\t']) {
        return None;
    }
    let (ch, run) = fence_open(open_line)?;
    let lang = open_line[run..]
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_owned()
        .into_boxed_str();

    let body_start = open_range.end;
    let mut body_line_end_idx = raw_lines.len();
    for idx in (1..raw_lines.len()).rev() {
        let line_str = src[raw_lines[idx].clone()].trim_end_matches(['\n', '\r']);
        if line_str.trim().is_empty() {
            continue;
        }
        let indent = line_str.bytes().take_while(|&b| b == b' ').count();
        let rest = &line_str[indent..];
        if indent < 4 && is_fence_close(rest, ch, run) {
            body_line_end_idx = idx;
        }
        break;
    }
    let content_lines = &raw_lines[1..body_line_end_idx];
    if content_lines.len() < MIN_SPLIT_FENCE_LINES {
        return None;
    }
    let body_end = content_lines.last()?.end;
    let body_slice = src.get(body_start..body_end)?;
    if has_bare_cr(body_slice) {
        return None;
    }

    let chunks: Vec<&[Range<usize>]> = content_lines.chunks(FENCE_BAND_LINES).collect();
    if chunks.len() < 2 {
        return None;
    }
    let last_idx = chunks.len() - 1;
    let mut bands = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.into_iter().enumerate() {
        let start = if i == 0 { fence_range.start } else { chunk.first()?.start };
        let end = if i == last_idx { fence_range.end } else { chunk.last()?.end };
        bands.push((start..end, chunk.len()));
    }
    Some(SplitFencePlan { body_start, body_end, lang, bands })
}

fn has_bare_cr(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
}

struct FenceSessionEntry {
    session: SyntaxSession,
    target_end: usize,
    pending: bool,
    settled_gen: u64,
}

enum BandSpans {
    Empty,
    Color(Rc<[ColorSpan]>),
    Full(Vec<Span>),
}

/// Per-document incremental [`SyntaxSession`] cache for split fenced code blocks, stored on
/// [`super::super::cache::VirtualSlot`], cleared on `rest_trim_cache` / eviction, and accounted in
/// `tls_estimated_bytes()`.
#[derive(Default)]
pub(in crate::markdown) struct FenceSyntaxCache {
    entries: HashMap<u16, FenceSessionEntry>,
}

impl FenceSyntaxCache {
    #[inline]
    pub(in crate::markdown) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(in crate::markdown) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    pub(in crate::markdown) fn estimated_bytes(&self) -> usize {
        let map_b = self
            .entries
            .capacity()
            .saturating_mul(size_of::<(u16, FenceSessionEntry)>() + 1);
        let sess_b = self
            .entries
            .values()
            .fold(0usize, |acc, e| acc.saturating_add(e.session.memory_bytes()));
        size_of::<Self>().saturating_add(map_b).saturating_add(sess_b)
    }

    /// Memo key fingerprint `(phase, settled_gen)` for split-fence band `(fence_idx, ordinal)`:
    /// stays `(0, 0)` for bands that settle synchronously on Frame 1, flips to `(1, gen)` while a
    /// deep-jumped band is pending, and transitions to `(2, gen + 1)` once background stepping
    /// settles it so no unhighlighted band is ever memoized permanently.
    pub(in crate::markdown) fn band_state(&self, fence_idx: u16, ordinal: u32) -> (u8, u64) {
        let Some(entry) = self.entries.get(&fence_idx) else {
            return (0, 0);
        };
        let first = (ordinal as usize).saturating_mul(FENCE_BAND_LINES);
        let end = first.saturating_add(FENCE_BAND_LINES).min(entry.session.line_count());
        let ready = first >= end
            || entry.session.is_viewport_ready(first..end)
            || entry.session.is_faulted();
        if !ready {
            (1, entry.settled_gen)
        } else if entry.settled_gen > 0 {
            (2, entry.settled_gen)
        } else {
            (0, 0)
        }
    }

    pub(in crate::markdown) fn has_pending(&self) -> bool {
        self.entries.values().any(|e| e.pending)
    }

    /// Advances any deep-jumped pending split-fence `SyntaxSession` by one bounded slice.
    /// Returns `(settled_any, still_pending_any)`.
    pub(in crate::markdown) fn step_pending(&mut self) -> (bool, bool) {
        let mut settled_any = false;
        let mut still_pending_any = false;
        for entry in self.entries.values_mut() {
            if !entry.pending {
                continue;
            }
            let end = entry.target_end.min(entry.session.line_count());
            let res = entry.session.step(0..end, StepBudget::new(2_048, 512 * 1024));
            let made_progress = res.lines_processed > 0 || res.bytes_processed > 0;
            let done = end == 0
                || entry.session.is_viewport_ready(0..end)
                || entry.session.is_faulted()
                || !made_progress;
            if done {
                entry.pending = false;
                entry.settled_gen = entry.settled_gen.wrapping_add(1).max(1);
                settled_any = true;
            } else {
                still_pending_any = true;
            }
        }
        (settled_any, still_pending_any)
    }

    fn band_spans(
        &mut self,
        fence_idx: u16,
        lang: &str,
        full_code: &str,
        band_code: &str,
        first_line: usize,
        theme: &SyntaxTheme,
    ) -> (BandSpans, bool) {
        let entry = self.entries.entry(fence_idx).or_insert_with(|| FenceSessionEntry {
            session: SyntaxSession::new(Some(lang), full_code),
            target_end: 0,
            pending: false,
            settled_gen: 0,
        });
        let band_lines = band_code.split('\n').count();
        let end_line = (first_line + band_lines).min(entry.session.line_count());
        let mut is_pending = false;
        if first_line < end_line
            && !entry.session.is_viewport_ready(first_line..end_line)
            && !entry.session.is_faulted()
        {
            let _ = entry
                .session
                .step(first_line..end_line, StepBudget::new(2_048, 512 * 1024));
            if !entry.session.is_viewport_ready(first_line..end_line) && !entry.session.is_faulted() {
                entry.target_end = entry.target_end.max(end_line);
                entry.pending = true;
                is_pending = true;
            }
        }
        let mut color_out: Vec<ColorSpan> = Vec::new();
        let mut full_out: Option<Vec<Span>> = None;
        let mut hl_buf: Vec<Highlight> = Vec::new();
        let mut rel_off = 0usize;
        for (i, raw_line) in band_code.split('\n').enumerate() {
            let clean_len = raw_line.strip_suffix('\r').map_or(raw_line.len(), str::len);
            if clean_len > 0 && entry.session.line_highlights_into(first_line + i, &mut hl_buf).is_some() {
                for (r, paint) in &hl_buf {
                    let a = r.start.min(clean_len);
                    let b = r.end.min(clean_len);
                    if a < b
                        && let (Ok(s), Ok(e)) = (u32::try_from(rel_off + a), u32::try_from(rel_off + b))
                    {
                        let color = theme.paint(*paint);
                        let is_heading = *paint == Paint::Kind(Syntax::Heading);
                        if is_heading && full_out.is_none() {
                            let mut promoted: Vec<Span> = Vec::with_capacity(color_out.len() + 8);
                            promoted.extend(color_out.drain(..).map(ColorSpan::to_span));
                            full_out = Some(promoted);
                        }
                        if let Some(full) = full_out.as_mut() {
                            full.push(Span {
                                color: Some(color),
                                weight: is_heading.then_some(700.0),
                                ..Span::new(s as usize, e as usize)
                            });
                        } else {
                            color_out.push(ColorSpan::new(s, e, color));
                        }
                    }
                }
            }
            rel_off = rel_off.saturating_add(raw_line.len()).saturating_add(1);
        }
        let spans = if let Some(full) = full_out {
            BandSpans::Full(full)
        } else if color_out.is_empty() {
            BandSpans::Empty
        } else {
            BandSpans::Color(color_out.into())
        };
        (spans, is_pending)
    }
}

/// Renders one `48`-line virtual band piece of split fence `fence_idx`, preserving language tag,
/// whole-fence copy-code button on band `0`, and incremental multiline syntax highlighting.
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown) fn render_piece<H: FilesHost + 'static>(
    p: &Pal,
    sid: &str,
    path: &str,
    vdoc: &Rc<VirtualDoc>,
    body: &str,
    row_meta: RowEntry,
    find_view: Option<&super::super::MdView>,
    match_range: Range<usize>,
    active_in_row: Option<usize>,
    cache: &std::cell::RefCell<FenceSyntaxCache>,
    waker: Option<&rune::Waker>,
    fence_idx: u16,
    ordinal: u32,
) -> El {
    let Some(meta) = vdoc.split_fences.get(fence_idx as usize) else {
        return el();
    };
    let is_top = ordinal == 0;
    let is_bottom = ordinal.saturating_add(1) >= meta.band_count;
    let code_start = if is_top { meta.body_start as usize } else { row_meta.src_start as usize };
    let code_end = if is_bottom { meta.body_end as usize } else { row_meta.src_end as usize };
    let Some(raw_band) = body.get(code_start..code_end) else {
        return el();
    };
    let band_code = raw_band
        .strip_suffix('\n')
        .map_or(raw_band, |s| s.strip_suffix('\r').unwrap_or(s));

    let marks: Vec<TextHighlight> = match find_view {
        Some(v) if !match_range.is_empty() => (match_range.start..match_range.end)
            .flat_map(|mi| {
                let is_active = Some(mi) == active_in_row;
                v.matches
                    .get(mi)
                    .into_iter()
                    .flat_map(move |ranges| ranges.iter().filter_map(move |r| {
                        let a = r.start.saturating_sub(code_start);
                        let b = r.end.saturating_sub(code_start).min(band_code.len());
                        (a < b).then(|| text_mark(p, a..b, mi, is_active))
                    }))
            })
            .collect(),
        _ => Vec::new(),
    };

    let lang = meta.lang.as_ref();
    let is_shell = meta.kind == SplitFenceKind::Code && SHELLS.iter().any(|sh| lang.eq_ignore_ascii_case(sh));
    let is_plain = meta.kind == SplitFenceKind::Code
        && (lang.is_empty() || PLAIN_TEXT.iter().any(|pl| lang.eq_ignore_ascii_case(pl)) || !known(lang));
    let border = if is_shell { p.border_muted } else { p.border };
    let corners = [
        if is_top { 6.0 } else { 0.0 },
        if is_top { 6.0 } else { 0.0 },
        if is_bottom { 6.0 } else { 0.0 },
        if is_bottom { 6.0 } else { 0.0 },
    ];
    let sides = [if is_top { 0.5 } else { 0.0 }, 0.5, if is_bottom { 0.5 } else { 0.0 }, 0.5];

    let inner = match meta.kind {
        SplitFenceKind::Diff => render_diff_band(p, band_code, &marks, is_top, is_bottom),
        SplitFenceKind::Code => {
            let ink = if is_shell {
                p.text
            } else if is_plain {
                p.muted
            } else {
                p.syntax.parameter
            };
            let code_el = if !is_shell && !is_plain && let Some(full_code) = body.get(meta.body_range()) {
                let theme = p.syntax.syntax(SyntaxTheme::from_kit(&kit(p)), p.diff_add, p.diff_del);
                let first_line = (ordinal as usize).saturating_mul(FENCE_BAND_LINES);
                let (spans, pending) = cache.borrow_mut().band_spans(
                    fence_idx,
                    lang,
                    full_code,
                    band_code,
                    first_line,
                    &theme,
                );
                if pending && let Some(w) = waker {
                    w();
                }
                match spans {
                    BandSpans::Empty => text(band_code.to_owned()),
                    BandSpans::Color(cspans) => text(band_code.to_owned()).color_spans_shared(cspans),
                    BandSpans::Full(full) => rich(band_code.to_owned(), full),
                }
            } else {
                text(band_code.to_owned())
            };
            col().w_full().px(12.0).child(
                selectable_fence_text(code_el, p.selection)
                    .w_full()
                    .font(CODE)
                    .color(ink)
                    .by_line()
                    .wrap_anywhere()
                    .text_highlights(marks)
                    .copy_breaks(if is_top { 2 } else { 1 }, if is_bottom { 2 } else { 1 }),
            )
        }
    };

    let mut frame = col()
        .role("code")
        .dir(Direction::Ltr)
        .w_full()
        .corners(corners)
        .clip_corners(corners)
        .fill(p.code_bg)
        .border_sides(sides, border)
        .border_layout()
        .pt(if is_top { FENCE_PAD_Y } else { 0.0 })
        .pb(if is_bottom { FENCE_PAD_Y } else { 0.0 })
        .child(inner);

    if is_top {
        let (sid_c, path_c, vdoc_c, body_range) =
            (sid.to_owned(), path.to_owned(), Rc::clone(vdoc), meta.body_range());
        let copy_label = opencode_i18n::t!("ui.tool.execute.copyCode");
        let copy_btn = el()
            .key("fence-copy")
            .role("button")
            .label_static(copy_label)
            .help(copy_label)
            .size(24.0, 24.0)
            .radius(4.0)
            .center()
            .fill(p.code_bg)
            .hover(p.hover)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                let text = s
                    .files()
                    .sessions
                    .get(&sid_c)
                    .and_then(|ws| ws.docs.get(&path_c))
                    .and_then(|d| vdoc_c.body_str(d.text()))
                    .and_then(|b| b.get(body_range.clone()));
                if let Some(code) = text {
                    tx.copy(code.to_owned());
                }
            })
            .child(icon(&ic::OUTLINE_COPY, 14.0).color(p.icon_muted));
        let mut actions = row()
            .key("fence-actions")
            .gap(6.0)
            .center_y()
            .pin(None, Some(6.0), Some(8.0), None)
            .group_opacity(0.0, 1.0);
        if !lang.is_empty() {
            actions = actions.child(
                el().px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(p.code_bg)
                    .child(text(lang.to_owned()).font(UI_SMALL).color(p.muted)),
            );
        }
        frame = frame.hover_group().child(actions.child(copy_btn));
    }
    frame
}

fn selectable_fence_text(el: El, selection: Color) -> El {
    el.selectable(true).selection_color(selection)
}

fn render_diff_band(p: &Pal, band_code: &str, all_hl: &[TextHighlight], is_top: bool, is_bottom: bool) -> El {
    let mut c = col().w_full();
    let total = band_code.split('\n').count();
    let last = total.saturating_sub(1);
    let mut line_start = 0usize;
    for (n, raw) in band_code.split('\n').enumerate() {
        let line_end = line_start + raw.len();
        let line_hl: Vec<TextHighlight> = all_hl
            .iter()
            .filter_map(|h| {
                let r = h.range();
                let a = r.start.max(line_start);
                let b = r.end.min(line_end);
                (a < b).then(|| h.clone().with_range((a - line_start)..(b - line_start)))
            })
            .collect();
        line_start = line_end + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let header = ["@@", "diff ", "index ", "--- ", "+++ "].iter().any(|pre| line.starts_with(pre));
        let (row_fill, ink): (Option<Color>, Color) = match line.as_bytes().first() {
            _ if header => (None, p.muted),
            Some(b'+') => (Some(p.diff.add_row), p.text),
            Some(b'-') => (Some(p.diff.del_row), p.text),
            _ => (None, p.text),
        };
        let shown = if line.is_empty() { " " } else { line };
        let line_el = selectable_fence_text(text(shown.to_owned()), p.selection)
            .w_full()
            .font(CODE)
            .color(ink)
            .wrap_anywhere()
            .text_highlights(line_hl)
            .copy_breaks(if is_top && n == 0 { 2 } else { 1 }, if is_bottom && n == last { 2 } else { 1 });
        let mut r = row().w_full().px(12.0).child(line_el);
        if let Some(fill) = row_fill {
            r = r.fill(fill);
        }
        c = c.child(r);
    }
    c
}

/// GitHub-compatible heading slug disambiguator (`usage`, `usage-1`, `usage-2`, ...).
#[derive(Default)]
pub(super) struct Slugger {
    used: HashSet<String>,
    counts: HashMap<String, usize>,
}

impl Slugger {
    pub(super) fn next(&mut self, raw: &str) -> String {
        let base = slug(raw);
        let count = self.counts.entry(base.clone()).or_insert(0);
        let mut cand = if *count == 0 { base.clone() } else { format!("{base}-{count}") };
        *count += 1;
        while !self.used.insert(cand.clone()) {
            cand = format!("{base}-{}", *count);
            *count += 1;
        }
        cand
    }
}

/// Extracts verified 0-block CommonMark §4.7 link reference definitions from `src`.
pub(super) fn extract_ref_defs(src: &str, lines: &[LineMeta]) -> Box<str> {
    if !src.contains("]:") {
        return Box::from("");
    }
    let mut defs = String::new();
    let mut i = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    while i < lines.len() {
        let l = &lines[i];
        if l.is_blank() {
            i += 1;
            continue;
        }
        let r = &src[l.first_non_ws..l.trimmed_end];
        if let Some((ch, len)) = fence {
            if l.indent < 4 && is_fence_close(r, ch, len) {
                fence = None;
            }
            i += 1;
            continue;
        }
        if l.indent < 4 && let Some(spec) = fence_open(r) {
            fence = Some(spec);
            i += 1;
            continue;
        }
        let stripped = r.trim_start_matches(['>', ' ', '\t']);
        if stripped.starts_with('[') {
            let max_end = (i + 3).min(lines.len());
            let mut matched_span = None;
            for end_i in (i + 1..=max_end).rev() {
                if lines[i..end_i].iter().any(LineMeta::is_blank) {
                    continue;
                }
                let raw = &src[lines[i].first_non_ws..lines[end_i - 1].end];
                if !raw.contains("]:") {
                    continue;
                }
                let normalized: String = raw
                    .lines()
                    .map(|ln| ln.trim_start_matches(['>', ' ', '\t']))
                    .collect::<Vec<_>>()
                    .join("\n");
                if parse_with(&normalized, super::super::DIALECT).is_empty() {
                    matched_span = Some((end_i, normalized));
                    break;
                }
            }
            if let Some((next_i, def_text)) = matched_span {
                if !defs.is_empty() {
                    defs.push('\n');
                }
                defs.push_str(&def_text);
                i = next_i;
                continue;
            }
        }
        i += 1;
    }
    defs.into_boxed_str()
}

/// Resolves a GitHub-disambiguated heading slug directly against `raw_after_frontmatter`,
/// returning its byte offset so Source-mode jumps never shift on synthesized YAML fences.
pub(in crate::markdown) fn source_heading_offset(raw_after_frontmatter: &str, want: &str) -> Option<usize> {
    if raw_after_frontmatter.is_empty() {
        return None;
    }
    let blocks = parse_cached_with(raw_after_frontmatter, super::super::DIALECT);
    scan_eager_headings(raw_after_frontmatter, &blocks)
        .into_iter()
        .find(|h| h.slug.as_ref() == want)
        .map(|h| h.body_offset as usize)
}

pub(super) fn scan_eager_headings(src: &str, blocks: &[Block]) -> Vec<HeadingEntry> {
    let offsets = scan_atx_or_setext_offsets(src, 0);
    let ast_headings: Vec<&Inline> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::Heading(_, inl) => Some(inl),
            _ => None,
        })
        .collect();
    let mut slugger = Slugger::default();
    if offsets.len() == ast_headings.len() {
        return offsets
            .into_iter()
            .zip(ast_headings)
            .map(|(at, inl)| HeadingEntry {
                body_offset: at as u32,
                row_idx: 0,
                slug: slugger.next(&unpad_inline(&inl.text)).into_boxed_str(),
            })
            .collect();
    }
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut at = 0usize;
    for line in src.split_inclusive('\n') {
        let t = line.trim_end_matches(['\n', '\r']);
        let lead = t.trim_start();
        if fence.is_none() && let Some((ch, run)) = fence_open(lead) {
            fence = Some((ch, run));
            at += line.len();
            continue;
        }
        if let Some((open, len)) = fence {
            if is_fence_close(lead, open, len) {
                fence = None;
            }
        } else if is_atx_heading(lead) {
            let n = lead.bytes().take_while(|&b| b == b'#').count();
            let raw = lead[n..].trim().trim_end_matches('#').trim();
            out.push(HeadingEntry {
                body_offset: at as u32,
                row_idx: 0,
                slug: slugger.next(raw).into_boxed_str(),
            });
        }
        at += line.len();
    }
    out
}