//! Virtualized band splitting, incremental syntax highlighting, and fence-aware scanning for
//! tall fenced `Block::Code` / `Block::Diff` blocks inside Files Markdown (`#3653`).

mod cache;

use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{CODE, UI_SMALL, text_mark};
use rune::{Color, Direction, El, TextHighlight, Tx, col, el, icon, rich, row, text};
use rune_kit::markdown::Block;
use rune_kit::syntax::{SyntaxTheme, known};
use rune_theme_opencode::icons as ic;

use super::super::blocks::{fence_open, is_fence_close};
#[cfg(target_arch = "wasm32")]
use super::super::split_bridge::{self, FencePieceRenderCall, TrySplitFenceCall};
use super::{RowEntry, VirtualDoc};
use crate::FilesHost;
use cache::BandSpans;
pub(in crate::markdown) use cache::FenceSyntaxCache;
#[cfg(target_arch = "wasm32")]
pub(in crate::markdown) use cache::tall_store;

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
    /// Start UTF-8 byte offset of the first code content line in `split.body`.
    pub body_start: u32,
    /// End UTF-8 byte offset of the code content (before closing fence, or fence end).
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

/// Cheap pre-filter kept in `workspace_markdown` on `wasm32` so short fences, indented code blocks,
/// and math fences never trigger a `workspace_markdown_tall` chunk download.
#[cfg(target_arch = "wasm32")]
fn may_split_fence_slice(slice: &str) -> bool {
    let Some(open_end) = slice.find('\n') else { return false };
    let open = slice[..open_end].trim_end_matches('\r');
    if open.starts_with([' ', '\t']) { return false; }
    let Some((ch, run)) = fence_open(open) else { return false };
    let lang = open[run..].split_whitespace().next().unwrap_or("");
    if rune_kit::math::is_math_fence(Some(lang)) { return false; }
    let tail = &slice[open_end + 1..];
    let mut trailing = 0usize;
    let mut body_len = tail.len();
    for raw in tail.split_inclusive('\n').rev() {
        let line = raw.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            trailing += raw.len();
            continue;
        }
        let indent = line.bytes().take_while(|&b| b == b' ').count();
        if indent < 4 && is_fence_close(&line[indent..], ch, run) {
            body_len -= trailing + raw.len();
        }
        break;
    }
    tail[..body_len].split_inclusive('\n').take(MIN_SPLIT_FENCE_LINES).count()
        >= MIN_SPLIT_FENCE_LINES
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
    #[cfg(target_arch = "wasm32")]
    {
        if !src.get(src_range.clone()).is_some_and(may_split_fence_slice) {
            return false;
        }
        split_bridge::try_push_split_fence(
            TrySplitFenceCall { src, src_range, kind, top_margin, flags, fence_flag, counters },
            split_fences,
            rows,
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        try_push_split_fence_impl(
            src, src_range, kind, top_margin, flags, fence_flag, counters, split_fences, rows,
        )
    }
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub(in crate::markdown) fn try_push_split_fence_wasm(
    args: TrySplitFenceCall<'_>,
    split_fences: &mut Vec<SplitFenceMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    try_push_split_fence_impl(
        args.src, args.src_range, args.kind, args.top_margin,
        args.flags, args.fence_flag, args.counters, split_fences, rows,
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn try_push_split_fence_impl(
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
    let Some(plan) = split_fence_band_ranges(src, src_range.clone()) else {
        return false;
    };
    let fence_idx = split_fences.len() as u16;
    let band_count = plan.bands.len() as u32;
    let fence_flags = flags | fence_flag;
    split_fences.push(SplitFenceMeta {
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
        let pad =
            if is_top { FENCE_PAD_Y } else { 0.0 } + if is_bottom { FENCE_PAD_Y } else { 0.0 };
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
/// code blocks, fences with opening indent `> 0`, bare `\r` endings, math fences (`latex` / `math`),
/// or blocks below [`MIN_SPLIT_FENCE_LINES`].
pub(super) fn split_fence_band_ranges(
    src: &str,
    fence_range: Range<usize>,
) -> Option<SplitFencePlan> {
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
    #[cfg(target_arch = "wasm32")]
    let (ch, run) = split_bridge::tall_fence_open(open_line)?;
    #[cfg(not(target_arch = "wasm32"))]
    let (ch, run) = fence_open(open_line)?;
    let lang_token = open_line[run..]
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or("");
    if rune_kit::math::is_math_fence(Some(lang_token)) {
        return None;
    }
    let lang = lang_token.to_owned().into_boxed_str();

    let body_start = open_range.end;
    let mut body_line_end_idx = raw_lines.len();
    for idx in (1..raw_lines.len()).rev() {
        let line_str = src[raw_lines[idx].clone()].trim_end_matches(['\n', '\r']);
        if line_str.trim().is_empty() {
            continue;
        }
        let indent = line_str.bytes().take_while(|&b| b == b' ').count();
        let rest = &line_str[indent..];
        #[cfg(target_arch = "wasm32")]
        let closes = split_bridge::tall_is_fence_close(rest, ch, run);
        #[cfg(not(target_arch = "wasm32"))]
        let closes = is_fence_close(rest, ch, run);
        if indent < 4 && closes {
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
        let start = if i == 0 {
            fence_range.start
        } else {
            chunk.first()?.start
        };
        let end = if i == last_idx {
            fence_range.end
        } else {
            chunk.last()?.end
        };
        bands.push((start..end, chunk.len()));
    }
    Some(SplitFencePlan {
        body_start,
        body_end,
        lang,
        bands,
    })
}

fn has_bare_cr(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
}

pub(in crate::markdown) fn copy_fence_code(
    s: &mut dyn FilesHost,
    sid: &str,
    path: &str,
    vdoc: &VirtualDoc,
    body_range: Range<usize>,
    tx: &mut Tx,
) {
    let text = s
        .files()
        .sessions
        .get(sid)
        .and_then(|ws| ws.docs.get(path))
        .and_then(|d| vdoc.body_str(d.text()))
        .and_then(|b| b.get(body_range));
    if let Some(code) = text {
        tx.copy(code.to_owned());
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn render_piece_inner(
    p: &Pal,
    vdoc: &VirtualDoc,
    body: &str,
    row_meta: RowEntry,
    find_view: Option<&super::super::MdView>,
    match_range: Range<usize>,
    active_in_row: Option<usize>,
    cache: &std::cell::RefCell<FenceSyntaxCache>,
    waker: Option<&rune::Waker>,
    fence_idx: u16,
    ordinal: u32,
    wire_copy: &dyn Fn(El, Range<usize>) -> El,
) -> El {
    let Some(meta) = vdoc.split_fences.get(fence_idx as usize) else {
        return el();
    };
    let is_top = ordinal == 0;
    let is_bottom = ordinal.saturating_add(1) >= meta.band_count;
    let code_start = if is_top {
        meta.body_start as usize
    } else {
        row_meta.src_start as usize
    };
    let code_end = if is_bottom {
        meta.body_end as usize
    } else {
        row_meta.src_end as usize
    };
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
                v.matches.get(mi).into_iter().flat_map(move |ranges| {
                    ranges.iter().filter_map(move |r| {
                        let a = r.start.saturating_sub(code_start);
                        let b = r.end.saturating_sub(code_start).min(band_code.len());
                        (a < b).then(|| text_mark(p, a..b, mi, is_active))
                    })
                })
            })
            .collect(),
        _ => Vec::new(),
    };

    let lang = meta.lang.as_ref();
    let is_shell =
        meta.kind == SplitFenceKind::Code && SHELLS.iter().any(|sh| lang.eq_ignore_ascii_case(sh));
    let is_plain = meta.kind == SplitFenceKind::Code
        && (lang.is_empty()
            || PLAIN_TEXT.iter().any(|pl| lang.eq_ignore_ascii_case(pl))
            || !known(lang));
    let border = if is_shell { p.border_muted } else { p.border };
    let corners = [
        if is_top { 6.0 } else { 0.0 },
        if is_top { 6.0 } else { 0.0 },
        if is_bottom { 6.0 } else { 0.0 },
        if is_bottom { 6.0 } else { 0.0 },
    ];
    let sides = [
        if is_top { 0.5 } else { 0.0 },
        0.5,
        if is_bottom { 0.5 } else { 0.0 },
        0.5,
    ];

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
            let code_el = if !is_shell
                && !is_plain
                && let Some(full_code) = body.get(meta.body_range())
            {
                let theme = p
                    .syntax
                    .syntax(SyntaxTheme::from_kit(&kit(p)), p.diff_add, p.diff_del);
                let first_line = (ordinal as usize).saturating_mul(FENCE_BAND_LINES);
                let (spans, pending, grew) =
                    cache::band_spans_in(cache, fence_idx, lang, full_code, band_code, first_line, &theme);
                if grew {
                    #[cfg(target_arch = "wasm32")] split_bridge::tall_enforce_budget();
                    #[cfg(not(target_arch = "wasm32"))] super::super::cache::enforce_budget_after_growth();
                }
                if pending && let Some(w) = waker {
                    w();
                }
                match spans {
                    BandSpans::Empty => text(band_code.to_owned()),
                    BandSpans::Color(cspans) => {
                        text(band_code.to_owned()).color_spans_shared(cspans)
                    }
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
        let copy_label = opencode_i18n::t!("ui.tool.execute.copyCode");
        let copy_btn = wire_copy(
            el().key("fence-copy")
                .role("button")
                .label_static(copy_label)
                .help(copy_label)
                .size(24.0, 24.0)
                .radius(4.0)
                .center()
                .fill(p.code_bg)
                .hover(p.hover)
                .child(icon(&ic::OUTLINE_COPY, 14.0).color(p.icon_muted)),
            meta.body_range(),
        );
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

#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub(in crate::markdown) fn render_piece_wasm(
    cache: &std::cell::RefCell<FenceSyntaxCache>,
    a: FencePieceRenderCall<'_>,
) -> El {
    let wire_copy = |btn: El, body_range: Range<usize>| {
        split_bridge::tall_wire_fence_copy(btn, a.sid, a.path, a.vdoc, body_range)
    };
    render_piece_inner(
        a.p, a.vdoc, a.body, a.row_meta, a.find_view, a.match_range,
        a.active_in_row, cache, a.waker, a.fence_idx, a.ordinal, &wire_copy,
    )
}

/// Renders one `48`-line virtual band piece of split fence `fence_idx`, preserving language tag,
/// whole-fence copy-code button on band `0`, and incremental multiline syntax highlighting.
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown) fn render_piece<H: super::super::MarkdownHost>(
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
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::render_fence_piece(
            cache,
            FencePieceRenderCall {
                p, sid, path, vdoc, body, row_meta, find_view,
                match_range, active_in_row, waker, fence_idx, ordinal,
            },
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let wire_copy = |btn: El, body_range: Range<usize>| {
            let (sid_c, path_c, vdoc_c) = (sid.to_owned(), path.to_owned(), Rc::clone(vdoc));
            btn.on_press(move |s: &mut H, tx: &mut Tx| {
                if let Some(h) = super::super::as_host_mut(s) {
                    copy_fence_code(h, &sid_c, &path_c, &vdoc_c, body_range.clone(), tx);
                }
            })
        };
        render_piece_inner(
            p, vdoc, body, row_meta, find_view, match_range,
            active_in_row, cache, waker, fence_idx, ordinal, &wire_copy,
        )
    }
}

fn selectable_fence_text(el: El, selection: Color) -> El {
    el.selectable(true).selection_color(selection)
}

fn render_diff_band(
    p: &Pal,
    band_code: &str,
    all_hl: &[TextHighlight],
    is_top: bool,
    is_bottom: bool,
) -> El {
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
        let clean = rune_kit::diff::strip_ansi(line);
        let header = ["@@", "diff ", "index ", "--- ", "+++ "]
            .iter()
            .any(|pre| clean.starts_with(pre));
        let (row_fill, ink): (Option<Color>, Color) = match clean.as_bytes().first() {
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
            .copy_breaks(
                if is_top && n == 0 { 2 } else { 1 },
                if is_bottom && n == last { 2 } else { 1 },
            );
        let mut r = row().w_full().px(12.0).child(line_el);
        if let Some(fill) = row_fill {
            r = r.fill(fill);
        }
        c = c.child(r);
    }
    c
}
