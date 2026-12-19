//! Timeline-specific Markdown, reasoning disclosure, and stopped-turn helpers.
//!
//! Shared pure UI tokens, typography, layout metrics, Markdown styling, Find marks, and spinners
//! live in [`opencode_ui::style`] and are re-exported here for compatibility.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

type CodeLinks = Rc<HashMap<String, Option<String>>>;
type MdMedia = crate::images::markdown::MdMedia;

use rune::{Color, El, TextStyle, Tx, row, text};
use rune_kit::{Markdown, MarkdownStyle};

use crate::TimelineHost;
use crate::palette::Pal;

mod outline;
mod reasoning;
mod wrap;

pub(crate) use self::reasoning::{
    THOUGHT, TRIGGER_INSET, ThoughtStreamMeta, reasoning_in_row, thought_font, thought_height_hint,
};
pub use self::reasoning::{ThoughtPart, reasoning, reasoning_at};

pub use self::wrap::CodeWrap;
pub(crate) use self::wrap::{
    CodeSourceRef, may_have_mermaid_diagram, strip_fence_container as wrap_strip_fence_container,
    with_code_source,
};
pub use opencode_ui::style::*;

/// Parse dialect for assistant replies, reasoning thoughts, GenUI Markdown, and tinted Markdown
/// views: enables clickable HTTP(S) URLs inside inline code spans.
pub const REPLY_DIALECT: rune_kit::markdown::Dialect =
    rune_kit::markdown::Dialect::new().autolink_code(true);

/// Whether streaming Markdown motion (diagram piece transitions and token word-reveal) is active.
#[inline]
pub(crate) fn streaming_motion<S: TimelineHost>(s: &S) -> bool {
    s.smooth_timeline() && !s.software_decorative_reduced() && !s.reduced_motion()
}

/// `copied` are the copy buttons showing their ticks (`copied::current`), for code blocks' own.
/// `chips` are the tooltips of the session chips in `src` (`session_chips::tips`), by link.
/// `code_links` is the inline code naming files the host found (`TimelineHost::code_links`).
#[allow(clippy::too_many_arguments)]
pub fn markdown_styled<S: TimelineHost>(
    p: &Pal,
    src: &str,
    fade: f32,
    streaming: bool,
    style: MarkdownStyle,
    highlights: &[(&[Range<usize>], rune_kit::Highlight)],
    copied: Vec<String>,
    media: Option<MdMedia>,
    chips: &[(String, String)],
    tentative: Option<rune::Direction>,
    code_links: Option<CodeLinks>,
) -> El {
    markdown_styled_wrap::<S>(
        p,
        src,
        fade,
        streaming,
        style,
        highlights,
        copied,
        media,
        chips,
        tentative,
        code_links,
        CodeWrap::default(),
    )
}

/// Link-interaction options differing between assistant reply Markdown and user-bubble Markdown.
pub(crate) struct MarkdownLinkOpts {
    pub check_can_open_session: bool,
    pub instant_external: bool,
    pub session: Option<String>,
    pub message: Option<Rc<str>>,
}

thread_local! {
    static EMPTY_TIPS: Rc<[(String, String)]> = Rc::from([]);
}

/// Shared zero-allocation empty session-chip tooltip slice for Markdown builds without chips.
#[inline]
pub(crate) fn empty_tips() -> Rc<[(String, String)]> {
    EMPTY_TIPS.with(Rc::clone)
}

#[inline]
fn shared_tips(chips: &[(String, String)]) -> Rc<[(String, String)]> {
    if chips.is_empty() {
        empty_tips()
    } else {
        Rc::from(chips)
    }
}

/// Bundled shared Markdown chrome parameters threaded through [`configure_markdown`].
pub(crate) struct MarkdownExtras<'a> {
    pub style: MarkdownStyle,
    pub highlights: &'a [(&'a [Range<usize>], rune_kit::Highlight)],
    pub copied: Rc<[String]>,
    pub tips: Rc<[(String, String)]>,
    pub has_session_refs: bool,
    pub has_fence: bool,
    pub code_links: Option<CodeLinks>,
    pub code_wrap: CodeWrap,
    pub link_opts: MarkdownLinkOpts,
    pub selectable: bool,
}

fn code_links_key(links: Option<&HashMap<String, Option<String>>>) -> Option<u64> {
    let links = links?;
    let mut sum = 0u64;
    for (k, v) in links {
        let mut one = rustc_hash::FxHasher::default();
        (k.as_str(), v.as_deref()).hash(&mut one);
        let mut m = one.finish();
        m ^= m >> 30;
        m = m.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        m ^= m >> 27;
        m = m.wrapping_mul(0x94d0_49bb_1331_11eb);
        m ^= m >> 31;
        sum = sum.wrapping_add(m);
    }
    let mut h = rustc_hash::FxHasher::default();
    (links.len(), sum).hash(&mut h);
    Some(h.finish())
}

fn unverified_code_link(url: &str, links: Option<&HashMap<String, Option<String>>>) -> bool {
    url.strip_prefix(CODE_LINK)
        .is_some_and(|code| !links.is_some_and(|f| f.contains_key(code)))
}

/// Wires shared timeline Markdown chrome (selection, wide scrolling, code/diagram cards,
/// per-block wrap overrides, session chips, verified inline-code file links, tooltips, and
/// primary/secondary link handlers) onto `md`.
pub(crate) fn configure_markdown<S: TimelineHost>(
    p: &Pal,
    md: Markdown,
    extras: MarkdownExtras<'_>,
) -> Markdown {
    configure_markdown_offset::<S>(p, md, extras, 0)
}

#[inline(never)]
fn apply_markdown_core(
    pal: &Pal,
    md: Markdown,
    style: MarkdownStyle,
    copied: &[String],
    wrap_scope: &Rc<str>,
    overflow_frame: Option<&str>,
    wrap_meta: (bool, usize, Option<u64>),
    selectable: bool,
) -> Markdown {
    let (wrap_default, code_index_offset, source_key) = wrap_meta;
    md.autolink_code(true)
        .style(style)
        .selectable(selectable)
        .scroll_wide(true)
        // Official Markdown sets `overflow-wrap: break-word` (`packages/session-ui/src/components/markdown.css:54`)
        // so long URLs wrap inside the column while `scroll_wide(true)` keeps code and tables scrolling.
        .wrap_anywhere(true)
        .wrap_code(wrap_default)
        .code_frame_key((
            (pal.theme, pal.generation, pal.dark, pal.forced, pal.readable),
            opencode_ui::readability::stamp(),
            opencode_i18n::locale().id(),
            copied,
            wrap_default,
            wrap_scope,
            overflow_frame,
            crate::scroller::device_scale().to_bits(),
            code_index_offset,
            source_key,
        ))
}

fn configure_markdown_offset<S: TimelineHost>(
    p: &Pal,
    md: Markdown,
    extras: MarkdownExtras<'_>,
    code_index_offset: usize,
) -> Markdown {
    use crate::user_parts::{session_of_link, session_of_raw_link};
    let MarkdownExtras {
        style,
        highlights,
        copied,
        tips,
        has_session_refs,
        has_fence,
        code_links,
        code_wrap,
        link_opts,
        selectable,
    } = extras;
    let style = style.math_scale(crate::scroller::device_scale());
    let pal = *p;
    let full = has_fence.then(|| wrap::shared_markdown_style(&style));
    let code_key = code_links_key(code_links.as_deref());
    let CodeWrap {
        default: wrap_default,
        scope: wrap_scope,
        overrides: wrap_overrides,
        overflow_frame,
        source: code_source,
    } = code_wrap;
    let MarkdownLinkOpts {
        check_can_open_session,
        instant_external,
        session: msg_session,
        message,
    } = link_opts;
    let source_key = code_source.as_ref().map(wrap::CodeSourceRef::frame_key);
    let mut md = apply_markdown_core(
        &pal,
        md,
        style,
        &copied,
        &wrap_scope,
        overflow_frame.as_deref(),
        (wrap_default, code_index_offset, source_key),
        selectable,
    );
    // Callers pass a fresh Markdown; skip when empty to avoid work on the common path.
    if !highlights.is_empty() {
        md = md.highlights(highlights.iter().cloned());
    }
    md = md
        .code_frame({
            let wrap_scope = Rc::clone(&wrap_scope);
            move |card, c| {
                wrap::code_card::<S>(
                    &pal,
                    card,
                    c,
                    &copied,
                    wrap_default,
                    &wrap_scope,
                    overflow_frame.as_deref(),
                    code_index_offset,
                    code_source.as_ref(),
                )
            }
        })
        .on_link_key((check_can_open_session, instant_external, code_key));
    md = if code_links.is_none() && !check_can_open_session && !instant_external {
        md.on_link_tx(
            |s: &mut S, url: &str, tx: &mut Tx| match session_of_link(url) {
                Some(_) if tx.button() == rune::PointerButton::Middle => {}
                Some(id) => {
                    crate::session_chips::preview::dismiss(s, tx);
                    s.open_session(id, tx);
                }
                None if session_of_raw_link(url).is_some() || url.starts_with(CODE_LINK) => {}
                None => s.open_link(url, tx),
            },
        )
    } else {
        let code_click = code_links.as_ref().map(Rc::clone);
        md.on_link_tx(
            move |s: &mut S, url: &str, tx: &mut Tx| match session_of_link(url) {
                // A session's chip is the app's own address: a middle click opens nothing (Desktop's
                // window-open handler refuses its own pages).
                Some(_) if tx.button() == rune::PointerButton::Middle => {}
                Some(id) if !check_can_open_session || s.can_open_session() => {
                    crate::session_chips::preview::dismiss(s, tx);
                    s.open_session(id, tx);
                }
                Some(_) => {}
                None if session_of_raw_link(url).is_some() => {}
                // Block attacker-authored `[click](opencode-code-path:...)` links in Markdown: only
                // app-verified inline code spans present in `code_links` may use `CODE_LINK`.
                None if unverified_code_link(url, code_click.as_deref()) => {}
                None => {
                    if instant_external {
                        tx.instant();
                    }
                    s.open_link(url, tx);
                }
            },
        )
    };
    if let Some(full) = full {
        md = md
            .diagram_frame(move |card, d| crate::diagram::frame::<S>(&pal, card, d, &full))
            .diagram_frame_key((
                pal.theme,
                pal.generation,
                pal.dark,
                pal.forced,
                pal.readable,
                opencode_ui::readability::stamp(),
                opencode_i18n::locale().id(),
                crate::diagram::shown_id(),
            ));
    }
    if let Some(ver) = S::reply_link_help_version() {
        md = md.link_help_key((code_key, &*tips, ver, opencode_i18n::locale().id()));
    }
    // A verified inline-code path shows its resolved target when workspace suffix search
    // redirected a bare/partial name (or when shadowed by an external path), and `None` when
    // it opens the exact path written. Attacker-authored `opencode-code-path:` Markdown links
    // NEVER suppress their hover URL.
    md = if code_links.is_none() && tips.is_empty() {
        md.link_help(|url| {
            if session_of_raw_link(url).is_some()
                || (S::HAS_CHIP_PREVIEW && session_of_link(url).is_some())
            {
                None
            } else {
                S::reply_link_help(url)
            }
        })
    } else {
        let code_help = code_links.as_ref().map(Rc::clone);
        md.link_help(move |url| {
            if let Some(code) = url.strip_prefix(CODE_LINK)
                && let Some(tip) = code_help.as_ref().and_then(|f| f.get(code))
            {
                return tip.clone();
            }
            if session_of_raw_link(url).is_some()
                || (S::HAS_CHIP_PREVIEW && session_of_link(url).is_some())
            {
                return None;
            }
            tips.iter()
                .find(|(l, _)| l == url)
                .map(|(_, t)| t.clone())
                .or_else(|| S::reply_link_help(url))
        })
    };
    md = outline::apply_markdown_overrides(
        md,
        wrap_overrides,
        &wrap_scope,
        wrap_default,
        code_index_offset,
        has_session_refs,
        &pal,
    );
    md = md.on_link_secondary_key((code_key, msg_session.as_deref(), message.as_deref()));
    md = if code_links.is_none() && message.is_none() {
        md.on_link_secondary(|s: &mut S, url: &str, press, tx: &mut Tx| {
            if let Some(id) = session_of_link(url).or_else(|| session_of_raw_link(url)) {
                crate::session_chips::preview::dismiss(s, tx);
                s.session_chip_menu(id, press, tx);
            } else if !url.starts_with(CODE_LINK) {
                let _ = s.reply_link_menu(url, press, tx);
            }
        })
    } else {
        let code_menu = code_links.as_ref().map(Rc::clone);
        md.on_link_secondary(move |s: &mut S, url: &str, press, tx: &mut Tx| {
            if let Some(id) = session_of_link(url).or_else(|| session_of_raw_link(url)) {
                crate::session_chips::preview::dismiss(s, tx);
                s.session_chip_menu(id, press, tx);
            } else if (unverified_code_link(url, code_menu.as_deref())
                || !s.reply_link_menu(url, press, tx))
                && let Some(mid) = &message
            {
                let at = crate::images::menu::MenuAt {
                    session: msg_session
                        .clone()
                        .or_else(|| s.active_session_id().map(str::to_owned)),
                    message: Some(mid.to_string()),
                    image: None,
                };
                s.context_menu(at, press, tx);
            }
        })
    };
    if S::HAS_CHIP_PREVIEW && has_session_refs {
        md = md.on_link_hover(|s: &mut S, url, rect, tx| {
            crate::session_chips::preview::on_link_hover(s, url, rect, tx);
        });
    }
    outline::apply_markdown_code_links(md, p, code_links)
}

/// Pre-scanned content hints from `timeline::row_height::TextScan` used to skip redundant
/// table, session-link, image, and favicon wiring on replies without those constructs.
#[derive(Clone, Copy, Default)]
pub(crate) struct MarkdownHints {
    pub(crate) has_pipe: bool,
    pub(crate) has_img: bool,
    pub(crate) has_link: bool,
    pub(crate) has_ses_raw: bool,
    pub(crate) has_fence: bool,
}

/// Like [`markdown_styled`], with explicit code-block wrapping preference and per-block overrides.
#[allow(clippy::too_many_arguments)]
pub fn markdown_styled_wrap<S: TimelineHost>(
    p: &Pal,
    src: &str,
    fade: f32,
    streaming: bool,
    style: MarkdownStyle,
    highlights: &[(&[Range<usize>], rune_kit::Highlight)],
    copied: Vec<String>,
    media: Option<MdMedia>,
    chips: &[(String, String)],
    tentative: Option<rune::Direction>,
    code_links: Option<CodeLinks>,
    code_wrap: CodeWrap,
) -> El {
    let copied = if copied.is_empty() {
        crate::copied::empty()
    } else {
        Rc::from(copied)
    };
    markdown_styled_wrap_scanned::<S>(
        p,
        src,
        fade,
        streaming,
        true,
        style,
        highlights,
        copied,
        || None,
        || media,
        chips,
        tentative,
        code_links,
        code_wrap,
        None,
        None,
        0,
    )
}

pub(crate) use self::outline::{reply_heading_offset, reply_heading_offset_split};

/// Split-render options threaded from `timeline::stream_prefix` into [`markdown_styled_wrap_split`].
#[derive(Clone, Copy)]
pub(crate) struct SplitMarkdownOpts {
    pub(crate) table_key: Option<crate::table_fmt::TableCacheKey>,
    pub(crate) code_index_offset: usize,
    pub(crate) heading_level_offset: u8,
}

#[inline]
fn mix_table_fmt_epoch(raw_epoch: u64, edit_epoch: u64) -> u64 {
    let mixed = raw_epoch.wrapping_mul(0x517c_c1b7_2722_0a95)
        ^ edit_epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ 0x7ab1_ef07_u64;
    if mixed == raw_epoch { mixed ^ 1 } else { mixed }
}

/// Drops empty/inverted spans and sorts/merges overlapping or adjacent ranges, matching
/// `rune_kit`'s private `normalize_ranges` so zero-width edits (such as colon insertions in
/// `table_fmt.rs`) remain inside merged adjacent ranges when remapping.
fn normalize_highlight_ranges(ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = ranges.iter().filter(|r| r.start < r.end).cloned().collect();
    if out.len() <= 1 || out.windows(2).all(|w| w[0].end < w[1].start) {
        return out;
    }
    out.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        if let Some(prev) = merged.last_mut()
            && prev.end >= r.start
        {
            prev.end = prev.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn markdown_styled_wrap_scanned<S: TimelineHost>(
    p: &Pal,
    src: &str,
    fade: f32,
    streaming: bool,
    animate: bool,
    style: MarkdownStyle,
    highlights: &[(&[Range<usize>], rune_kit::Highlight)],
    copied: Rc<[String]>,
    make_message: impl FnOnce() -> Option<Rc<str>>,
    make_media: impl FnOnce() -> Option<MdMedia>,
    chips: &[(String, String)],
    tentative: Option<rune::Direction>,
    code_links: Option<CodeLinks>,
    code_wrap: CodeWrap,
    hints: Option<MarkdownHints>,
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    heading_level_offset: u8,
) -> El {
    let table_key = stream_key.map(|k| {
        crate::table_fmt::TableCacheKey::new(k.source_id, crate::table_fmt::StreamRole::Full)
    });
    markdown_styled_wrap_split::<S>(
        p,
        src,
        fade,
        streaming,
        animate,
        style,
        highlights,
        copied,
        make_message,
        make_media,
        chips,
        tentative,
        code_links,
        code_wrap,
        hints,
        stream_key,
        SplitMarkdownOpts { table_key, code_index_offset: 0, heading_level_offset },
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn markdown_styled_wrap_split<S: TimelineHost>(
    p: &Pal,
    src: &str,
    fade: f32,
    streaming: bool,
    animate: bool,
    style: MarkdownStyle,
    highlights: &[(&[Range<usize>], rune_kit::Highlight)],
    copied: Rc<[String]>,
    make_message: impl FnOnce() -> Option<Rc<str>>,
    make_media: impl FnOnce() -> Option<MdMedia>,
    chips: &[(String, String)],
    tentative: Option<rune::Direction>,
    code_links: Option<CodeLinks>,
    code_wrap: CodeWrap,
    hints: Option<MarkdownHints>,
    stream_key: Option<rune_kit::markdown::StreamSourceKey>,
    split_opts: SplitMarkdownOpts,
) -> El {
    // Its texts join the timeline's selection group rather than forming one of their own, so
    // a drag runs on out of this reply into the rest of the timeline.
    let rewritten = S::rewrite_markdown(src);
    let raw_src = rewritten.as_deref().unwrap_or(src);
    let hints = if rewritten.is_some() { None } else { hints };
    let table_key = if rewritten.is_some() {
        None
    } else {
        split_opts.table_key
    };
    let build = |enhanced: &crate::table_fmt::EnhancedView<'_>| -> El {
        let md_src = enhanced.text;
        let has_session_refs = !chips.is_empty()
            || hints.map_or_else(|| md_src.contains("session-raw:"), |h| h.has_ses_raw);
        let remapped_ranges: Vec<Vec<Range<usize>>> =
            if !highlights.is_empty() && enhanced.is_edited() {
                highlights
                    .iter()
                    .map(|(rs, _)| {
                        normalize_highlight_ranges(rs)
                            .into_iter()
                            .map(|r| enhanced.remap_range(r))
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let remapped_highlights: Vec<(&[Range<usize>], rune_kit::Highlight)> =
            if remapped_ranges.is_empty() {
                Vec::new()
            } else {
                remapped_ranges
                    .iter()
                    .zip(highlights)
                    .map(|(rs, (_, hl))| (rs.as_slice(), hl.clone()))
                    .collect()
            };
        let highlights = if remapped_highlights.is_empty() {
            highlights
        } else {
            remapped_highlights.as_slice()
        };
        let (has_img, has_link) = hints.map_or((true, true), |h| (h.has_img, h.has_link));
        let media = if has_img || has_link {
            make_media()
        } else {
            None
        };
        let may_have_any_link = has_img
            || has_link
            || code_links.is_some()
            || md_src.contains("](")
            || md_src.contains('<')
            || md_src.contains("]:");
        let link_opts = MarkdownLinkOpts {
            check_can_open_session: false,
            instant_external: false,
            session: None,
            message: if may_have_any_link {
                make_message().or_else(|| media.as_ref().and_then(|m| m.message.clone()))
            } else {
                None
            },
        };
        let has_fence = hints.map_or_else(
            || md_src.contains("```") || md_src.contains("~~~"),
            |h| h.has_fence,
        ) && wrap::may_have_mermaid_diagram(md_src);
        let role = split_opts.table_key.map(|key| key.role);
        let split = matches!(
            role,
            Some(crate::table_fmt::StreamRole::Prefix | crate::table_fmt::StreamRole::Tail)
        );
        let base = outline::build_markdown_base(outline::MarkdownBaseSpec {
            raw_src_len: raw_src.len(),
            md_src_len: md_src.len(),
            streaming,
            animate,
            rewritten: rewritten.is_some(),
            stream_key,
            edit_state: enhanced.stream_edit_state(),
            split,
            scope: &code_wrap.scope,
        });
        let code_ok = streaming && rewritten.is_none() && !enhanced.is_edited();
        let md = configure_markdown_offset::<S>(
            p,
            base.heading_level_offset(split_opts.heading_level_offset),
            MarkdownExtras {
                style,
                highlights,
                copied,
                tips: shared_tips(chips),
                has_session_refs,
                has_fence,
                code_links,
                code_wrap: code_wrap.bind_stream_slice(code_ok, role, md_src.len()),
                link_opts,
                selectable: true,
            },
            split_opts.code_index_offset,
        );
        let (md, favicons_only) = match media {
            Some(m) if has_img => (crate::images::markdown_pictures::<S>(p, md, m), None),
            Some(m) if has_link => (md, Some(m.store)),
            _ => (md, None),
        };
        outline::finish_markdown_el(p, md, md_src, animate, fade, tentative, favicons_only)
    };
    if hints.is_some_and(|h| !h.has_pipe) {
        build(&crate::table_fmt::EnhancedView::borrowed(raw_src))
    } else {
        crate::table_fmt::with_enhanced_tables(raw_src, streaming, table_key, build)
    }
}

/// Renders plugin-supplied Markdown with configurable `selectable`, highlights, native Mermaid
/// diagrams, and optional `on_link` interception before the host's default link handler.
#[allow(clippy::too_many_arguments)]
pub fn markdown_plugin<S: TimelineHost>(
    p: &Pal,
    src: &str,
    streaming: bool,
    style: MarkdownStyle,
    highlights: &[(&[Range<usize>], rune_kit::Highlight)],
    selectable: bool,
    has_on_link: bool,
    on_link: Option<Rc<dyn Fn(&mut S, &str, &mut Tx)>>,
) -> El {
    let code_wrap = CodeWrap::default();
    let has_fence = (src.contains("```") || src.contains("~~~")) && wrap::may_have_mermaid_diagram(src);
    let base = outline::build_markdown_base(outline::MarkdownBaseSpec {
        raw_src_len: src.len(),
        md_src_len: src.len(),
        streaming,
        animate: false,
        rewritten: false,
        stream_key: None,
        edit_state: crate::table_fmt::StreamEditState::Identity,
        split: false,
        scope: &code_wrap.scope,
    });
    let mut md = configure_markdown_offset::<S>(
        p,
        base,
        MarkdownExtras {
            style,
            highlights,
            copied: crate::copied::empty(),
            tips: empty_tips(),
            has_session_refs: false,
            has_fence,
            code_links: None,
            code_wrap,
            link_opts: MarkdownLinkOpts {
                check_can_open_session: false,
                instant_external: false,
                session: None,
                message: None,
            },
            selectable,
        },
        0,
    );
    if let Some(cb) = on_link {
        md = md
            .on_link_key((has_on_link, selectable))
            .on_link_tx(move |s: &mut S, url: &str, tx: &mut Tx| cb(s, url, tx));
    }
    outline::finish_markdown_el(p, md, src, false, 0.0, None, None)
}

/// `markdown_view` with its body text in `color`, its diagrams at most `width` points wide.
pub fn markdown_tinted<S: TimelineHost>(
    p: &Pal,
    src: &str,
    fade: f32,
    streaming: bool,
    color: Color,
    width: f32,
) -> El {
    markdown_with_highlights::<S>(
        p,
        src,
        fade,
        streaming,
        color,
        width,
        Vec::new(),
        Vec::new(),
        None,
        &[],
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn markdown_with_highlights<S: TimelineHost>(
    p: &Pal,
    src: &str,
    fade: f32,
    streaming: bool,
    color: Color,
    width: f32,
    highlights: Vec<(&[Range<usize>], rune_kit::Highlight)>,
    copied: Vec<String>,
    media: Option<MdMedia>,
    chips: &[(String, String)],
    tentative: Option<rune::Direction>,
    code_links: Option<CodeLinks>,
) -> El {
    markdown_styled::<S>(
        p,
        src,
        fade,
        streaming,
        markdown_style(p, color, width),
        &highlights,
        copied,
        media,
        chips,
        tentative,
        code_links,
    )
}

/// A stopped turn's tail: Desktop's quiet Interrupted, leading the reply footer
/// (`text-part-meta`: 12/18 at 440, tracking 0.05, faint; `message-part.css:608-623`). It rises
/// out of Working's place as Working goes, so the stop reads as the run settling (Kit's).
pub fn interrupted_label(p: &Pal) -> El {
    // The persistent footer slot owns the entire entrance, including rollback.
    row()
        .key("interrupted")
        .h(crate::working::COPY)
        .center_y()
        .transition(rune::Transition::none())
        .child(
            text(opencode_i18n::t!("ui.message.interrupted"))
                .font(TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05))
                .color(p.faint),
        )
}
