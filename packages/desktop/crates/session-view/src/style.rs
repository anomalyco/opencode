//! Timeline-specific Markdown, reasoning disclosure, and stopped-turn helpers.
//!
//! Shared pure UI tokens, typography, layout metrics, Markdown styling, Find marks, and spinners
//! live in [`opencode_ui::style`] and are re-exported here for compatibility.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::{Rc, Weak};

type CodeLinkMap = HashMap<String, Option<String>>;
type CodeLinks = Rc<CodeLinkMap>;
type MdMedia = crate::images::markdown::MdMedia;

use rune::{Color, El, TextStyle, Tx, row, text};
use rune_kit::{Markdown, MarkdownStyle};

use crate::TimelineHost;
use crate::palette::Pal;

pub(crate) mod diff;
mod heading;
mod outline;
mod reasoning;
mod table;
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
#[inline]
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

const CODE_LINKS_CACHE_SLOTS: usize = 16;

struct CodeLinksSlot {
    weak: Weak<CodeLinkMap>,
    hash: u64,
}

struct CodeLinksCache {
    slots: [Option<CodeLinksSlot>; CODE_LINKS_CACHE_SLOTS],
    next: usize,
}

thread_local! {
    static EMPTY_TIPS: Rc<[(String, String)]> = Rc::from([]);
    /// Fixed 16-slot `Weak`-pinned ring caching `code_links_key` hashes by `Rc` allocation
    /// identity. Holding a `Weak` keeps the `RcInner` control block pinned until overwritten (and
    /// blocks in-place `Rc::get_mut`/`Rc::make_mut`), so checking `strong_count() > 0` before
    /// `std::ptr::eq` prevents ABA address reuse.
    static CODE_LINKS_CACHE: RefCell<CodeLinksCache> = const {
        RefCell::new(CodeLinksCache {
            slots: [const { None }; CODE_LINKS_CACHE_SLOTS],
            next: 0,
        })
    };
    static CODE_LINKS_REST_HOOK: Cell<bool> = const { Cell::new(false) };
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
    pub may_have_links: bool,
    pub has_fence: bool, pub has_pipe: bool,
    pub code_links: Option<CodeLinks>,
    pub code_wrap: CodeWrap,
    pub link_opts: MarkdownLinkOpts,
    pub selectable: bool, pub streaming: bool,
    pub diff_index_offset: usize, pub diff_src: &'a str,
}

fn clear_code_links_cache_on_rest() {
    CODE_LINKS_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.slots = [const { None }; CODE_LINKS_CACHE_SLOTS];
                cache.next = 0;
            }
        })
        .ok();
}

fn hash_code_links(links: &CodeLinkMap) -> u64 {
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
    h.finish()
}

fn code_links_key(links: Option<&CodeLinks>) -> Option<u64> {
    let links = links?;
    let ptr = Rc::as_ptr(links);
    if let Some(hit) = CODE_LINKS_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok().and_then(|cache| {
                cache.slots.iter().flatten().find_map(|slot| {
                    (slot.weak.strong_count() > 0 && std::ptr::eq(slot.weak.as_ptr(), ptr))
                        .then_some(slot.hash)
                })
            })
        })
        .ok()
        .flatten()
    {
        return Some(hit);
    }
    let hash = hash_code_links(links);
    CODE_LINKS_REST_HOOK
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_code_links_cache_on_rest);
            }
        })
        .ok();
    CODE_LINKS_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                let entry = Some(CodeLinksSlot { weak: Rc::downgrade(links), hash });
                if let Some(slot) = cache
                    .slots
                    .iter_mut()
                    .find(|slot| slot.as_ref().is_none_or(|s| s.weak.strong_count() == 0))
                {
                    *slot = entry;
                    return;
                }
                let idx = cache.next;
                cache.slots[idx] = entry;
                cache.next = (idx + 1) % CODE_LINKS_CACHE_SLOTS;
            }
        })
        .ok();
    Some(hash)
}

fn unverified_code_link(url: &str, links: Option<&HashMap<String, Option<String>>>) -> bool {
    url.strip_prefix(CODE_LINK)
        .is_some_and(|code| !links.is_some_and(|f| f.contains_key(code)))
}

/// Wires shared timeline Markdown chrome (selection, wide scrolling, code/diagram cards,
/// per-block wrap overrides, session chips, verified inline-code file links, tooltips, and
/// primary/secondary link handlers) onto `md`.
#[inline]
pub(crate) fn configure_markdown<S: TimelineHost>(
    p: &Pal,
    md: Markdown,
    extras: MarkdownExtras<'_>,
) -> Markdown {
    configure_markdown_offset::<S>(p, md, extras, 0)
}

struct MarkdownCoreSpec<'a> {
    copied: &'a [String],
    wrap_scope: &'a Rc<str>,
    overflow_frame: Option<&'a str>,
    wrap_default: bool,
    code_index_offset: usize,
    source_key: Option<u64>,
    selectable: bool,
    streaming: bool,
    code_blocks_ver: u64,
}

#[inline(never)]
fn apply_markdown_core(pal: &Pal, md: Markdown, style: MarkdownStyle, spec: MarkdownCoreSpec<'_>) -> Markdown {
    md.autolink_code(true)
        .style(style)
        .selectable(spec.selectable)
        .scroll_wide(true)
        // Official Markdown sets `overflow-wrap: break-word` (`packages/session-ui/src/components/markdown.css:54`)
        // so long URLs wrap inside the column while `scroll_wide(true)` keeps code and tables scrolling.
        .wrap_anywhere(true)
        .wrap_code(spec.wrap_default)
        .code_frame_key((
            (pal.theme, pal.generation, pal.dark, pal.forced, pal.readable),
            opencode_ui::readability::stamp(),
            opencode_i18n::locale().id(),
            spec.copied,
            spec.wrap_default,
            spec.wrap_scope,
            spec.overflow_frame,
            crate::scroller::device_scale().to_bits(),
            spec.code_index_offset,
            spec.source_key,
            (spec.code_blocks_ver, spec.code_blocks_ver != 0 && spec.streaming),
        ))
}

mod ops {
    use rune::{PointerPress, Tx};
    use crate::TimelineHost;
    use crate::images::menu::MenuAt;

    pub(super) trait MdLinkOps: 'static {
        fn can_open_session(&self) -> bool;
        fn dismiss_chip_preview(&mut self, tx: &mut Tx);
        fn open_session(&mut self, id: &str, tx: &mut Tx);
        fn open_link(&mut self, url: &str, tx: &mut Tx);
        fn session_chip_menu(&mut self, id: &str, press: PointerPress, tx: &mut Tx);
        fn reply_link_menu(&mut self, url: &str, press: PointerPress, tx: &mut Tx) -> bool;
        fn active_session_id(&self) -> Option<&str>;
        fn context_menu(&mut self, at: MenuAt, press: PointerPress, tx: &mut Tx);
    }

    const _: Option<&dyn MdLinkOps> = None;

    impl<S: TimelineHost> MdLinkOps for S {
        fn can_open_session(&self) -> bool { <S as TimelineHost>::can_open_session(self) }
        fn dismiss_chip_preview(&mut self, tx: &mut Tx) { crate::session_chips::preview::dismiss(self, tx); }
        fn open_session(&mut self, id: &str, tx: &mut Tx) { <S as TimelineHost>::open_session(self, id, tx); }
        fn open_link(&mut self, url: &str, tx: &mut Tx) { <S as TimelineHost>::open_link(self, url, tx); }
        fn session_chip_menu(&mut self, id: &str, press: PointerPress, tx: &mut Tx) { <S as TimelineHost>::session_chip_menu(self, id, press, tx); }
        fn reply_link_menu(&mut self, url: &str, press: PointerPress, tx: &mut Tx) -> bool { <S as TimelineHost>::reply_link_menu(self, url, press, tx) }
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn context_menu(&mut self, at: MenuAt, press: PointerPress, tx: &mut Tx) { <S as TimelineHost>::context_menu(self, at, press, tx); }
    }
}

#[inline(never)]
fn on_md_link(
    s: &mut dyn ops::MdLinkOps, url: &str, check_can_open: bool, instant_external: bool,
    code_links: Option<&CodeLinkMap>, tx: &mut Tx,
) {
    use crate::user_parts::{session_of_link, session_of_raw_link};
    match session_of_link(url) {
        Some(_) if tx.button() == rune::PointerButton::Middle => {}
        Some(id) if !check_can_open || s.can_open_session() => {
            s.dismiss_chip_preview(tx);
            s.open_session(id, tx);
        }
        Some(_) => {}
        None if session_of_raw_link(url).is_some() => {}
        None if unverified_code_link(url, code_links) => {}
        None => {
            if instant_external { tx.instant(); }
            s.open_link(url, tx);
        }
    }
}

#[inline(never)]
fn on_md_link_secondary(
    s: &mut dyn ops::MdLinkOps, url: &str, press: rune::PointerPress,
    code_links: Option<&CodeLinkMap>, target: (Option<&str>, Option<&str>), tx: &mut Tx,
) {
    use crate::user_parts::{session_of_link, session_of_raw_link};
    if let Some(id) = session_of_link(url).or_else(|| session_of_raw_link(url)) {
        s.dismiss_chip_preview(tx);
        s.session_chip_menu(id, press, tx);
    } else if (unverified_code_link(url, code_links) || !s.reply_link_menu(url, press, tx))
        && let Some(mid) = target.1
    {
        let at = crate::images::menu::MenuAt {
            session: target.0.map(str::to_owned).or_else(|| s.active_session_id().map(str::to_owned)),
            message: Some(mid.to_owned()),
            image: None,
        };
        s.context_menu(at, press, tx);
    }
}

struct CodeFrameSpec {
    pal: Pal, copied: Rc<[String]>, wrap_default: bool, wrap_scope: Rc<str>,
    overflow_frame: Option<Rc<str>>, code_index_offset: usize, code_source: Option<wrap::CodeSourceRef>, streaming: bool,
}

struct LinkWireSpec {
    check_can_open_session: bool, instant_external: bool, code_links: Option<CodeLinks>,
}

struct SecondaryLinkSpec {
    code_links: Option<CodeLinks>, msg_session: Option<String>, message: Option<Rc<str>>,
}

struct MarkdownWireHooks<'a> {
    code_frame: &'a dyn Fn(Markdown, CodeFrameSpec) -> Markdown,
    on_link: &'a dyn Fn(Markdown, LinkWireSpec) -> Markdown,
    diagram_frame: &'a dyn Fn(Markdown, Pal, Rc<MarkdownStyle>, Rc<str>, usize, bool) -> Markdown,
    diff_frame: Option<&'a dyn Fn(Markdown, Pal, Rc<str>, usize, bool, &str) -> Markdown>,
    table_frame: &'a table::AttachFn,
    code_blocks_ver: u64,
    link_help: outline::LinkHelpFns,
    on_link_secondary: &'a dyn Fn(Markdown, SecondaryLinkSpec) -> Markdown,
    on_link_hover: &'a dyn Fn(Markdown) -> Markdown,
}

#[inline(never)]
fn configure_markdown_inner(
    p: &Pal, md: Markdown, extras: MarkdownExtras<'_>, code_index_offset: usize, hooks: &MarkdownWireHooks<'_>,
) -> Markdown {
    let MarkdownExtras {
        style, highlights, copied, tips, has_session_refs, may_have_links, has_fence, has_pipe,
        code_links, code_wrap, link_opts, selectable, streaming, diff_index_offset, diff_src,
    } = extras;
    let style = style.math_scale(crate::scroller::device_scale());
    let pal = *p;
    let full = has_fence.then(|| wrap::shared_markdown_style(&style));
    let code_key = code_links_key(code_links.as_ref());
    let CodeWrap { default: wrap_default, scope: wrap_scope, overrides: wrap_overrides, overflow_frame, source: code_source, tables } = code_wrap;
    let MarkdownLinkOpts { check_can_open_session, instant_external, session: msg_session, message } = link_opts;
    let source_key = code_source.as_ref().map(wrap::CodeSourceRef::frame_key);
    let cbv = hooks.code_blocks_ver;
    let mut md = apply_markdown_core(&pal, md, style, MarkdownCoreSpec { copied: &copied, wrap_scope: &wrap_scope, overflow_frame: overflow_frame.as_deref(), wrap_default, code_index_offset, source_key, selectable, streaming, code_blocks_ver: cbv });
    if !highlights.is_empty() {
        md = md.highlights(highlights.iter().cloned());
    }
    md = (hooks.code_frame)(md, CodeFrameSpec {
        pal, copied, wrap_default, wrap_scope: Rc::clone(&wrap_scope), overflow_frame, code_index_offset, code_source, streaming,
    })
    .on_link_key((check_can_open_session, instant_external, code_key));
    md = (hooks.on_link)(md, LinkWireSpec {
        check_can_open_session, instant_external, code_links: code_links.as_ref().map(Rc::clone),
    });
    if let Some(full) = full {
        md = (hooks.diagram_frame)(md, pal, full, Rc::clone(&wrap_scope), code_index_offset, streaming).diagram_frame_key((
            pal.theme, pal.generation, pal.dark, pal.forced, pal.readable,
            opencode_ui::readability::stamp(), opencode_i18n::locale().id(), crate::diagram::shown_id(),
            cbv, (cbv != 0).then_some((&wrap_scope, code_index_offset, streaming)),
        ));
    }
    if let Some(diff_frame) = hooks.diff_frame {
        md = diff_frame(md, pal, Rc::clone(&wrap_scope), diff_index_offset, streaming, diff_src);
    }
    if has_pipe && !wrap_scope.is_empty() { md = (hooks.table_frame)(md, &pal, &wrap_scope, tables, streaming); }
    if may_have_links || code_links.is_some() || !tips.is_empty() {
        md = outline::apply_markdown_link_help(md, code_links.as_ref(), code_key, tips, hooks.link_help);
    }
    md = outline::apply_markdown_overrides(md, wrap_overrides, &wrap_scope, wrap_default, code_index_offset, has_session_refs, &pal)
        .on_link_secondary_key((code_key, msg_session.as_deref(), message.as_deref()));
    md = (hooks.on_link_secondary)(md, SecondaryLinkSpec {
        code_links: code_links.as_ref().map(Rc::clone), msg_session, message,
    });
    if hooks.link_help.has_chip_preview && has_session_refs {
        md = (hooks.on_link_hover)(md.on_link_hover_key(()));
    }
    outline::apply_markdown_code_links(md, p, code_links)
}

#[inline]
fn configure_markdown_offset<S: TimelineHost>(
    p: &Pal, md: Markdown, extras: MarkdownExtras<'_>, code_index_offset: usize,
) -> Markdown {
    let diff_hook = |md: Markdown, pal: Pal, scope: Rc<str>, off: usize, streaming: bool, src: &str| {
        diff::attach::<S>(md, pal, scope, off, streaming, src)
    };
    configure_markdown_inner(p, md, extras, code_index_offset, &MarkdownWireHooks {
        code_frame: &|md, c| md.code_frame(move |card, block| {
            wrap::code_card::<S>(&c.pal, card, block, &c.copied, c.wrap_default, &c.wrap_scope, c.overflow_frame.as_deref(), c.code_index_offset, c.code_source.as_ref(), c.streaming)
        }),
        on_link: &|md, l| if l.code_links.is_none() && !l.check_can_open_session && !l.instant_external {
            md.on_link_tx(|s: &mut S, url: &str, tx: &mut Tx| on_md_link(s, url, false, false, None, tx))
        } else {
            md.on_link_tx(move |s: &mut S, url: &str, tx: &mut Tx| {
                on_md_link(s, url, l.check_can_open_session, l.instant_external, l.code_links.as_deref(), tx);
            })
        },
        diagram_frame: &|md, pal, full, scope, off, streaming| md.diagram_frame(move |card, d| crate::diagram::frame_scoped::<S>(&pal, card, d, &full, &scope, off, streaming)),
        diff_frame: if S::has_diff_code_blocks() { Some(&diff_hook as &dyn Fn(Markdown, Pal, Rc<str>, usize, bool, &str) -> Markdown) } else { None },
        table_frame: &table::attach::<S>,
        code_blocks_ver: S::active_code_blocks_version(),
        link_help: outline::LinkHelpFns { has_chip_preview: S::HAS_CHIP_PREVIEW, version: S::reply_link_help_version, lookup: S::reply_link_help },
        on_link_secondary: &|md, l| if l.code_links.is_none() && l.message.is_none() {
            md.on_link_secondary(|s: &mut S, url: &str, press, tx: &mut Tx| on_md_link_secondary(s, url, press, None, (None, None), tx))
        } else {
            md.on_link_secondary(move |s: &mut S, url: &str, press, tx: &mut Tx| {
                on_md_link_secondary(s, url, press, l.code_links.as_deref(), (l.msg_session.as_deref(), l.message.as_deref()), tx);
            })
        },
        on_link_hover: &|md| md.on_link_hover(crate::session_chips::preview::on_link_hover::<S>),
    })
}

/// Pre-scanned content hints from `timeline::row_height::TextScan` used to skip redundant
/// table, session-link, image, favicon, and diagram wiring on replies without those constructs.
#[derive(Clone, Copy, Default)]
pub(crate) struct MarkdownHints {
    pub(crate) has_pipe: bool,
    pub(crate) has_img: bool,
    pub(crate) has_link: bool,
    pub(crate) has_ses_raw: bool,
    pub(crate) has_fence: bool,
    pub(crate) has_mermaid: bool,
}

/// Like [`markdown_styled`], with explicit code-block wrapping preference and per-block overrides.
#[inline]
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

pub(crate) use self::outline::{reply_heading_offset, reply_heading_offset_split, reply_heading_offset_split_keyed};

/// Split-render options threaded from `timeline::stream_prefix` into [`markdown_styled_wrap_split`].
#[derive(Clone, Copy)]
pub(crate) struct SplitMarkdownOpts {
    pub(crate) table_key: Option<crate::table_fmt::TableCacheKey>,
    pub(crate) code_index_offset: usize, pub(crate) diff_index_offset: usize,
    pub(crate) heading_level_offset: u8,
    pub(crate) windowed: bool, pub(crate) reply_streaming: bool,
}

/// Whether a timeline Markdown block inside a vertical scrollport may window `> 32` blocks/rows.
#[inline]
pub(crate) fn allow_windowed_markdown(screen_reader: bool) -> bool {
    !(cfg!(not(target_arch = "wasm32")) && screen_reader) && !crate::timeline::EAGER_ROWS.get()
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

#[inline]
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
        SplitMarkdownOpts {
            table_key,
            code_index_offset: 0, diff_index_offset: 0,
            heading_level_offset,
            windowed: false, reply_streaming: streaming,
        },
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn markdown_styled_wrap_split<S: TimelineHost>(
    p: &Pal, src: &str, fade: f32, streaming: bool, animate: bool, style: MarkdownStyle,
    highlights: &[(&[Range<usize>], rune_kit::Highlight)], copied: Rc<[String]>,
    make_message: impl FnOnce() -> Option<Rc<str>>, make_media: impl FnOnce() -> Option<MdMedia>,
    chips: &[(String, String)], tentative: Option<rune::Direction>, code_links: Option<CodeLinks>,
    code_wrap: CodeWrap, hints: Option<MarkdownHints>,
    stream_key: Option<rune_kit::markdown::StreamSourceKey>, split_opts: SplitMarkdownOpts,
) -> El {
    let mut make_message = Some(make_message);
    let mut make_media = Some(make_media);
    outline::markdown_styled_wrap_split_inner(p, outline::WrapSplitArgs {
        src, rewritten: S::rewrite_markdown(src), fade, streaming, animate, style, highlights,
        copied,
        make_message: &mut || make_message.take().and_then(|f| f()),
        make_media: &mut || make_media.take().and_then(|f| f()),
        chips, tentative, code_links, code_wrap, hints, stream_key, split_opts,
        configure: &configure_markdown_offset::<S>,
        pictures: &crate::images::markdown_pictures::<S>,
    })
}

struct PluginMarkdownArgs<'a> {
    src: &'a str,
    streaming: bool,
    style: MarkdownStyle,
    highlights: &'a [(&'a [Range<usize>], rune_kit::Highlight)],
    selectable: bool,
}

#[inline(never)]
fn markdown_plugin_inner(
    p: &Pal,
    a: PluginMarkdownArgs<'_>,
    configure: fn(&Pal, Markdown, MarkdownExtras<'_>, usize) -> Markdown,
    wire_on_link: &mut dyn FnMut(Markdown) -> Markdown,
) -> El {
    let code_wrap = CodeWrap::default();
    let has_fence =
        (a.src.contains("```") || a.src.contains("~~~")) && wrap::may_have_mermaid_diagram(a.src);
    let base = outline::build_markdown_base(outline::MarkdownBaseSpec {
        raw_src_len: a.src.len(),
        md_src_len: a.src.len(),
        streaming: a.streaming,
        animate: false,
        rewritten: false,
        stream_key: None,
        edit_state: crate::table_fmt::StreamEditState::Identity,
        split: false,
        prefix: false,
        windowed: false,
        scope: &code_wrap.scope,
    });
    let md = configure(
        p,
        base,
        MarkdownExtras {
            style: a.style,
            highlights: a.highlights,
            copied: crate::copied::empty(),
            tips: empty_tips(),
            has_session_refs: false,
            may_have_links: true,
            has_fence, has_pipe: false,
            code_links: None,
            code_wrap,
            link_opts: MarkdownLinkOpts {
                check_can_open_session: false,
                instant_external: false,
                session: None,
                message: None,
            },
            selectable: a.selectable, streaming: a.streaming, diff_index_offset: 0, diff_src: a.src,
        },
        0,
    );
    let md = wire_on_link(md);
    // `finish_markdown_el` clears `selection_group` for timeline callers; plugin markdown (`/btw`)
    // sits outside `timeline/chrome.rs`'s group, so give it its own or a drag stops at one block.
    outline::finish_markdown_el(p, md, a.src, false, 0.0, None, None).selection_group(a.selectable)
}

/// Renders plugin-supplied Markdown with configurable `selectable`, highlights, native Mermaid
/// diagrams, and optional `on_link` interception before the host's default link handler.
#[inline]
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
    let mut on_link = on_link;
    markdown_plugin_inner(
        p,
        PluginMarkdownArgs { src, streaming, style, highlights, selectable },
        configure_markdown_offset::<S>,
        &mut |md| match on_link.take() {
            Some(cb) => md
                .on_link_key((has_on_link, selectable))
                .on_link_tx(move |s: &mut S, url: &str, tx: &mut Tx| cb(s, url, tx)),
            None => md,
        },
    )
}

/// `markdown_view` with its body text in `color`, its diagrams at most `width` points wide.
#[inline]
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

#[inline]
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
