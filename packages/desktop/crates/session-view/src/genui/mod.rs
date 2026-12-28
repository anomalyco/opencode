//! Generative UI in the timeline: a reply's ```` ```ui ```` outlines draw as parts
//! (`rune_parts`), and everything around them (prose, code, Mermaid) as the Markdown it was.
//!
//! A reply without an outline never comes here. One with an outline is cut into runs of
//! Markdown and outlines: the first run's Markdown is the root, so its blocks keep the paths
//! they had before the fence opened, and each outline and later run joins it as a block.
//!
//! While a reply streams, an outline grows by whole lines only (`rune_parts::parse_note`), and a
//! half-written fence line (```` ``` ````, ```` ```u ````) is held back, so the source never
//! flashes as a code block before the outline takes its place.
//!
//! Find (⌘F) matches what an outline shows in words (`inline::pieces`), and paints them in
//! place. A selection runs through an outline's words like the prose around it, and copying a
//! whole outline copies it as plain indented lines (`rune_parts::to_plain`).

pub mod inline;

use std::ops::Range;

use opencode_ui::virtual_key::{format_index_key, with_prefixed_key, with_u64_key};
use rune::{El, col};
use rune_kit::markdown::{self, Block, Case};
use rune_parts::Node;
use rune_parts::view::PartsTheme;

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::markdown_mark_in;

/// A slice of a reply: Markdown as written, or an outline.
#[derive(Debug, PartialEq)]
pub enum Seg {
    Md(Range<usize>),
    Ui {
        /// The fence lines and the outline between them.
        at: Range<usize>,
        /// Where the outline's first line starts.
        src_at: usize,
        /// The fence's line in the reply (1-based), its key.
        line: usize,
        nodes: Vec<Node>,
        /// The outline's source, between the fences.
        code: Range<usize>,
        /// Its closing fence hasn't come yet.
        open: bool,
    },
}

/// Space around an outline, as Markdown spaces a code block (rune-kit's `margins`).
const UI_EDGES: (f32, f32) = (12.0, 24.0);

/// Byte offsets where each line starts.
fn line_starts(s: &str) -> Vec<usize> {
    std::iter::once(0).chain(s.match_indices('\n').map(|(i, _)| i + 1)).collect()
}

/// Whether `line` opens a fence that may yet be a ```` ```ui ```` one.
fn may_open_ui(line: &str) -> bool {
    let t = line.trim_start_matches(' ');
    let Some(c) = t.chars().next().filter(|c| matches!(c, '`' | '~')) else { return false };
    let n = t.chars().take_while(|&x| x == c).count();
    n >= 3 && "ui".starts_with(t[n..].trim_end())
}

/// Whether `body` opens a top-level ```` ```ui ```` or `~~~ui` fence (matching `parse_note`:
/// `<= 3` leading spaces, `>= 3` fence bytes, first info-string token `"ui"`).
fn has_ui_fence(body: &str) -> bool {
    if !body.contains("ui") || (!body.contains("```") && !body.contains("~~~")) { return false; }
    let mut open: Option<(u8, usize)> = None;
    for raw in body.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let b = line.as_bytes();
        let indent = b.iter().take_while(|&&c| c == b' ').count();
        if indent > 3 { continue; }
        let rest = &b[indent..];
        let Some(&fc) = rest.first().filter(|&&c| c == b'`' || c == b'~') else { continue };
        let run = rest.iter().take_while(|&&c| c == fc).count();
        if run < 3 { continue; }
        let after = &line[indent + run..];
        if let Some((oc, on)) = open {
            if fc == oc && run >= on && after.bytes().all(|c| c == b' ' || c == b'\t') { open = None; }
            continue;
        }
        if fc == b'`' && after.as_bytes().contains(&b'`') { continue; }
        if after.split_whitespace().next() == Some("ui") { return true; }
        open = Some((fc, run));
    }
    false
}

/// Whether `body` contains a ```` ```ui ```` / `~~~ui` outline or (while `streaming`) ends on an
/// incomplete line that may yet open one.
pub fn may_have_ui(body: &str, streaming: bool) -> bool {
    if has_ui_fence(body) {
        return true;
    }
    if streaming && !body.ends_with('\n') {
        let tail_at = body.rfind('\n').map_or(0, |i| i + 1);
        return may_open_ui(&body[tail_at..]);
    }
    false
}

/// Cuts `body` into Markdown runs and outlines, or None when it has no outline (nor the start
/// of one held back while streaming), so it draws as it always has.
pub fn split(body: &str, streaming: bool) -> Option<Vec<Seg>> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { split_impl(body, streaming) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::split(body, streaming) }
}

fn split_impl(body: &str, streaming: bool) -> Option<Vec<Seg>> {
    let tail_at = if streaming && !body.ends_with('\n') { body.rfind('\n').map_or(0, |i| i + 1) } else { body.len() };
    let tail_opens = may_open_ui(&body[tail_at..]);
    if !tail_opens && !has_ui_fence(body) {
        return None;
    }
    let blocks = rune_parts::parse_note(body, streaming);
    let in_fence = matches!(blocks.last(), Some(rune_parts::Block::Ui { open: true, .. } | rune_parts::Block::Fence { open: true, .. }));
    let held = tail_opens && !in_fence;
    if !held && !blocks.iter().any(|b| matches!(b, rune_parts::Block::Ui { .. })) {
        return None;
    }
    let starts = line_starts(body);
    let start = |line: usize| starts.get(line).copied().unwrap_or(body.len());
    let end = if held { tail_at } else { body.len() };
    let mut out = Vec::new();
    let mut at = 0;
    for b in blocks {
        let rune_parts::Block::Ui { line, src, nodes, open } = b else { continue };
        let fence = start(line - 1);
        if !body[at..fence].trim().is_empty() {
            out.push(Seg::Md(at..fence));
        }
        let rows = src.split_inclusive('\n').count();
        let close = if open { body.len() } else { start(line + rows + 1) };
        let src_at = start(line);
        out.push(Seg::Ui { at: fence..close, src_at, line, nodes, code: src_at..(src_at + src.len()).min(body.len()), open });
        at = close;
    }
    if at < end && !body[at..end].trim().is_empty() {
        out.push(Seg::Md(at..end));
    }
    Some(out)
}

/// Case folding as the interface's language searches (Turkish dotless i).
fn folded() -> Case {
    Case::Folded(rune_kit::search::Fold::for_language(opencode_i18n::locale().tag()))
}

/// Function pointer matching `rune_kit::markdown::find_with`, supplied by `find` on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub type MarkdownFindFn = fn(&str, &str, Case, markdown::Dialect) -> Vec<Vec<Range<usize>>>;

/// Matches of `query` in a reply's text as drawn, folded as the interface's language searches:
/// source byte ranges per match, as `markdown::find` gives them, with an outline's matches in the
/// words it shows.
#[cfg(not(target_arch = "wasm32"))]
pub fn find(body: &str, query: &str) -> Vec<Vec<Range<usize>>> { find_impl(body, query) }

/// Matches of `query` in a reply's text as drawn, using caller-supplied `find_md` on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn find_with(body: &str, query: &str, find_md: MarkdownFindFn) -> Vec<Vec<Range<usize>>> {
    #[cfg(not(rune_wasm_split))] { find_impl(body, query, find_md) }
    #[cfg(rune_wasm_split)] { split_bridge::find(body, query, find_md) }
}

fn find_impl(body: &str, query: &str, #[cfg(target_arch = "wasm32")] find_md: MarkdownFindFn) -> Vec<Vec<Range<usize>>> {
    #[cfg(not(target_arch = "wasm32"))]
    let find_md = markdown::find_with;
    let case = folded();
    let Some(segs) = split_impl(body, false) else {
        return find_md(body, query, case, crate::style::REPLY_DIALECT);
    };
    let mut out = Vec::new();
    for seg in segs {
        match seg {
            Seg::Md(r) => out.extend(
                find_md(&body[r.clone()], query, case, crate::style::REPLY_DIALECT)
                    .into_iter()
                    .map(|m| shift(m, r.start)),
            ),
            Seg::Ui { src_at, nodes, .. } => {
                for (at, piece) in inline::pieces(body, src_at, &nodes) {
                    #[cfg(not(target_arch = "wasm32"))]
                    out.extend(inline::find(piece, query).into_iter().map(|m| shift(m, at)));
                    #[cfg(target_arch = "wasm32")]
                    out.extend(inline::find(piece, query, find_md).into_iter().map(|m| shift(m, at)));
                }
            }
        }
    }
    out
}

fn shift(m: Vec<Range<usize>>, by: usize) -> Vec<Range<usize>> {
    m.into_iter().map(|r| r.start + by..r.end + by).collect()
}

/// A row's Find matches: its source ranges, and the active one.
pub type Hits<'a> = Option<(&'a [Vec<Range<usize>>], Option<usize>)>;

/// Matches lying wholly in `r`, moved to start from it: `(index in the row, ranges, active)`.
pub(crate) fn hits_in(hits: Hits<'_>, r: &Range<usize>) -> Vec<(usize, Vec<Range<usize>>, bool)> {
    let Some((ranges, active)) = hits else { return Vec::new() };
    ranges
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.is_empty() && m.iter().all(|x| x.start >= r.start && x.end <= r.end))
        .map(|(i, m)| (i, m.iter().map(|x| x.start - r.start..x.end - r.start).collect(), active == Some(i)))
        .collect()
}

/// A reply with outlines in it, or None to draw it as plain Markdown.
/// `chips` are its session chips' tooltips (`session_chips::tips`); `links` its code naming
/// files (`TimelineHost::code_links`).
#[allow(clippy::too_many_arguments)]
pub fn reply<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, src: &str, fade: impl FnOnce() -> f32, streaming: bool, hits: Hits<'_>, chips: &[(String, String)], links: Option<std::rc::Rc<std::collections::HashMap<String, Option<String>>>>) -> Option<El> {
    reply_in(s, p, session, row_key, row_key, None, src, fade, streaming, hits, chips, links)
}

type CodeLinks = std::rc::Rc<std::collections::HashMap<String, Option<String>>>;
type MdHighlight<'a> = (&'a [Range<usize>], rune_kit::Highlight);

struct ReplyInArgs<'a> {
    session: &'a str,
    scope: &'a str,
    hit_row_key: &'a str,
    hit_ordinals: Option<&'a [usize]>,
    src: &'a str,
    fade: f32,
    streaming: bool,
    hits: Hits<'a>,
    chips: &'a [(String, String)],
    links: Option<CodeLinks>,
}

struct MdSegArgs<'a> {
    session: &'a str,
    seg_scope: &'a str,
    body: &'a str,
    fade: f32,
    live: bool,
    reply_streaming: bool,
    animate: bool,
    width: f32,
    marks: &'a [MdHighlight<'a>],
    chips: &'a [(String, String)],
    heading_offset: u8,
}

struct OutlineArgs<'a> {
    hit_row_key: &'a str,
    src: &'a str,
    src_at: usize,
    nodes: &'a [Node],
    width: f32,
    fade: f32,
}

struct CodeBlockArgs<'a> {
    key: &'a str,
    code: &'a str,
    streaming: bool,
    version: u64,
}

struct UiFallbackArgs<'a> {
    body: &'a str,
    fade: f32,
    width: f32,
    chips: &'a [(String, String)],
}

mod reply_ops {
    use rune::El;

    use super::{
        CodeBlockArgs, CodeLinks, MdSegArgs, OutlineArgs, UiFallbackArgs, inline, width_for,
    };
    use crate::TimelineHost;
    use crate::palette::Pal;
    use crate::style::{CodeWrap, SplitMarkdownOpts, markdown_style, markdown_styled, markdown_styled_wrap_split};

    pub(super) trait GenuiReplyOps: 'static {
        fn width_for(&self, session: &str) -> f32;
        fn streaming_motion(&self) -> bool;
        fn md_segment(&self, p: &Pal, a: &MdSegArgs<'_>, links: Option<CodeLinks>) -> El;
        fn outline(&self, p: &Pal, a: &OutlineArgs<'_>, marks: Vec<inline::Mark>) -> El;
        fn code_block(&self, p: &Pal, a: &CodeBlockArgs<'_>, native: El) -> Option<El>;
        fn ui_fallback(&self, p: &Pal, a: &UiFallbackArgs<'_>, links: Option<CodeLinks>) -> El;
    }

    const _: Option<&dyn GenuiReplyOps> = None;

    impl<S: TimelineHost> GenuiReplyOps for S {
        fn width_for(&self, session: &str) -> f32 { width_for(self, Some(session)) }
        fn streaming_motion(&self) -> bool { crate::style::streaming_motion(self) }
        fn md_segment(&self, p: &Pal, a: &MdSegArgs<'_>, links: Option<CodeLinks>) -> El {
            markdown_styled_wrap_split::<S>(
                p, a.body, a.fade, a.live, a.animate, markdown_style(p, p.text, a.width), a.marks,
                crate::copied::shared(self), || None, || Some(crate::images::md_media(self, a.session)),
                a.chips, None, links, CodeWrap::of(self, a.seg_scope), None, None,
                SplitMarkdownOpts {
                    table_key: None,
                    code_index_offset: 0, diff_index_offset: 0,
                    heading_level_offset: a.heading_offset,
                    windowed: false, reply_streaming: a.reply_streaming,
                },
            )
        }
        fn outline(&self, p: &Pal, a: &OutlineArgs<'_>, marks: Vec<inline::Mark>) -> El {
            inline::outline::<S>(p, a.hit_row_key, a.src, a.src_at, a.nodes, a.width, a.fade, marks)
        }
        fn code_block(&self, p: &Pal, a: &CodeBlockArgs<'_>, native: El) -> Option<El> {
            <S as TimelineHost>::code_block(self, p, "ui", a.key, a.code, a.streaming, a.version, native)
        }
        fn ui_fallback(&self, p: &Pal, a: &UiFallbackArgs<'_>, links: Option<CodeLinks>) -> El {
            markdown_styled::<S>(
                p, a.body, a.fade, false, markdown_style(p, p.text, a.width), &[],
                crate::copied::current(self), None, a.chips, None, links,
            )
        }
    }
}

#[inline(never)]
fn reply_in_inner(s: &dyn reply_ops::GenuiReplyOps, p: &Pal, a: ReplyInArgs<'_>, segs: Vec<Seg>) -> El {
    let ReplyInArgs { session, scope, hit_row_key, hit_ordinals, src, fade, streaming, hits, chips, links } = a;
    let width = s.width_for(session);
    let animate = s.streaming_motion();
    let heading_offset = crate::style::reply_heading_offset(src, streaming);
    let ordinal = |i: usize| hit_ordinals.and_then(|o| o.get(i).copied()).unwrap_or(i);
    let mut root: Option<El> = None;
    let mut below = 0.0f32;
    let count = segs.len();
    for (i, seg) in segs.into_iter().enumerate() {
        let (el, (top, bottom)) = match seg {
            Seg::Md(r) => {
                let raw_marks = hits_in(hits, &r);
                let marks: Vec<MdHighlight<'_>> = raw_marks
                    .iter()
                    .map(|(i, m, on)| (m.as_slice(), markdown_mark_in(p, hit_row_key, ordinal(*i), *on)))
                    .collect();
                let seg_scope = format!("{scope}-md-{}", r.start);
                let seg_live = streaming && i + 1 == count;
                let seg_fade = if animate && (!streaming || seg_live) { fade } else { 0.0 };
                let el = s.md_segment(
                    p,
                    &MdSegArgs {
                        session,
                        seg_scope: &seg_scope,
                        body: &src[r.clone()],
                        fade: seg_fade,
                        live: seg_live,
                        reply_streaming: streaming,
                        animate,
                        width,
                        marks: &marks,
                        chips,
                        heading_offset,
                    },
                    links.clone(),
                );
                // The first run is the root and keeps its blocks' keys from before any fence.
                let el = if i == 0 { el } else { with_u64_key("md-", r.start as u64, |k| el.key(k)) };
                (el, md_edges(&src[r]))
            }
            Seg::Ui { at, src_at, line, nodes, code, open } => {
                let marks: Vec<inline::Mark> = hits_in(hits, &at).into_iter().map(|(i, m, on)| (ordinal(i), shift(m, at.start), on)).collect();
                let lines: Vec<(usize, u64)> = nodes_lines(&nodes);
                let ui_fade = if animate && (!streaming || (open && i + 1 == count)) { fade } else { 0.0 };
                let ver = (lines, src_at, width.to_bits(), ui_fade.to_bits(), p.dark, (p.theme, p.generation, opencode_ui::readability::stamp()), &marks);
                let version = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::hash::DefaultHasher::new();
                    ver.hash(&mut h);
                    h.finish()
                };
                let mut outline_buf = [0u8; 32];
                let outline_key = format_index_key(b"outline-", line, &mut outline_buf);
                let outline_key: &str = &outline_key;
                let outline = rune::memo(outline_key, ver, || {
                    s.outline(p, &OutlineArgs { hit_row_key, src, src_at, nodes: &nodes, width, fade: ui_fade }, marks.clone())
                });
                // The plugin that renders `ui` blocks places the outline (`ui.genUi`), or keeps the code.
                let outline = s
                    .code_block(p, &CodeBlockArgs { key: outline_key, code: &src[code], streaming: streaming && open, version }, outline)
                    .unwrap_or_else(|| {
                        s.ui_fallback(p, &UiFallbackArgs { body: &src[at.clone()], fade: ui_fade, width, chips }, links.clone())
                    });
                // A pane that gains a sibling while it streams springs to its new width.
                let slot = with_u64_key("ui-", line as u64, |k| col().key(k)).w_full();
                let slot = if animate && streaming && open { slot.animate_layout() } else { slot };
                (slot.child(outline), UI_EDGES)
            }
        };
        root = Some(match root {
            None => el,
            Some(r) => r.child(el.mt(top.max(below))),
        });
        below = bottom;
    }
    root.unwrap_or_else(|| col().w_full())
}

/// Like [`reply`], separating `scope` (code-wrap scope) from `hit_row_key` and optional
/// `hit_ordinals` so media/video-split GenUI segments keep row-scoped Find highlight keys.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn reply_in<S: TimelineHost>(s: &S, p: &Pal, session: &str, scope: &str, hit_row_key: &str, hit_ordinals: Option<&[usize]>, src: &str, fade: impl FnOnce() -> f32, streaming: bool, hits: Hits<'_>, chips: &[(String, String)], links: Option<std::rc::Rc<std::collections::HashMap<String, Option<String>>>>) -> Option<El> {
    // Reject replies without a real `ui` outline before querying `code_block_lang("ui")`, which
    // wakes dormant `rune-ui` via `want_now` on the host (matches `timeline/row_build.rs:107`).
    if !may_have_ui(src, streaming) {
        return None;
    }
    let a = ReplyInArgs { session, scope, hit_row_key, hit_ordinals, src, fade: 0.0, streaming, hits, chips, links };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { reply_in_impl(s, p, a, fade) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::reply_in(s, p, a, fade) }
}

fn reply_in_impl<S: TimelineHost>(s: &S, p: &Pal, mut a: ReplyInArgs<'_>, fade: impl FnOnce() -> f32) -> Option<El> {
    let segs = split_impl(a.src, a.streaming)?;
    // Outlines draw as parts only while a plugin renders `ui` blocks (Rune UI); else as code.
    if !s.code_block_lang("ui") {
        return None;
    }
    a.fade = fade();
    Some(reply_in_inner(s, p, a, segs))
}

/// One outline on its own, outside a reply (a plugin's `ui.genUi`): `source` is the outline,
/// without its fences.
pub fn standalone<S: TimelineHost>(p: &Pal, source: &str, width: f32, streaming: bool) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { standalone_impl::<S>(p, source, width, streaming) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::standalone::<S>(p, source, width, streaming) }
}

fn standalone_impl<S: TimelineHost>(p: &Pal, source: &str, width: f32, streaming: bool) -> Option<El> {
    let body = format!("```ui\n{source}\n```\n");
    split_impl(&body, streaming)?.into_iter().find_map(|s| match s {
        Seg::Ui { src_at, nodes, .. } => Some(inline::outline::<S>(p, "", &body, src_at, &nodes, width, 0.0, Vec::new())),
        Seg::Md(_) => None,
    })
}

/// Every line of an outline and its hash, what it draws from.
pub fn nodes_lines(nodes: &[Node]) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    let mut stack: Vec<&Node> = nodes.iter().rev().collect();
    while let Some(n) = stack.pop() {
        out.push((n.line, n.hash));
        stack.extend(n.kids.iter().rev());
    }
    out
}

/// The space Markdown keeps above a run's first block and below its last (rune-kit's `margins`).
fn md_edges(src: &str) -> (f32, f32) {
    let edge = |b: Option<&Block>| match b {
        Some(Block::Heading(1, _)) => (28.0, 12.0),
        Some(Block::Heading(2, _)) => (24.0, 10.0),
        Some(Block::Heading(..)) => (20.0, 8.0),
        Some(Block::Code(_) | Block::Diff(_) | Block::Mermaid(_)) => (12.0, 24.0),
        Some(Block::List { .. }) => (8.0, 12.0),
        Some(Block::Quote(_)) => (16.0, 16.0),
        Some(Block::Rule) => (20.0, 20.0),
        Some(Block::Table(_)) => (12.0, 16.0),
        Some(Block::Image { .. }) => (24.0, 24.0),
        Some(Block::Para(_)) | None => (0.0, 12.0),
    };
    let blocks = markdown::parse_cached_with(src, crate::style::REPLY_DIALECT);
    (edge(blocks.first()).0, edge(blocks.last()).1)
}

/// Floor-bucket step for Mermaid diagram `max_width` when the chat column narrows below
/// `content_w`. Diagrams sit inside a horizontal scroll box and scale to fit `<= max_width`,
/// so flooring prevents spurious horizontal scrollbars while cutting full SVG re-layouts 16x.
const DIAGRAM_STEP: f32 = 16.0;
/// Floor-bucket step for table and wide-table bleed widths (matches `row_height::col_bucket`).
const TABLE_STEP: f32 = 4.0;

fn clamped_column_bits(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    (r[2] - crate::style::sides()).clamp(0.0, max_w).to_bits()
}

fn bucketed_diagram_bits(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    let w = (r[2] - crate::style::sides()).clamp(0.0, max_w);
    let snapped = if w >= max_w { max_w } else { (w / DIAGRAM_STEP).floor() * DIAGRAM_STEP };
    snapped.to_bits()
}

fn bucketed_block_bits(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    let w = (r[2] - crate::style::sides()).clamp(0.0, max_w);
    (if w >= max_w { max_w } else { (w / TABLE_STEP).floor() * TABLE_STEP }).to_bits()
}

fn pane_inner_bits(r: [f32; 4]) -> u32 {
    let w = (r[2] - crate::style::sides()).max(0.0);
    ((w / TABLE_STEP).floor() * TABLE_STEP).to_bits()
}

fn timeline_layout_bits<S: TimelineHost, F: Fn([f32; 4]) -> u32 + Copy + 'static>(
    s: &S,
    session: Option<&str>,
    hold: bool,
    f: F,
) -> Option<u32> {
    if hold && let Some(held_w) = crate::timeline::held_width() {
        if !crate::timeline::keep_layout_rect("timeline-area") {
            if let Some(frame) = s.timeline_frame() {
                let _ = crate::timeline::keep_layout_rect(frame);
            } else if let Some(id) = session.or_else(|| s.active_session_id()) {
                let _ = with_prefixed_key("scroll-", id, crate::timeline::keep_layout_rect);
            }
        }
        return Some(f([0.0, 0.0, held_w, 0.0]));
    }
    rune::memo::layout_with("timeline-area", f).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, f),
        None => session
            .or_else(|| s.active_session_id())
            .and_then(|id| with_prefixed_key("scroll-", id, |key| rune::memo::layout_with(key, f))),
    })
}

/// Live inner width of the timeline pane (`pane_w - sides`), floor-bucketed to [`TABLE_STEP`] for
/// wide-table bleed modes (`Auto`, `BleedRight`, `BleedSymmetric`). Bypasses `held_width` so tables
/// reflow during divider drags instead of snapping on release; `TABLE_STEP` skips subpixel ticks.
pub(crate) fn pane_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    let col_w = crate::style::content_w().max(0.0);
    timeline_layout_bits(s, session, false, pane_inner_bits).map_or(col_w, f32::from_bits)
}

/// Layout key of the timeline column container (`timeline_frame` when exposed, else `scroll-{id}`).
pub(crate) fn column_frame_key_for<S: TimelineHost>(
    s: &S,
    session: Option<&str>,
) -> Option<std::rc::Rc<str>> {
    match s.timeline_frame() {
        Some(frame) => Some(std::rc::Rc::from(frame)),
        None => session
            .or_else(|| s.active_session_id())
            .map(|id| std::rc::Rc::from(format!("scroll-{id}"))),
    }
}

pub(crate) fn column_frame_key<S: TimelineHost>(s: &S) -> Option<std::rc::Rc<str>> { column_frame_key_for(s, None) }

/// Like [`width`], preferring `session` over `active_session_id` when `timeline_frame` is absent.
pub(crate) fn width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, true, clamped_column_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// The width an outline lays out in: the timeline's content column, narrower in a narrow window.
/// Prefers the persistent host frame (`timeline_frame`, e.g. `"session"`) and clamps inside
/// `layout_with` so switching tabs never registers an uncached per-session `scroll-{id}` key
/// (which forces `settle_layout_reads` to discard Pass 1 and run a second full view pass) and
/// side-pane resizes while the chat pane stays wider than `content_w + sides` invalidate zero
/// row memos. Layout rects are in the zoomed shell's points already.
pub fn width<S: TimelineHost>(s: &S) -> f32 { width_for(s, None) }

/// Like [`width_for`], floor-bucketed to [`DIAGRAM_STEP`] below `content_w` for Mermaid sizing.
pub(crate) fn diagram_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, true, bucketed_diagram_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// Like [`width`], floor-bucketed to [`DIAGRAM_STEP`] below `content_w` for Mermaid diagram sizing.
pub fn diagram_width<S: TimelineHost>(s: &S) -> f32 { diagram_width_for(s, None) }

/// Like [`width_for`], floor-bucketed to [`TABLE_STEP`] below `content_w` and held during drags.
pub(crate) fn block_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, true, bucketed_block_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// Live [`block_width_for`] for tables, whose solved column widths come from `text_width`.
pub(crate) fn table_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, false, bucketed_block_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// Parts in the timeline's colours: status tones from the theme's diff and state colours, frames
/// with the plain ring panels use, and your bubble as the prompt's.
pub fn theme(p: &Pal) -> PartsTheme {
    PartsTheme {
        text: p.text,
        muted: p.muted,
        faint: p.faint,
        ring: p.ring,
        bg: p.bg_base,
        bubble: p.layer2,
        done: p.diff_add,
        risk: p.diff_del,
        proposal: p.warning,
        working: p.info,
        accent: p.accent,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{
    GenuiLoadState, has_deferred, has_request, install_split_hooks, register_host, set_load_state,
    take_deferred, take_deferred_find, take_requests,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;
    use std::hash::{Hash, Hasher};
    use std::ops::Range;
    use std::rc::Rc;
    use opencode_ui::virtual_key::with_u64_key;
    use rune::{El, Tracked, Tx, col, row, text};
    use super::{MarkdownFindFn, ReplyInArgs, Seg, find_impl, folded, has_ui_fence, reply_in_impl, split_impl, standalone_impl};
    use crate::focus::FocusExt;
    use crate::palette::Pal;
    use crate::style::{UI, markdown_style, markdown_styled};
    use crate::TimelineHost;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum GenuiLoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

    type ReplyInFn = fn(&dyn Any, &Pal, ReplyInArgs<'_>, &mut dyn FnMut() -> f32) -> Option<El>;
    type FindFn = fn(&str, &str, MarkdownFindFn) -> Vec<Vec<Range<usize>>>;

    #[derive(Clone, Copy)]
    struct GenuiHooks {
        split: fn(&str, bool) -> Option<Vec<Seg>>,
        find: FindFn,
        reply_in: ReplyInFn,
        standalone: fn(&Pal, &str, f32, bool) -> Option<El>,
    }

    thread_local! {
        static HOOKS: Cell<Option<GenuiHooks>> = const { Cell::new(None) };
        static READY_GEN: Tracked<()> = Tracked::new(());
        static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        static LOAD_STATE: Cell<GenuiLoadState> = const { Cell::new(GenuiLoadState::Idle) };
        static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
        static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_FIND: Cell<bool> = const { Cell::new(false) };
        static STANDALONE_SEQ: Cell<(u64, u64)> = const { Cell::new((u64::MAX, 0)) };
    }

    pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) { HOST_WAKE.set(Some(wake)); HOST_RELOAD.set(Some(reload)); }

    pub fn set_load_state(next: GenuiLoadState) {
        if LOAD_STATE.replace(next) != next {
            MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
            READY_GEN.with(Tracked::touch);
        }
    }

    #[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
    pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
    #[inline] pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
    #[inline] pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }
    #[inline] pub fn take_deferred_find() -> bool { DEFERRED_FIND.replace(false) }

    #[inline]
    fn subscribe_ready() {
        READY_GEN.with(|cell| Tracked::token(cell).record());
        MEMO_GEN.with(rune::memo::track_generation);
    }

    fn request_load() {
        if LOAD_STATE.get() == GenuiLoadState::Idle && !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() { wake(); }
    }

    fn defer_load() { DEFERRED_RENDERED.set(true); subscribe_ready(); request_load(); }

    fn request_retry() {
        if !matches!(LOAD_STATE.get(), GenuiLoadState::Failed { stale: false }) { return; }
        RETRY_REQ.set(true);
        LOAD_REQ.set(true);
        set_load_state(GenuiLoadState::Loading);
        if let Some(wake) = HOST_WAKE.get() { wake(); }
    }

    fn completed_lines(body: &str, streaming: bool) -> &str {
        if streaming && !body.ends_with('\n') { &body[..body.rfind('\n').map_or(0, |i| i + 1)] } else { body }
    }

    fn standalone_slot() -> u64 {
        // Disambiguate identical standalone nodes within one build pass; outside a memo pass
        // (or during debug verify probes), fall back to 0 so single-node keys stay stable.
        match rune::memo::build_scope_pass() {
            Some((pass, _, _)) => {
                let (prev, seq) = STANDALONE_SEQ.get();
                let next = if prev == pass { seq.wrapping_add(1) } else { 0 };
                STANDALONE_SEQ.set((pass, next));
                next
            }
            None => 0,
        }
    }

    fn reply_in_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, a: ReplyInArgs<'_>, fade: &mut dyn FnMut() -> f32) -> Option<El> {
        h.downcast_ref::<S>().and_then(|s| reply_in_impl(s, p, a, fade))
    }

    pub fn install_split_hooks<S: TimelineHost>() {
        HOOKS.set(Some(GenuiHooks { split: split_impl, find: find_impl, reply_in: reply_in_hook::<S>, standalone: standalone_impl::<S> }));
    }

    pub(super) fn split(body: &str, streaming: bool) -> Option<Vec<Seg>> {
        if let Some(h) = HOOKS.get() { return (h.split)(body, streaming); }
        // Wait for a completed top-level ```` ```ui ```` / `~~~ui` fence line so streaming
        // unrelated fences (e.g. ```` ```rust ```` or ```` ```uikit ````) never downloads `rune-parts`.
        if has_ui_fence(completed_lines(body, streaming)) { defer_load(); }
        None
    }

    pub(super) fn find(body: &str, query: &str, find_md: MarkdownFindFn) -> Vec<Vec<Range<usize>>> {
        if let Some(h) = HOOKS.get() { return (h.find)(body, query, find_md); }
        if has_ui_fence(body) { DEFERRED_FIND.set(true); defer_load(); }
        find_md(body, query, folded(), crate::style::REPLY_DIALECT)
    }

    pub(super) fn reply_in<S: TimelineHost>(s: &S, p: &Pal, a: ReplyInArgs<'_>, fade: impl FnOnce() -> f32) -> Option<El> {
        if let Some(h) = HOOKS.get() {
            let mut fade = Some(fade);
            let mut call_fade = || fade.take().map_or(0.0, |f| f());
            return (h.reply_in)(s, p, a, &mut call_fade);
        }
        // Return `None` so `timeline/markdown.rs` keeps its full Markdown fallback path;
        // `genui::split::poll` invalidates memos on ready and toasts failures via `toast_load_failure`.
        if has_ui_fence(completed_lines(a.src, a.streaming)) && s.code_block_lang("ui") { defer_load(); }
        None
    }

    pub(super) fn standalone<S: TimelineHost>(p: &Pal, source: &str, width: f32, streaming: bool) -> Option<El> {
        if let Some(h) = HOOKS.get() { return (h.standalone)(p, source, width, streaming); }
        defer_load();
        let state = LOAD_STATE.get();
        let mut hasher = std::hash::DefaultHasher::new();
        (source, width.to_bits(), streaming, standalone_slot()).hash(&mut hasher);
        let show_loading = source.trim().is_empty();
        let status = with_u64_key("genui-st-", hasher.finish(), |key| status_region::<S>(p, key, state, show_loading));
        if show_loading { return Some(col().w_full().child(status)); }
        let fenced = format!("```ui\n{source}\n```\n");
        let md = markdown_styled::<S>(p, &fenced, 0.0, false, markdown_style(p, p.text, width), &[], Vec::new(), None, &[], None, None);
        Some(col().w_full().child(md).child(status))
    }

    /// Subscribes inside `rune::region_with` because enclosing row `rune::memo` scopes pause
    /// `Tracked` recording; the nested region propagates readiness outward so rows repaint on load.
    fn status_region<S: TimelineHost>(p: &Pal, key: &str, state: GenuiLoadState, show_loading: bool) -> El {
        let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, state, show_loading);
        rune::region_with(key, inputs, || {
            subscribe_ready();
            status_bar::<S>(p, state, show_loading)
        })
    }

    fn status_bar<S: TimelineHost>(p: &Pal, state: GenuiLoadState, show_loading: bool) -> El {
        match state {
            GenuiLoadState::Failed { stale } => row().w_full().h(24.0).mt(4.0).gap(6.0).center_y()
                .child(recovery_button::<S>(p, stale).key("action")),
            GenuiLoadState::Idle | GenuiLoadState::Loading | GenuiLoadState::Ready if show_loading => row()
                .w_full().h(20.0).center_y()
                .child(text(opencode_i18n::t!("common.loading")).key("status").font(UI).color(p.faint)),
            GenuiLoadState::Idle | GenuiLoadState::Loading | GenuiLoadState::Ready => rune::el(),
        }
    }

    fn recovery_button<S: TimelineHost>(p: &Pal, stale: bool) -> El {
        let action_label = if stale { opencode_i18n::t!("rune.plugins.reload") } else { opencode_i18n::t!("common.retry") };
        row().role("button").label_static(action_label).h(20.0).px(6.0).center().radius(4.0)
            .hover(p.hover).press(p.pressed).focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                if stale {
                    if let Some(reload) = HOST_RELOAD.get() { reload(s); }
                } else {
                    request_retry();
                }
            })
            .child(text(action_label).font(UI).color(p.text))
    }
}
