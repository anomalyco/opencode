//! Reply Markdown rendering and table-bleed layout helpers for [`super`].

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

/// Resolved top-level row container geometry and `MarkdownStyle` for a reply segment.
fn table_bleed_style<S: TimelineHost>(
    s: &S,
    p: &Pal,
    body: &str,
    allow_bleed: bool,
    scan: Option<row_height::TextScan>,
) -> (rune_kit::MarkdownStyle, bool, f32, f32) {
    use opencode_ui::readability::{TableWidth, table_width};
    use row_height::{FLAG_FENCE, FLAG_INDENT_FENCE, FLAG_MATH, FLAG_MERMAID, FLAG_PIPE};
    let col_w = crate::style::content_w().max(0.0);
    let tw = table_width();
    let may_pipe = scan.is_none_or(|sc| sc.has(FLAG_PIPE));
    if allow_bleed
        && tw != TableWidth::Column
        && may_pipe
        && group_hash::may_have_table(body)
        && let Some(bleed) = ui::bleed_style_for(p, tw, col_w, crate::genui::pane_width(s))
    {
        return bleed;
    }
    let (width, bool_code_ov) = match scan {
        Some(sc) if !sc.has(FLAG_PIPE) && !sc.has(FLAG_MATH) => {
            if !sc.has(FLAG_FENCE) {
                (crate::style::content_w(), false)
            } else if sc.has(FLAG_INDENT_FENCE) {
                (crate::genui::width(s), false)
            } else if sc.has(FLAG_MERMAID) {
                (crate::genui::diagram_width(s), false)
            } else {
                (crate::style::content_w(), true)
            }
        }
        _ => group_hash::markdown_width(s, body),
    };
    (markdown_style(p, p.text, width), bool_code_ov, col_w, 0.0)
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
    )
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
) -> (El, f32, f32) {
    use row_height::{FLAG_SES, FLAG_TICK, FLAG_VIDEO};
    // Session ids read as chips, except while Find marks the text as written.
    let hits = s.find_row_hits(row_key);
    let chips = if hits.is_none() && scan.is_none_or(|sc| sc.has(FLAG_SES)) {
        crate::session_chips::chips(s, src)
    } else {
        None
    };
    let tips = if chips.is_some() {
        crate::session_chips::tips(s, src)
    } else {
        Vec::new()
    };
    let src = chips.as_deref().unwrap_or(src);
    let scan = if chips.is_some() { None } else { scan };
    let stream_key = if chips.is_some() { None } else { stream_key };
    let links = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_TICK)) {
        s.code_links(session, src, false)
    } else {
        None
    };
    let col_w = crate::style::content_w().max(0.0);
    let msg_rc: Option<std::rc::Rc<str>> = message.map(std::rc::Rc::from);
    let make_media = || {
        Some(crate::images::markdown::MdMedia {
            message: msg_rc.clone(),
            scope: Some(std::rc::Rc::from(row_key)),
            ..crate::images::md_media(s, session)
        })
    };
    let hints = scan.map(row_height::TextScan::markdown_hints);
    let animate = crate::style::streaming_motion(s);
    // A reply with a ```ui outline in it draws it as parts (`genui`); any other takes this path.
    let render = |body: &str, section_hits, highlights| -> (El, f32, f32) {
        let whole_fade = || {
            if streaming && let Some((id, part)) = message.zip(text_part) {
                s.line_hold().document_fade(session, id, part, false, fade)
            } else {
                fade
            }
        };
        if scan.is_none_or(|sc| row_build::scan_may_have_ui(sc, streaming, body))
            && let Some(view) = crate::genui::reply(
                s,
                p,
                session,
                row_key,
                body,
                whole_fade,
                streaming,
                section_hits,
                &tips,
                links.clone(),
            )
        {
            return (view, col_w, 0.0);
        }
        let (style, bool_code_ov, row_max_w, row_pl) =
            table_bleed_style(s, p, body, text_part.is_some(), scan);
        if streaming
            && section_hits.is_none()
            && let Some(split_el) = stream_prefix::try_render_split(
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
                &style,
                bool_code_ov,
                row_max_w,
                row_pl,
                msg_rc.as_ref(),
                &make_media,
            )
        {
            if let Some((id, part)) = message.zip(text_part) {
                s.line_hold().document_fade(session, id, part, true, fade);
            }
            return (split_el, row_max_w, row_pl);
        }
        // A split reply can become one document when a later delimiter changes
        // how its prefix parses. Its remounted paragraphs are already on screen.
        let fade = whole_fade();
        let wrap = crate::style::CodeWrap::of(s, row_key).with_overflow_frame(
            bool_code_ov
                .then(|| crate::genui::column_frame_key(s))
                .flatten(),
        );
        let el = crate::style::markdown_styled_wrap_scanned::<S, _>(
            p,
            body,
            fade,
            streaming,
            animate,
            style,
            highlights,
            crate::copied::current(s),
            msg_rc.clone(),
            make_media,
            &tips,
            prompt,
            links.clone(),
            wrap,
            hints,
            stream_key,
        );
        (el, row_max_w, row_pl)
    };
    let media = std::cell::OnceCell::new();
    let render_seg = |tag: char, range: std::ops::Range<usize>, suffix: &str| -> El {
        let marks = crate::genui::hits_in(hits, &range);
        let active = marks.iter().position(|(_, _, on)| *on);
        let ranges: Vec<_> = marks.iter().map(|(_, m, _)| m.clone()).collect();
        let highlights = marks
            .iter()
            .map(|(i, m, on)| (m.as_slice(), crate::style::markdown_mark(p, *i, *on)))
            .collect();
        let owned;
        let segment = if suffix.is_empty() {
            &src[range.clone()]
        } else {
            owned = format!("{}{suffix}", &src[range.clone()]);
            owned.as_str()
        };
        let seg_scope = format!("{row_key}-{tag}-{}", range.start);
        if let Some(view) = crate::genui::reply(
            s,
            p,
            session,
            &seg_scope,
            segment,
            || fade,
            streaming,
            hits.map(|_| (ranges.as_slice(), active)),
            &tips,
            links.clone(),
        ) {
            return view;
        }
        let (width, bool_code_ov) = group_hash::markdown_width(s, segment);
        let wrap = crate::style::CodeWrap::of(s, &seg_scope).with_overflow_frame(
            bool_code_ov
                .then(|| crate::genui::column_frame_key(s))
                .flatten(),
        );
        crate::style::markdown_styled_wrap_scanned::<S, _>(
            p,
            segment,
            fade,
            streaming,
            animate,
            markdown_style(p, p.text, width),
            highlights,
            crate::copied::current(s),
            msg_rc.clone(),
            || media.get_or_init(&make_media).clone(),
            &tips,
            prompt,
            links.clone(),
            wrap,
            None,
            None,
        )
    };
    let video_el = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_VIDEO)) {
        crate::video::reply(s, p, session, row_key, src, streaming, |range, suffix| {
            render_seg('v', range, suffix)
        })
    } else {
        None
    };
    let media_el = if video_el.is_none()
        && !streaming
        && s.transcript_media()
        && scan.is_none_or(|sc| sc.has(FLAG_TICK))
    {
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
            |range, suffix| render_seg('m', range, suffix),
        )
    } else {
        None
    };
    let (el, row_max_w, row_pl) = video_el.or(media_el).map_or_else(
        || render(src, hits, s.find_markdown_highlights(p, row_key)),
        |v| (v, col_w, 0.0),
    );
    let el = match message {
        Some(id) => crate::images::menu::on_message::<S>(el, "", id),
        None => el,
    };
    (el, row_max_w, row_pl)
}
