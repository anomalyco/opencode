//! Reply Markdown rendering and table-bleed layout helpers for [`super`].

use std::borrow::Cow;
use std::ops::Range;

use rune::El;

use super::super::{group_hash, row_build, row_height, stream_prefix};
use super::{markdown_style, markdown_tinted, ui};
use crate::TimelineHost;
use crate::palette::Pal;

// ---------------------------------------------------------------------------------------------
// Markdown

pub fn markdown_view<S: TimelineHost>(p: &Pal, src: &str, fade: f32, streaming: bool) -> El {
    markdown_tinted::<S>(p, src, fade, streaming, p.text, crate::style::content_w())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn table_bleed_style_inner(
    p: &Pal,
    body: &str,
    allow_bleed: bool,
    scan: Option<row_height::TextScan>,
    exact_scan: bool,
    pane_w: &dyn Fn() -> f32,
    genui_w: &dyn Fn() -> f32,
    block_w: &dyn Fn() -> f32,
    diag_w: &dyn Fn() -> f32,
    md_width: &dyn Fn(&str) -> (f32, bool),
) -> (rune_kit::MarkdownStyle, bool, f32, f32) {
    use opencode_ui::readability::{TableWidth, table_width};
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
        && tw != TableWidth::Column
        && has_table()
        && let Some(bleed) = ui::bleed_style_for(p, tw, col_w, pane_w())
    {
        return bleed;
    }
    let (width, bool_code_ov) = match scan {
        Some(sc) => {
            let has_fence = sc.has(FLAG_FENCE);
            let has_display_math = sc.has(FLAG_DISPLAY_MATH)
                && (exact_scan || group_hash::may_display_math(body, has_fence));
            if has_display_math || (has_fence && sc.has(FLAG_INDENT_FENCE)) {
                (genui_w(), false)
            } else if has_table() {
                (block_w(), false)
            } else if has_fence && sc.has(FLAG_MERMAID) {
                (diag_w(), false)
            } else {
                (crate::style::content_w(), has_fence)
            }
        }
        None => md_width(body),
    };
    (markdown_style(p, p.text, width), bool_code_ov, col_w, 0.0)
}

/// Resolved top-level row container geometry and `MarkdownStyle` for a reply segment.
fn table_bleed_style<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    body: &str,
    allow_bleed: bool,
    scan: Option<row_height::TextScan>,
    exact_scan: bool,
) -> (rune_kit::MarkdownStyle, bool, f32, f32) {
    table_bleed_style_inner(
        p,
        body,
        allow_bleed,
        scan,
        exact_scan,
        &|| crate::genui::pane_width_for(s, Some(session)),
        &|| crate::genui::width_for(s, Some(session)),
        &|| crate::genui::block_width_for(s, Some(session)),
        &|| crate::genui::diagram_width_for(s, Some(session)),
        &|b| group_hash::markdown_width_for(s, Some(session), b),
    )
}

/// A reply's markdown, `message` being the reply it is: a right-click on it (or on one of its
/// images) opens the reply's menu.
/// `prompt` is the direction of the prompt the reply answers, which it reads in until its own
/// words arrive.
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
    markdown_view_inner(
        s,
        p,
        session,
        row_key,
        src,
        fade,
        streaming,
        message,
        prompt,
        None,
        None,
        &[],
        None,
        None,
    )
    .0
}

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
    markdown_view_inner(
        s,
        p,
        session,
        row_key,
        src,
        fade,
        streaming,
        Some(part.0),
        prompt,
        Some(part.1),
        scan,
        media_skip,
        stream_key,
        resolved_chips,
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
) -> Vec<(&'a [Range<usize>], rune_kit::Highlight)> {
    marks
        .iter()
        .map(|(i, m, on)| (m.as_slice(), crate::style::markdown_mark_in(p, row_key, *i, *on)))
        .collect()
}

type StyledWrapFn<'a> = dyn Fn(
        &str,
        &str,
        f32,
        rune_kit::MarkdownStyle,
        bool,
        Vec<(&[Range<usize>], rune_kit::Highlight)>,
        bool,
    ) -> El
    + 'a;

struct MarkdownViewHooks<'a> {
    genui_reply: &'a dyn Fn(&str, Option<&[usize]>, &str, &dyn Fn() -> f32, crate::genui::Hits<'_>) -> Option<El>,
    table_bleed: &'a dyn Fn(&str, bool) -> (rune_kit::MarkdownStyle, bool, f32, f32),
    try_split: &'a dyn Fn(&str, &rune_kit::MarkdownStyle, bool, f32, f32) -> Option<El>,
    document_fade: &'a dyn Fn(bool) -> f32,
    md_width: &'a dyn Fn(&str) -> (f32, bool),
    styled_wrap: &'a StyledWrapFn<'a>,
    video_reply: &'a dyn Fn(&dyn Fn(Range<usize>, &str) -> El) -> Option<El>,
    transcript_media: &'a dyn Fn() -> bool,
    media_reply: &'a dyn Fn(&dyn Fn(Range<usize>, &str) -> El) -> Option<El>,
    find_highlights: &'a dyn Fn() -> Vec<(&'a [Range<usize>], rune_kit::Highlight)>,
    wrap_message: &'a dyn Fn(El) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn markdown_view_outlined(
    p: &Pal,
    row_key: &str,
    src: &str,
    fade: f32,
    streaming: bool,
    allow_bleed: bool,
    scan: Option<row_height::TextScan>,
    hits: crate::genui::Hits<'_>,
    col_w: f32,
    hooks: &MarkdownViewHooks<'_>,
) -> (El, f32, f32) {
    use row_height::FLAG_VIDEO;
    let render_seg = |tag: char, range: Range<usize>, suffix: &str| -> El {
        let prep = prepare_segment(row_key, src, hits, tag, range, suffix);
        let seg_hits = hits.map(|_| (prep.ranges.as_slice(), prep.active));
        if let Some(view) =
            (hooks.genui_reply)(&prep.seg_scope, Some(&prep.ordinals), &prep.segment, &|| fade, seg_hits)
        {
            return view;
        }
        let highlights = segment_highlights(p, row_key, &prep.marks);
        let (width, bool_code_ov) = (hooks.md_width)(&prep.segment);
        (hooks.styled_wrap)(
            &prep.seg_scope,
            &prep.segment,
            fade,
            markdown_style(p, p.text, width),
            bool_code_ov,
            highlights,
            false,
        )
    };
    let video_el = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_VIDEO)) {
        (hooks.video_reply)(&|range, suffix| render_seg('v', range, suffix))
    } else {
        None
    };
    let media_el = if video_el.is_none()
        && !streaming
        && (hooks.transcript_media)()
    {
        (hooks.media_reply)(&|range, suffix| render_seg('m', range, suffix))
    } else {
        None
    };
    let (el, row_max_w, row_pl) = video_el.or(media_el).map_or_else(
        || {
            let whole_fade = || (hooks.document_fade)(false);
            if scan.is_none_or(|sc| row_build::scan_may_have_ui(sc, streaming, src))
                && let Some(view) = (hooks.genui_reply)(row_key, None, src, &whole_fade, hits)
            {
                return (view, col_w, 0.0);
            }
            let (style, bool_code_ov, row_max_w, row_pl) = (hooks.table_bleed)(src, allow_bleed);
            if streaming
                && hits.is_none()
                && let Some(split_el) =
                    (hooks.try_split)(src, &style, bool_code_ov, row_max_w, row_pl)
            {
                let _ = (hooks.document_fade)(true);
                return (split_el, row_max_w, row_pl);
            }
            // A split reply can become one document when a later delimiter changes
            // how its prefix parses. Its remounted paragraphs are already on screen.
            let eff_fade = whole_fade();
            let highlights = (hooks.find_highlights)();
            let el = (hooks.styled_wrap)(
                row_key,
                src,
                eff_fade,
                style,
                bool_code_ov,
                highlights,
                true,
            );
            (el, row_max_w, row_pl)
        },
        |v| (v, col_w, 0.0),
    );
    ((hooks.wrap_message)(el), row_max_w, row_pl)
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

#[allow(clippy::too_many_arguments)]
fn markdown_view_inner<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    row_key: &str,
    src: &str,
    fade: f32,
    streaming: bool,
    message: Option<&str>,
    prompt: Option<rune::Direction>,
    text_part: Option<usize>,
    scan: Option<row_height::TextScan>,
    media_skip: &[String],
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    resolved_chips: Option<Vec<crate::session_chips::ResolvedChip>>,
) -> (El, f32, f32) {
    use row_height::{FLAG_SES, FLAG_TICK};
    // Session ids read as chips, except while Find marks the text as written.
    let hits = s.find_row_hits(row_key);
    let want_stream = stream_key.is_some_and(|k| k.len == src.len());
    let chips = if hits.is_none() {
        match resolved_chips {
            Some(resolved) if want_stream => (!resolved.is_empty())
                .then(|| crate::session_chips::rewrite_tracked_with_tips(s, src))
                .flatten(),
            Some(resolved) => crate::session_chips::rewrite_from_resolved(s, src, resolved)
                .map(|r| (r, Vec::new())),
            None if scan.is_none_or(|sc| sc.has(FLAG_SES)) => {
                if want_stream {
                    crate::session_chips::rewrite_tracked_with_tips(s, src)
                } else {
                    crate::session_chips::rewrite_with_tips(s, src).map(|r| (r, Vec::new()))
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
        && scan.is_none_or(|sc| sc.has(row_height::FLAG_FENCE)))
    .then(|| message.zip(text_part).zip(expected_epoch))
    .flatten();
    let code_source_cell: std::cell::OnceCell<Option<crate::style::CodeSourceRef>> =
        std::cell::OnceCell::new();
    let make_code_source = || {
        code_source_cell
            .get_or_init(|| {
                let ((msg, part), epoch) = code_source_meta?;
                crate::style::CodeSourceRef::for_part(s, session, msg, part, src_len, epoch)
            })
            .clone()
    };
    let links = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_TICK)) {
        s.code_links(session, src, false)
    } else {
        None
    };
    let col_w = crate::style::content_w().max(0.0);
    let msg_rc_cell: std::cell::OnceCell<Option<std::rc::Rc<str>>> = std::cell::OnceCell::new();
    let get_msg_rc = || {
        msg_rc_cell
            .get_or_init(|| message.map(std::rc::Rc::from))
            .clone()
    };
    let make_media = || {
        Some(crate::images::markdown::MdMedia {
            message: get_msg_rc(),
            scope: Some(std::rc::Rc::from(row_key)),
            ..crate::images::md_media(s, session)
        })
    };
    let hints = scan.map(row_height::TextScan::markdown_hints);
    let animate = crate::style::streaming_motion(s);
    // Window only settled whole top-level timeline replies (`> 32` top-level blocks or table rows)
    // outside Find highlights, native assistive trees (matching `timeline/mod.rs`), and eager mode.
    let allow_windowed = text_part.is_some()
        && !streaming
        && hits.is_none()
        && !(cfg!(not(target_arch = "wasm32")) && s.assistive())
        && !crate::timeline::EAGER_ROWS.get();
    let heading_offset = std::cell::Cell::new(None);
    let media = std::cell::OnceCell::new();

    markdown_view_outlined(
        p,
        row_key,
        src,
        fade,
        streaming,
        text_part.is_some(),
        scan,
        hits,
        col_w,
        &MarkdownViewHooks {
            genui_reply: &|scope, ordinals, body, fade_fn, section_hits| {
                crate::genui::reply_in(
                    s,
                    p,
                    session,
                    scope,
                    row_key,
                    ordinals,
                    body,
                    || fade_fn(),
                    streaming,
                    section_hits,
                    &tips,
                    links.clone(),
                )
            },
            table_bleed: &|body, allow| table_bleed_style(s, p, session, body, allow, scan, !chip_rewritten),
            try_split: &|body, style, bool_code_ov, max_w, pl| {
                crate::style::with_code_source(row_key, make_code_source(), || {
                    stream_prefix::try_render_split(
                        s,
                        p,
                        session,
                        row_key,
                        body,
                        fade,
                        animate,
                        message,
                        prompt,
                        scan,
                        &tips,
                        stream_key,
                        style,
                        bool_code_ov,
                        max_w,
                        pl,
                        &get_msg_rc,
                        &make_media,
                    )
                })
            },
            document_fade: &|split| {
                if streaming && let Some((id, part)) = message.zip(text_part) {
                    s.line_hold().document_fade(session, id, part, split, fade)
                } else {
                    fade
                }
            },
            md_width: &|seg| group_hash::markdown_width_for(s, Some(session), seg),
            styled_wrap: &|scope, body, eff_fade, style, bool_code_ov, highlights, whole| {
                let wrap = crate::style::CodeWrap::of(s, scope)
                    .with_overflow_frame(
                        bool_code_ov
                            .then(|| crate::genui::column_frame_key_for(s, Some(session)))
                            .flatten(),
                    )
                    .with_code_source(if whole { make_code_source() } else { None });
                let whole_stream_key = if whole { stream_key } else { None };
                let table_key = whole_stream_key.map(|k| {
                    let key = crate::table_fmt::TableCacheKey::new(
                        k.source_id,
                        crate::table_fmt::StreamRole::Full,
                    );
                    if k.len == body.len() { key.with_epoch(k.epoch) } else { key }
                });
                let heading_level_offset = heading_offset.get().unwrap_or_else(|| {
                    let offset = crate::style::reply_heading_offset(src, streaming);
                    heading_offset.set(Some(offset));
                    offset
                });
                crate::style::markdown_styled_wrap_split::<S>(
                    p,
                    body,
                    eff_fade,
                    streaming,
                    animate,
                    style,
                    &highlights,
                    crate::copied::shared(s),
                    &get_msg_rc,
                    || {
                        if whole {
                            make_media()
                        } else {
                            media.get_or_init(&make_media).clone()
                        }
                    },
                    &tips,
                    prompt,
                    links.clone(),
                    wrap,
                    if whole { hints } else { None },
                    whole_stream_key,
                    crate::style::SplitMarkdownOpts {
                        table_key,
                        code_index_offset: 0,
                        heading_level_offset,
                        windowed: allow_windowed && whole,
                    },
                )
            },
            video_reply: &|render_seg| {
                crate::video::reply(s, p, session, row_key, src, streaming, |range, suffix| {
                    render_seg(range, suffix)
                })
            },
            transcript_media: &|| s.transcript_media() && (scan.is_none_or(|sc| sc.has(FLAG_TICK))
                || message.is_some_and(|id| s.reply_index(session).is_some_and(|index| index.contains(id)))),
            media_reply: &|render_seg| {
                let cfg = crate::media::Config::read(true, s.knobs());
                crate::media::gallery::reply_markdown(
                    s,
                    p,
                    session,
                    row_key,
                    src,
                    &cfg,
                    media_skip,
                    message,
                    col_w,
                    |range, suffix| render_seg(range, suffix),
                )
            },
            find_highlights: &|| s.find_markdown_highlights(p, row_key),
            wrap_message: &|el| match message {
                Some(id) => crate::images::menu::on_message::<S>(el, "", id),
                None => el,
            },
        },
    )
}
