//! Reply Markdown rendering and table-bleed layout helpers for [`super`].

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use rune::El;

use super::super::{group_hash, row_build, row_height};
use super::{markdown_style, markdown_tinted, ui};
use crate::TimelineHost;
use crate::palette::Pal;

type CodeLinks = Rc<HashMap<String, Option<String>>>;
type MdHighlight<'a> = (&'a [Range<usize>], rune_kit::Highlight);
type ChipTracked = (crate::session_chips::ChipRewrite, Vec<crate::session_chips::RewriteEdit>);
type MsgRcFn<'a> = dyn Fn() -> Option<Rc<str>> + 'a;
type MediaFn<'a> = dyn Fn() -> Option<crate::images::markdown::MdMedia> + 'a;
type SegRenderFn<'a> = dyn Fn(Range<usize>, &str) -> El + 'a;

struct MarkdownViewArgs<'a> {
    session: &'a str,
    row_key: &'a str,
    src: &'a str,
    fade: f32,
    streaming: bool,
    message: Option<&'a str>,
    prompt: Option<rune::Direction>,
    text_part: Option<usize>,
    scan: Option<row_height::TextScan>,
    media_skip: &'a [String],
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    resolved_chips: Option<Vec<crate::session_chips::ResolvedChip>>,
}

struct CodeSourceReq<'a> {
    session: &'a str,
    message: &'a str,
    part: usize,
    len: usize,
    epoch: u64,
}

struct GenuiCallArgs<'a> {
    session: &'a str,
    scope: &'a str,
    row_key: &'a str,
    ordinals: Option<&'a [usize]>,
    body: &'a str,
    streaming: bool,
    hits: crate::genui::Hits<'a>,
    tips: &'a [(String, String)],
}

struct SplitCallArgs<'a> {
    session: &'a str,
    row_key: &'a str,
    body: &'a str,
    fade: f32,
    animate: bool,
    windowed: bool,
    message: Option<&'a str>,
    prompt: Option<rune::Direction>,
    scan: Option<row_height::TextScan>,
    tips: &'a [(String, String)],
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    style: &'a rune_kit::MarkdownStyle,
    bool_code_ov: bool,
    max_w: f32,
    pl: f32,
}

struct StyledWrapArgs<'a> {
    body: &'a str,
    fade: f32,
    streaming: bool,
    animate: bool,
    style: rune_kit::MarkdownStyle,
    highlights: &'a [MdHighlight<'a>],
    tips: &'a [(String, String)],
    prompt: Option<rune::Direction>,
    links: Option<CodeLinks>,
    wrap: crate::style::CodeWrap,
    hints: Option<crate::style::MarkdownHints>,
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    opts: crate::style::SplitMarkdownOpts,
}

struct SegReplyArgs<'a> {
    session: &'a str,
    row_key: &'a str,
    src: &'a str,
    streaming: bool,
    media_skip: &'a [String],
    message: Option<&'a str>,
    col_w: f32,
}

mod ops {
    use std::rc::Rc;

    use rune::El;

    use super::super::super::{group_hash, stream_prefix};
    use super::{
        ChipTracked, CodeLinks, CodeSourceReq, GenuiCallArgs, MdHighlight, MediaFn, MsgRcFn,
        SegRenderFn, SegReplyArgs, SplitCallArgs, StyledWrapArgs,
    };
    use crate::TimelineHost;
    use crate::genui::Hits;
    use crate::images::markdown::MdMedia;
    use crate::line_reveal::Hold;
    use crate::palette::Pal;
    use crate::session_chips::{self, ChipRewrite, ResolvedChip};
    use crate::style::{CodeSourceRef, CodeWrap};

    pub(super) trait MarkdownOps: 'static {
        fn find_row_hits(&self, row_key: &str) -> Hits<'_>;
        fn rewrite_tracked_with_tips(&self, src: &str) -> Option<ChipTracked>;
        fn rewrite_from_resolved(&self, src: &str, resolved: Vec<ResolvedChip>) -> Option<ChipRewrite>;
        fn rewrite_with_tips(&self, src: &str) -> Option<ChipRewrite>;
        fn code_source_for_part(&self, r: CodeSourceReq<'_>) -> Option<CodeSourceRef>;
        fn code_links(&self, session: &str, body: &str) -> Option<CodeLinks>;
        fn md_media(&self, session: &str) -> MdMedia;
        fn streaming_motion(&self) -> bool;
        fn screen_reader(&self) -> bool;
        fn has_matching_code_block(&self, src: &str) -> bool;
        fn line_hold(&self) -> &Hold;
        fn pane_width(&self, session: &str) -> f32;
        fn genui_width(&self, session: &str) -> f32;
        fn table_width(&self, session: &str) -> f32;
        fn diagram_width(&self, session: &str) -> f32;
        fn md_width(&self, session: &str, body: &str) -> (f32, bool);
        fn code_wrap_of(&self, scope: &str) -> CodeWrap;
        fn column_frame_key(&self, session: &str) -> Option<Rc<str>>;
        fn genui_reply(&self, p: &Pal, a: &GenuiCallArgs<'_>, fade: &dyn Fn() -> f32, links: Option<CodeLinks>) -> Option<El>;
        fn try_split(&self, p: &Pal, a: &SplitCallArgs<'_>, get_msg: &MsgRcFn<'_>, make_media: &MediaFn<'_>) -> Option<El>;
        fn styled_wrap(&self, p: &Pal, a: StyledWrapArgs<'_>, get_msg: &MsgRcFn<'_>, make_media: &MediaFn<'_>) -> El;
        fn video_reply(&self, p: &Pal, a: &SegReplyArgs<'_>, render: &SegRenderFn<'_>) -> Option<El>;
        fn transcript_media(&self) -> bool;
        fn reply_index_contains(&self, session: &str, id: &str) -> bool;
        fn media_reply(&self, p: &Pal, a: &SegReplyArgs<'_>, render: &SegRenderFn<'_>) -> Option<El>;
        fn find_markdown_highlights(&self, p: &Pal, row_key: &str) -> Vec<MdHighlight<'_>>;
        fn wrap_message(&self, el: El, id: &str) -> El;
    }

    const _: Option<&dyn MarkdownOps> = None;

    impl<S: TimelineHost> MarkdownOps for S {
        fn find_row_hits(&self, row_key: &str) -> Hits<'_> { <S as TimelineHost>::find_row_hits(self, row_key) }
        fn rewrite_tracked_with_tips(&self, src: &str) -> Option<ChipTracked> { session_chips::rewrite_tracked_with_tips(self, src) }
        fn rewrite_from_resolved(&self, src: &str, resolved: Vec<ResolvedChip>) -> Option<ChipRewrite> { session_chips::rewrite_from_resolved(self, src, resolved) }
        fn rewrite_with_tips(&self, src: &str) -> Option<ChipRewrite> { session_chips::rewrite_with_tips(self, src) }
        fn code_source_for_part(&self, r: CodeSourceReq<'_>) -> Option<CodeSourceRef> {
            CodeSourceRef::for_part(self, r.session, r.message, r.part, r.len, r.epoch)
        }
        fn code_links(&self, session: &str, body: &str) -> Option<CodeLinks> { <S as TimelineHost>::code_links(self, session, body, false) }
        fn md_media(&self, session: &str) -> MdMedia { crate::images::md_media(self, session) }
        fn streaming_motion(&self) -> bool { crate::style::streaming_motion(self) }
        fn screen_reader(&self) -> bool { <S as TimelineHost>::screen_reader(self) }
        fn has_matching_code_block(&self, src: &str) -> bool { S::has_markdown_code_blocks() && crate::style::diff::may_have_matching_code_block::<S>(src) }
        fn line_hold(&self) -> &Hold { <S as TimelineHost>::line_hold(self) }
        fn pane_width(&self, session: &str) -> f32 { crate::genui::pane_width_for(self, Some(session)) }
        fn genui_width(&self, session: &str) -> f32 { crate::genui::width_for(self, Some(session)) }
        fn table_width(&self, session: &str) -> f32 { crate::genui::table_width_for(self, Some(session)) }
        fn diagram_width(&self, session: &str) -> f32 { crate::genui::diagram_width_for(self, Some(session)) }
        fn md_width(&self, session: &str, body: &str) -> (f32, bool) { group_hash::markdown_width_for(self, Some(session), body) }
        fn code_wrap_of(&self, scope: &str) -> CodeWrap { CodeWrap::of(self, scope) }
        fn column_frame_key(&self, session: &str) -> Option<Rc<str>> { crate::genui::column_frame_key_for(self, Some(session)) }
        fn genui_reply(&self, p: &Pal, a: &GenuiCallArgs<'_>, fade: &dyn Fn() -> f32, links: Option<CodeLinks>) -> Option<El> {
            crate::genui::reply_in(self, p, a.session, a.scope, a.row_key, a.ordinals, a.body, fade, a.streaming, a.hits, a.tips, links)
        }
        fn try_split(&self, p: &Pal, a: &SplitCallArgs<'_>, get_msg: &MsgRcFn<'_>, make_media: &MediaFn<'_>) -> Option<El> {
            stream_prefix::try_render_split(
                self, p, a.session, a.row_key, a.body, a.fade, a.animate, a.windowed, a.message,
                a.prompt, a.scan, a.tips, a.stream_key, a.style, a.bool_code_ov, a.max_w, a.pl,
                &get_msg, &make_media,
            )
        }
        fn styled_wrap(&self, p: &Pal, a: StyledWrapArgs<'_>, get_msg: &MsgRcFn<'_>, make_media: &MediaFn<'_>) -> El {
            crate::style::markdown_styled_wrap_split::<S>(
                p, a.body, a.fade, a.streaming, a.animate, a.style, a.highlights,
                crate::copied::shared(self), get_msg, make_media,
                a.tips, a.prompt, a.links, a.wrap, a.hints, a.stream_key, a.opts,
            )
        }
        fn video_reply(&self, p: &Pal, a: &SegReplyArgs<'_>, render: &SegRenderFn<'_>) -> Option<El> {
            crate::video::reply(self, p, a.session, a.row_key, a.src, a.streaming, render)
        }
        fn transcript_media(&self) -> bool { <S as TimelineHost>::transcript_media(self) }
        fn reply_index_contains(&self, session: &str, id: &str) -> bool {
            <S as TimelineHost>::reply_index(self, session).is_some_and(|index| index.contains(id))
        }
        fn media_reply(&self, p: &Pal, a: &SegReplyArgs<'_>, render: &SegRenderFn<'_>) -> Option<El> {
            let cfg = crate::media::Config::read(true, <S as TimelineHost>::knobs(self));
            crate::media::gallery::reply_markdown(
                self, p, a.session, a.row_key, a.src, &cfg, a.media_skip, a.message, a.col_w,
                render,
            )
        }
        fn find_markdown_highlights(&self, p: &Pal, row_key: &str) -> Vec<MdHighlight<'_>> {
            <S as TimelineHost>::find_markdown_highlights(self, p, row_key)
        }
        fn wrap_message(&self, el: El, id: &str) -> El { crate::images::menu::on_message::<S>(el, "", id) }
    }
}

// ---------------------------------------------------------------------------------------------
// Markdown

pub fn markdown_view<S: TimelineHost>(p: &Pal, src: &str, fade: f32, streaming: bool) -> El {
    markdown_tinted::<S>(p, src, fade, streaming, p.text, crate::style::content_w())
}

/// Resolved top-level row container geometry and `MarkdownStyle` for a reply segment.
#[inline(never)]
fn table_bleed_style_inner(
    s: &dyn ops::MarkdownOps,
    p: &Pal,
    session: &str,
    body: &str,
    allow_bleed: bool,
    scan: Option<row_height::TextScan>,
    exact_scan: bool,
) -> (rune_kit::MarkdownStyle, bool, f32, f32) {
    use opencode_ui::readability::table_width;
    use row_height::{FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_INDENT_FENCE, FLAG_MERMAID, FLAG_TABLE};
    let col_w = crate::style::content_w().max(0.0);
    let tw = table_width();
    let mut checked_table = match scan {
        Some(sc) if !sc.has(FLAG_TABLE) => Some(false),
        Some(_) if exact_scan => Some(true),
        _ => None,
    };
    let mut has_table = || *checked_table.get_or_insert_with(|| group_hash::may_have_table(body));
    if allow_bleed
        && ui::can_bleed(p, tw, col_w)
        && has_table()
        && let Some(bleed) = ui::bleed_style_for(p, tw, col_w, s.pane_width(session))
    {
        return bleed;
    }
    let (width, bool_code_ov) = match scan {
        Some(sc) => {
            let has_fence = sc.has(FLAG_FENCE);
            let has_display_math = sc.has(FLAG_DISPLAY_MATH)
                && (exact_scan || group_hash::may_display_math(body, has_fence));
            // Check tables before held exact-width readers so mixed replies still reflow mid-drag.
            if has_table() {
                (s.table_width(session), false)
            } else if has_display_math || (has_fence && sc.has(FLAG_INDENT_FENCE)) {
                (s.genui_width(session), false)
            } else if has_fence && sc.has(FLAG_MERMAID) {
                (s.diagram_width(session), false)
            } else {
                (crate::style::content_w(), has_fence)
            }
        }
        None => s.md_width(session, body),
    };
    (markdown_style(p, p.text, width), bool_code_ov, col_w, 0.0)
}

/// A reply's markdown, `message` being the reply it is: a right-click on it (or on one of its
/// images) opens the reply's menu.
/// `prompt` is the direction of the prompt the reply answers, which it reads in until its own
/// words arrive.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn markdown_view_find_in<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    row_key: &str,
    src: &str,
    fade: f32,
    streaming: bool,
    message: Option<&str>,
    prompt: Option<rune::Direction>,
) -> El {
    markdown_view_outlined(
        s,
        p,
        MarkdownViewArgs {
            session,
            row_key,
            src,
            fade,
            streaming,
            message,
            prompt,
            text_part: None,
            scan: None,
            media_skip: &[],
            stream_key: None,
            resolved_chips: None,
        },
    )
    .0
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn markdown_view_top<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    row_key: &str,
    src: &str,
    fade: f32,
    streaming: bool,
    part: (&str, usize),
    prompt: Option<rune::Direction>,
    scan: Option<row_height::TextScan>,
    media_skip: &[String],
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    resolved_chips: Option<Vec<crate::session_chips::ResolvedChip>>,
) -> (El, f32, f32) {
    markdown_view_outlined(
        s,
        p,
        MarkdownViewArgs {
            session,
            row_key,
            src,
            fade,
            streaming,
            message: Some(part.0),
            prompt,
            text_part: Some(part.1),
            scan,
            media_skip,
            stream_key,
            resolved_chips,
        },
    )
}

struct PreparedSegment<'a> {
    segment: Cow<'a, str>,
    seg_scope: String,
    marks: Vec<(usize, Vec<Range<usize>>, bool)>,
    ordinals: Vec<usize>,
    ranges: Vec<Vec<Range<usize>>>,
    active: Option<usize>,
}

#[inline(never)]
fn prepare_segment<'a>(
    row_key: &str,
    src: &'a str,
    hits: crate::genui::Hits<'_>,
    tag: char,
    range: Range<usize>,
    suffix: &str,
) -> PreparedSegment<'a> {
    let marks = crate::genui::hits_in(hits, &range);
    let active = marks.iter().position(|(_, _, on)| *on);
    let ordinals: Vec<_> = marks.iter().map(|(i, _, _)| *i).collect();
    let ranges: Vec<_> = marks.iter().map(|(_, m, _)| m.clone()).collect();
    let segment = if suffix.is_empty() {
        Cow::Borrowed(&src[range.clone()])
    } else {
        Cow::Owned(format!("{}{suffix}", &src[range.clone()]))
    };
    let seg_scope = format!("{row_key}-{tag}-{}", range.start);
    PreparedSegment {
        segment,
        seg_scope,
        marks,
        ordinals,
        ranges,
        active,
    }
}

#[inline(never)]
fn segment_highlights<'a>(
    p: &Pal,
    row_key: &str,
    marks: &'a [(usize, Vec<Range<usize>>, bool)],
) -> Vec<MdHighlight<'a>> {
    marks
        .iter()
        .map(|(i, m, on)| (m.as_slice(), crate::style::markdown_mark_in(p, row_key, *i, *on)))
        .collect()
}

fn apply_chip_rewrite(
    mut scan: row_height::TextScan,
    added: crate::session_chips::RewriteAdded,
) -> row_height::TextScan {
    use row_height::{
        FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_IMG, FLAG_LINK, FLAG_MATH, FLAG_PIPE, FLAG_SES_RAW,
        FLAG_TABLE, FLAG_TICK, FLAG_VIDEO,
    };
    scan.flags |= FLAG_LINK;
    if added.has_raw {
        scan.flags |= FLAG_SES_RAW;
    }
    if added.has_tick {
        scan.flags |= FLAG_TICK;
    }
    if added.has_img {
        scan.flags |= FLAG_IMG;
    }
    if added.has_pipe {
        scan.flags |= FLAG_PIPE;
    }
    // A chip rewrite can add `|` (from a title) or `-` (from a title or `session-raw:`) onto an
    // existing line, so conservatively mark `FLAG_TABLE` whenever any `|` is present.
    if scan.has(FLAG_PIPE) {
        scan.flags |= FLAG_TABLE;
    }
    if added.has_inline_math || (added.has_math_word && scan.has(FLAG_FENCE)) {
        scan.flags |= FLAG_MATH | FLAG_DISPLAY_MATH;
    }
    if added.has_video {
        scan.flags |= FLAG_VIDEO;
    }
    scan
}

/// Derives a prefix-verified `StreamSourceKey` for chip-rewritten Markdown by mixing the exact
/// ordered replacement edits `(src_start, src_end, replacement_bytes)` into the epoch while keeping
/// `source_id` stable (reusing one `VerifiedCache` slot per row and resetting via `EpochMismatch`
/// whenever a chip appears, moves, changes span, or resolves to a different label).
fn derived_chip_stream_key(
    key: Option<rune_kit::markdown::StreamSourceKey>,
    raw_len: usize,
    rewritten: &str,
    edits: &[crate::session_chips::RewriteEdit],
) -> Option<rune_kit::markdown::StreamSourceKey> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    const CHIP_EPOCH_SALT: u64 = 0x517c_c1b7_2722_0a95;
    let k = key.filter(|k| k.len == raw_len)?;
    let mut h = DefaultHasher::new();
    let (mut src_at, mut out_at) = (0usize, 0usize);
    for (r, rep_len) in edits {
        let gap = r.start.checked_sub(src_at)?;
        out_at = out_at.checked_add(gap)?;
        let out_end = out_at.checked_add(*rep_len)?;
        (r.start, r.end, rewritten.get(out_at..out_end)?).hash(&mut h);
        out_at = out_end;
        src_at = r.end;
    }
    edits.len().hash(&mut h);
    let mut epoch = k.epoch.wrapping_mul(CHIP_EPOCH_SALT) ^ h.finish();
    if epoch == k.epoch {
        epoch ^= 1;
    }
    Some(rune_kit::markdown::StreamSourceKey::new(k.source_id, epoch, rewritten.len()))
}

#[inline(never)]
fn markdown_view_outlined(
    s: &dyn ops::MarkdownOps,
    p: &Pal,
    a: MarkdownViewArgs<'_>,
) -> (El, f32, f32) {
    use row_height::{FLAG_FENCE, FLAG_SES, FLAG_TICK, FLAG_VIDEO};
    let MarkdownViewArgs {
        session,
        row_key,
        src,
        fade,
        streaming,
        message,
        prompt,
        text_part,
        scan,
        media_skip,
        stream_key,
        resolved_chips,
    } = a;
    // Session ids read as chips, except while Find marks the text as written.
    let hits = s.find_row_hits(row_key);
    let want_stream = stream_key.is_some_and(|k| k.len == src.len());
    let chips = if hits.is_none() {
        match resolved_chips {
            Some(resolved) if want_stream => (!resolved.is_empty())
                .then(|| s.rewrite_tracked_with_tips(src))
                .flatten(),
            Some(resolved) => s.rewrite_from_resolved(src, resolved).map(|r| (r, Vec::new())),
            None if scan.is_none_or(|sc| sc.has(FLAG_SES)) => {
                if want_stream {
                    s.rewrite_tracked_with_tips(src)
                } else {
                    s.rewrite_with_tips(src).map(|r| (r, Vec::new()))
                }
            }
            None => None,
        }
    } else {
        None
    };
    let chip_rewritten = chips.is_some();
    let (src, tips, scan, stream_key) = match chips {
        Some((rewritten, edits)) => {
            let next_scan = if rewritten.added.consumed_backtick {
                None
            } else {
                scan.map(|sc| apply_chip_rewrite(sc, rewritten.added))
            };
            let next_key = derived_chip_stream_key(stream_key, src.len(), &rewritten.text, &edits);
            (Cow::Owned(rewritten.text), rewritten.tips, next_scan, next_key)
        }
        None => (Cow::Borrowed(src), Vec::new(), scan, stream_key),
    };
    let src = src.as_ref();
    let src_len = src.len();
    let expected_epoch = stream_key.filter(|k| k.len == src_len).map(|k| k.epoch);
    let code_source_meta = (streaming
        && !chip_rewritten
        && !session.is_empty()
        && scan.is_none_or(|sc| sc.has(FLAG_FENCE)))
    .then(|| message.zip(text_part).zip(expected_epoch))
    .flatten();
    let code_source_cell: OnceCell<Option<crate::style::CodeSourceRef>> = OnceCell::new();
    let make_code_source = || {
        code_source_cell
            .get_or_init(|| {
                let ((msg, part), epoch) = code_source_meta?;
                s.code_source_for_part(CodeSourceReq {
                    session,
                    message: msg,
                    part,
                    len: src_len,
                    epoch,
                })
            })
            .clone()
    };
    let links = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_TICK)) {
        s.code_links(session, src)
    } else {
        None
    };
    let col_w = crate::style::content_w().max(0.0);
    let msg_rc_cell: OnceCell<Option<Rc<str>>> = OnceCell::new();
    let get_msg_rc = || msg_rc_cell.get_or_init(|| message.map(Rc::from)).clone();
    let make_media = || {
        Some(crate::images::markdown::MdMedia {
            message: get_msg_rc(),
            scope: Some(Rc::from(row_key)),
            ..s.md_media(session)
        })
    };
    let hints = scan.map(row_height::TextScan::markdown_hints);
    let animate = s.streaming_motion();
    // Window whole top-level timeline replies (`> 32` top-level blocks or table rows), settled or
    // streaming, outside Find highlights, native screen readers (matching `timeline/mod.rs`), and
    // eager mode.
    let allow_windowed = text_part.is_some()
        && hits.is_none()
        && crate::style::allow_windowed_markdown(s.screen_reader())
        && !(scan.is_none_or(|sc| sc.has(FLAG_FENCE)) && s.has_matching_code_block(src));
    let heading_offset = Cell::new(None);
    let media = OnceCell::new();
    let styled_wrap = |scope: &str,
                       body: &str,
                       eff_fade: f32,
                       style: rune_kit::MarkdownStyle,
                       bool_code_ov: bool,
                       highlights: &[MdHighlight<'_>],
                       whole: bool| {
        let wrap = s
            .code_wrap_of(scope)
            .with_overflow_frame(bool_code_ov.then(|| s.column_frame_key(session)).flatten())
            .with_code_source(if whole { make_code_source() } else { None });
        let whole_stream_key = if whole { stream_key } else { None };
        let table_key = whole_stream_key.map(|k| {
            let key =
                crate::table_fmt::TableCacheKey::new(k.source_id, crate::table_fmt::StreamRole::Full);
            if k.len == body.len() { key.with_epoch(k.epoch) } else { key }
        });
        let heading_level_offset = heading_offset.get().unwrap_or_else(|| {
            // Unsplit streaming replies pass an empty tail into `reply_heading_offset_split_keyed`
            // so `whole_stream_key` drives incremental heading checkpointing without editing `style.rs`.
            let offset = if streaming && whole_stream_key.is_some() {
                crate::style::reply_heading_offset_split_keyed(src, "", whole_stream_key)
            } else {
                crate::style::reply_heading_offset(src, streaming)
            };
            heading_offset.set(Some(offset));
            offset
        });
        let make_seg_media = || {
            if whole {
                make_media()
            } else {
                media.get_or_init(&make_media).clone()
            }
        };
        s.styled_wrap(
            p,
            StyledWrapArgs {
                body,
                fade: eff_fade,
                streaming,
                animate,
                style,
                highlights,
                tips: &tips,
                prompt,
                links: links.clone(),
                wrap,
                hints: if whole { hints } else { None },
                stream_key: whole_stream_key,
                opts: crate::style::SplitMarkdownOpts {
                    table_key,
                    code_index_offset: 0, diff_index_offset: 0,
                    heading_level_offset,
                    windowed: allow_windowed && whole, reply_streaming: streaming,
                },
            },
            &get_msg_rc,
            &make_seg_media,
        )
    };
    let render_seg = |tag: char, range: Range<usize>, suffix: &str| -> El {
        let prep = prepare_segment(row_key, src, hits, tag, range, suffix);
        let seg_hits = hits.map(|_| (prep.ranges.as_slice(), prep.active));
        if let Some(view) = s.genui_reply(
            p,
            &GenuiCallArgs {
                session,
                scope: &prep.seg_scope,
                row_key,
                ordinals: Some(&prep.ordinals),
                body: &prep.segment,
                streaming,
                hits: seg_hits,
                tips: &tips,
            },
            &|| fade,
            links.clone(),
        ) {
            return view;
        }
        let highlights = segment_highlights(p, row_key, &prep.marks);
        let (width, bool_code_ov) = s.md_width(session, &prep.segment);
        styled_wrap(
            &prep.seg_scope,
            &prep.segment,
            fade,
            markdown_style(p, p.text, width),
            bool_code_ov,
            &highlights,
            false,
        )
    };
    let seg_reply = SegReplyArgs { session, row_key, src, streaming, media_skip, message, col_w };
    let video_el = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_VIDEO)) {
        s.video_reply(p, &seg_reply, &|range, suffix| render_seg('v', range, suffix))
    } else {
        None
    };
    let media_el = if video_el.is_none()
        && !streaming
        && s.transcript_media()
        && (scan.is_none_or(|sc| sc.has(FLAG_TICK))
            || message.is_some_and(|id| s.reply_index_contains(session, id)))
    {
        s.media_reply(p, &seg_reply, &|range, suffix| render_seg('m', range, suffix))
    } else {
        None
    };
    let (el, row_max_w, row_pl) = video_el.or(media_el).map_or_else(
        || {
            let document_fade = |split: bool| {
                if streaming && let Some((id, part)) = message.zip(text_part) {
                    s.line_hold().document_fade(session, id, part, split, fade)
                } else {
                    fade
                }
            };
            let whole_fade = || document_fade(false);
            if scan.is_none_or(|sc| row_build::scan_may_have_ui(sc, streaming, src))
                && let Some(view) = s.genui_reply(
                    p,
                    &GenuiCallArgs {
                        session,
                        scope: row_key,
                        row_key,
                        ordinals: None,
                        body: src,
                        streaming,
                        hits,
                        tips: &tips,
                    },
                    &whole_fade,
                    links.clone(),
                )
            {
                return (view, col_w, 0.0);
            }
            let (style, bool_code_ov, row_max_w, row_pl) = table_bleed_style_inner(
                s,
                p,
                session,
                src,
                text_part.is_some(),
                scan,
                !chip_rewritten,
            );
            if streaming
                && hits.is_none()
                && let Some(split_el) =
                    crate::style::with_code_source(row_key, make_code_source(), || {
                        s.try_split(
                            p,
                            &SplitCallArgs {
                                session,
                                row_key,
                                body: src,
                                fade,
                                animate,
                                windowed: allow_windowed,
                                message,
                                prompt,
                                scan,
                                tips: &tips,
                                stream_key,
                                style: &style,
                                bool_code_ov,
                                max_w: row_max_w,
                                pl: row_pl,
                            },
                            &get_msg_rc,
                            &make_media,
                        )
                    })
            {
                document_fade(true);
                return (split_el, row_max_w, row_pl);
            }
            // A split reply can become one document when a later delimiter changes
            // how its prefix parses. Its remounted paragraphs are already on screen.
            let eff_fade = whole_fade();
            let highlights = s.find_markdown_highlights(p, row_key);
            let el = styled_wrap(row_key, src, eff_fade, style, bool_code_ov, &highlights, true);
            (el, row_max_w, row_pl)
        },
        |v| (v, col_w, 0.0),
    );
    let el = match message {
        Some(id) => s.wrap_message(el, id),
        None => el,
    };
    (el, row_max_w, row_pl)
}
