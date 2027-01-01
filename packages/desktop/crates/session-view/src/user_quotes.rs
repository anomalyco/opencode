//! A sent prompt's quotes and comments inline in its bubble, after its words
//! (`packages/session-ui/src/message/user-message-quotes.tsx`, `message-part.css`'s
//! `user-message-quotes`; opencode#65897): each quote behind a bar, at most three lines until a
//! press opens it, with its comment under it; a file or a note as one line behind the bar.
//! Desktop ships this to local and dev builds first (`inline-quotes.ts`); the others keep the
//! comment cards (`user_parts::quotes_on_message`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{FileComment, NoteComment, PromptComment, Quote};
use opencode_ui::metrics_cache::StampCache;
use opencode_ui::virtual_key::{format_u64, with_prefixed_key, with_stack_key_parts, with_u64_key};
use rune::{Color, ColorSpan, El, col, el, icon, row, text};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{bubble_font, readable};

/// `-webkit-line-clamp: 3`.
const CLAMP: usize = 3;

/// A source's icon before the quoted words and the room after it (`message-part.css:2058-2068`:
/// a 14 px glyph, `margin-inline-end: 6px`).
const ICON: f32 = 14.0;
const ICON_GAP: f32 = 6.0;

/// The bar and the room after it (`border-inline-start: 2px`, `padding-inline-start: 8px`).
const BAR: f32 = 2.0;
const BAR_GAP: f32 = 8.0;

const QUOTE_BRACKET_KEPT: usize = 256;
type TextDigest = (u64, u64, usize);
type QuoteBracketKey = (TextDigest, bool, [u32; 3], u16, u64, bool);
type QuoteBracket = (u8, Option<f32>, Option<f32>);
type QuoteBracketCache = StampCache<QuoteBracketKey, QuoteBracket, QUOTE_BRACKET_KEPT>;

const LINES_CAP: usize = 512;
type QuoteLinesKey = (TextDigest, bool, u32, u64, bool);
type QuoteLinesCache = StampCache<QuoteLinesKey, usize, LINES_CAP>;

thread_local! {
    static QUOTE_BRACKETS: QuoteBracketCache = const { StampCache::new() };
    /// How many lines a quote lays out to, by its text and the width it wraps at.
    static LINES: QuoteLinesCache = const { StampCache::new() };
}

fn clear_quote_brackets_on_rest() { QUOTE_BRACKETS.try_with(StampCache::clear).ok(); }
fn clear_quote_lines_on_rest() { LINES.try_with(StampCache::clear).ok(); }

pub(crate) fn cache_bytes() -> usize {
    QUOTE_BRACKETS.try_with(|c| c.estimated_bytes(|_| 0)).unwrap_or(0)
        .saturating_add(LINES.try_with(|c| c.estimated_bytes(|_| 0)).unwrap_or(0))
}

#[derive(Clone, Copy)]
struct QuoteCtx<'a> { frame: Option<&'static str>, primary: bool, session: &'a str, id: &'a str, pending: bool }

fn f32_bits(v: f32) -> u32 {
    if v.is_nan() { f32::NAN.to_bits() } else if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

fn color_bits(c: Color) -> [u32; 4] { [f32_bits(c.r), f32_bits(c.g), f32_bits(c.b), f32_bits(c.a)] }

fn text_digest(text: &str, font: rune::TextStyle) -> TextDigest {
    let hash_with = |tag: u8| { let mut h = DefaultHasher::new(); (tag, text, font).hash(&mut h); h.finish() };
    (hash_with(0), hash_with(1), text.len())
}

fn quote_geom() -> ([u32; 3], bool) {
    let (cw, sides, max) = (crate::style::content_w(), crate::style::sides(), crate::style::bubble_max());
    ([f32_bits(cw), f32_bits(sides), f32_bits(max)], cw.is_finite() && sides.is_finite() && max.is_finite())
}

fn quote_w(viewport: f32) -> f32 {
    crate::fold::text_width(viewport, false) - BAR - BAR_GAP
}

fn line_tier(lines: usize) -> u8 {
    if lines > CLAMP { 2 } else if lines > 1 { 1 } else { 0 }
}

fn search_crossing(text: &str, icon: bool, font: rune::TextStyle, mut lo: f32, mut hi: f32, max_lines: usize) -> (f32, bool) {
    let mut ok = true;
    for _ in 0..10 {
        if hi - lo <= 1.0 {
            break;
        }
        let mid = 0.5 * (lo + hi);
        let (lines, step_ok) = laid_out_lines(text, quote_w(mid), icon, font);
        ok &= step_ok;
        if lines > max_lines {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (hi, ok)
}

mod ops {
    use rune::{El, Tx};

    use crate::TimelineHost;

    pub(super) trait QuotesOps: 'static {
        fn host_type(&self) -> std::any::TypeId;
        fn timeline_frame(&self) -> Option<&'static str>;
        fn is_primary_session(&self, session: &str) -> bool;
        fn is_settled_software(&self) -> bool;
        fn quotes_disclosure_stamp(&self, id: &str) -> u64;
        fn is_shutting(&self, key: &str) -> bool;
        fn is_expanded(&self, key: &str) -> bool;
        fn bind_fold(&self, button: El, key: String, row_key: String) -> El;
    }

    const _: Option<&dyn QuotesOps> = None;

    impl<S: TimelineHost> QuotesOps for S {
        fn host_type(&self) -> std::any::TypeId { std::any::TypeId::of::<S>() }
        fn timeline_frame(&self) -> Option<&'static str> { <S as TimelineHost>::timeline_frame(self) }
        fn is_primary_session(&self, session: &str) -> bool { crate::genui::is_primary_session(self, Some(session)) }
        fn is_settled_software(&self) -> bool { <S as TimelineHost>::is_settled_software(self) }
        fn quotes_disclosure_stamp(&self, id: &str) -> u64 { <S as TimelineHost>::expanded(self).stamp_parts("quote-open:", id, ":") }
        fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
        fn is_expanded(&self, key: &str) -> bool { <S as TimelineHost>::expanded(self).contains(key) }
        fn bind_fold(&self, button: El, key: String, row_key: String) -> El {
            button.on_press(move |s: &mut S, tx: &mut Tx| {
                if crate::disclosure::press_fold(s, tx, &key, &row_key, &row_key, 0.0) {
                    // Opening at the timeline's end holds the prompt's top, so the quote grows
                    // below the line the reader pressed.
                    crate::disclosure::anchor_grow(s, tx, true, &row_key, &row_key);
                }
            })
        }
    }
}

/// Resolves a quote's line tier (`0`: `<= 1` line, `1`: `2..=3` lines, `2`: `> 3` lines) via a
/// cached threshold predicate inside `memo::layout_with` so pane-resize drags trigger at most the
/// 1-2 exact crossing pixels instead of rebuilding every 1 px.
#[inline(never)]
fn quote_tier(ctx: &QuoteCtx<'_>, quoted: &str, icon: bool, font: rune::TextStyle) -> u8 {
    let def = crate::fold::default_viewport();
    let (geom, geom_ok) = quote_geom();
    let (epoch, sys_fonts) = (rune::text::font_epoch(), rune::text::system_fonts_enabled());
    let key = (text_digest(quoted, font), icon, geom, opencode_ui::readability::stamp(), epoch, sys_fonts);
    let compute = || {
        let (l_def, mut ok) = laid_out_lines(quoted, quote_w(def), icon, font);
        let t_def = line_tier(l_def);
        let lo = 48.0f32.min(def);
        let (l_lo, lo_ok) = laid_out_lines(quoted, quote_w(lo), icon, font);
        ok &= lo_ok;
        let t_lo = line_tier(l_lo);
        let bracket = if t_def == t_lo {
            (t_def, None, None)
        } else {
            let clamp_hi = (t_lo == 2 && t_def < 2).then(|| search_crossing(quoted, icon, font, lo, def, CLAMP));
            let single_hi = (t_lo >= 1 && t_def == 0).then(|| search_crossing(quoted, icon, font, lo, def, 1));
            ok &= clamp_hi.is_none_or(|(_, s)| s) && single_hi.is_none_or(|(_, s)| s);
            (t_def, clamp_hi.map(|(h, _)| h), single_hi.map(|(h, _)| h))
        };
        let stable = rune::text::font_epoch() == epoch && rune::text::system_fonts_enabled() == sys_fonts;
        (bracket, geom_ok && def.is_finite() && ok && stable)
    };
    let (t_def, clamp_hi, single_hi) = match QUOTE_BRACKETS
        .try_with(|cache| cache.get_or_measure(key, clear_quote_brackets_on_rest, || Some(compute())))
    {
        Ok(Some(bracket)) => bracket,
        _ => compute().0,
    };
    if clamp_hi.is_none() && single_hi.is_none() {
        return t_def;
    }
    let pred = move |r: [f32; 4]| {
        let vp = r[2].clamp(0.0, def);
        if clamp_hi.is_some_and(|hi| vp < hi) { 2 } else if single_hi.is_some_and(|hi| vp < hi) { 1 } else { t_def }
    };
    if !ctx.primary {
        return with_prefixed_key("scroll-", ctx.session, |key| rune::memo::layout_with(key, pred))
            .unwrap_or(t_def);
    }
    rune::memo::layout_with("timeline-area", pred)
        .or_else(|| match ctx.frame {
            Some(frame) => rune::memo::layout_with(frame, pred),
            None => with_prefixed_key("scroll-", ctx.session, |key| rune::memo::layout_with(key, pred)),
        })
        .unwrap_or(t_def)
}

fn hash_comments(comments: &[PromptComment], h: &mut DefaultHasher) {
    comments.len().hash(h);
    for c in comments {
        match c {
            PromptComment::Quote(q) => (0u8, q.text.as_str(), q.source_icon(), q.source_label(), q.comment()).hash(h),
            PromptComment::File(f) => (1u8, f.path.as_str(), f.lines, f.comment.as_str()).hash(h),
            PromptComment::Note(n) => (2u8, n.icon.as_deref(), n.title.as_deref(), n.label.as_str(), n.comment.as_str(), n.origin.as_str(), n.subtitle.as_deref()).hash(h),
        }
    }
}

fn quotes_version(s: &dyn ops::QuotesOps, p: &Pal, ctx: &QuoteCtx<'_>, stamp: (u64, u64), comments: &[PromptComment]) -> u64 {
    let mut h = DefaultHasher::new();
    let (geom, _) = quote_geom();
    (s.host_type(), ctx.frame, ctx.session, ctx.id, ctx.pending, s.quotes_disclosure_stamp(ctx.id)).hash(&mut h);
    (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp(), bubble_font(p.dark), crate::themes::raised_contrast(), rune::theme::blends_srgb()).hash(&mut h);
    [p.text, p.muted, p.faint, p.accent, p.icon_muted, p.border, p.q.border_strong, p.timeline_selection].map(color_bits).hash(&mut h);
    (
        stamp, rune::text::font_epoch(), rune::text::system_fonts_enabled(), geom,
        f32_bits(crate::scroller::device_scale()), crate::style::settled_software(), s.is_settled_software(),
        opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision(), opencode_i18n::direction() as u8,
        rune_theme_opencode::file_icons::has_registered_pack(),
    ).hash(&mut h);
    hash_comments(comments, &mut h);
    h.finish()
}

fn build_quotes(s: &dyn ops::QuotesOps, p: &Pal, ctx: &QuoteCtx<'_>, comments: &[PromptComment]) -> El {
    let mut out = col().gap(8.0).min_w(0.0);
    for (i, c) in comments.iter().enumerate() {
        let (quoted, comment) = match c {
            PromptComment::Quote(q) => (quote(s, p, ctx, i, q), q.comment()),
            PromptComment::File(f) => (Some(behind_bar(p, ctx.pending, file(p, f), true)), Some(f.comment.as_str())),
            PromptComment::Note(n) if crate::user_parts::is_app_note(n) => (Some(app_provenance(p, ctx.pending, n)), None),
            PromptComment::Note(n) => (Some(behind_bar(p, ctx.pending, note(p, n), true)), Some(n.comment.as_str())),
        };
        let comment = comment.map(str::trim).filter(|c| !c.is_empty()).map(|c| remark(p, ctx.pending, c));
        out = out.child(with_u64_key("quote-", i as u64, |k| col().key(k)).gap(4.0).min_w(0.0).children(quoted).children(comment));
    }
    out
}

#[inline(never)]
fn view_inner(s: &dyn ops::QuotesOps, p: &Pal, session: &str, id: &str, pending: bool) -> Option<El> {
    let comments = opencode_kit::model::user_comments(id);
    if comments.is_empty() {
        return None;
    }
    let primary = s.is_primary_session(session);
    let ctx = QuoteCtx { frame: primary.then(|| s.timeline_frame()).flatten(), primary, session, id, pending };
    let Some(stamp) = rune::text::metrics_stamp() else {
        return Some(with_prefixed_key("quotes-", id, |k| build_quotes(s, p, &ctx, &comments).key(k)));
    };
    let ver = quotes_version(s, p, &ctx, stamp, &comments);
    // `build_quotes` returns an unkeyed root so `rune::memo` sets `"quotes-{id}"` directly without
    // debug `memo_key_replaced` warnings; `quote_tier`'s `layout_with` reads track width crossings.
    Some(with_prefixed_key("quotes-", id, |k| rune::memo(k, ver, || build_quotes(s, p, &ctx, &comments))))
}

/// Prompt `id`'s quotes and comments as the bubble holds them, when it has any. `pending`: a
/// steer the server hasn't delivered, which reads fainter.
#[inline]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, pending: bool) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        view_inner(s, p, session, id, pending)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        crate::fold::split_bridge::user_quotes_view(s, p, session, id, pending)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn view_split_impl<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    pending: bool,
) -> Option<El> {
    view_inner(s, p, session, id, pending)
}

/// `user-message-quote`: `inner` behind the 2 pt `border-strong` bar (`border-base` while pending).
/// A quote of one line (`single`) has its bar run 1 past the line (`[data-single-line]`:
/// `padding-bottom: 1px`, opencode#66149): Inter centres capitals on the line, so lowercase
/// reads about 1 low against the bar, and this puts the text half a point above the bar's
/// middle, between the two. A wrapped quote sits evenly between the bar's ends already.
fn behind_bar(p: &Pal, pending: bool, inner: El, single: bool) -> El {
    let bar = el().key("bar").w(BAR).self_stretch().fill(if pending { p.border } else { p.q.border_strong });
    let inner = if single { el().key("line").min_w(0.0).shrink().pb(1.0).child(inner) } else { inner };
    row().key("quote").gap(BAR_GAP).min_w(0.0).child(bar).child(inner)
}

/// `user-message-quote-text`: the quoted words, muted, clamped to three lines until a press
/// opens them; only a quote that runs past the clamp is a button. Blank lines around a selection
/// carry nothing, and a quote of only whitespace shows just its comment.
fn quote(s: &dyn ops::QuotesOps, p: &Pal, ctx: &QuoteCtx<'_>, i: usize, q: &Quote) -> Option<El> {
    let quoted = q.text.trim();
    if quoted.is_empty() {
        return None;
    }
    let mut idx_buf = [0u8; 20];
    let idx = format_u64(i as u64, &mut idx_buf);
    // Shutting, the words clamp at once: the row's height drops on the press frame so its fold
    // spring starts then, and the words stay painted under the row's clip.
    let (shutting, open) = with_stack_key_parts(&["quote-open:", ctx.id, ":", idx], |key| {
        (s.is_shutting(key), s.is_expanded(key))
    });
    // A source's icon leads the quote, inline, so wrapped lines return to the bar
    // (`user-message-quotes.tsx:76`, `message-part.css:2058` `user-message-quote-icon`: 14 px in
    // icon-muted, 6 before the words). The clamp counts the lines with the icon's room taken.
    let glyph = crate::user_parts::source_glyph(q);
    let font = bubble_font(p.dark);
    let tier = quote_tier(ctx, quoted, glyph.is_some(), font);
    // Shutting, it stays a button under the pointer so a press mid-fold springs it back open.
    let expandable = open || shutting || tier >= 2;
    let built = quote_inner(p, quoted, q, glyph, font, ctx.pending, open, tier, expandable);
    if !expandable {
        return Some(built);
    }
    let key = ["quote-open:", ctx.id, ":", idx].concat();
    let row_key = ["u-", ctx.id].concat();
    let button = s.bind_fold(built, key, row_key);
    Some(behind_bar(p, ctx.pending, button, !open && tier == 0))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn quote_inner(
    p: &Pal,
    quoted: &str,
    q: &Quote,
    glyph: Option<&'static rune::Icon>,
    font: rune::TextStyle,
    pending: bool,
    open: bool,
    tier: u8,
    expandable: bool,
) -> El {
    let ink = if pending { p.faint } else { p.muted };
    let mut words = text(quoted).key("text").font(font).color(ink).wrap_anywhere();
    if let Some(glyph) = glyph {
        // The icon carries its source's name, for assistive technology and as its tooltip
        // (`user-message-quotes.tsx:76`: `title` and `aria-label` on the icon, `role="img"`).
        let mut mark = rune::InlineIcon::glyph(glyph).size(ICON).gap(ICON_GAP).color(p.icon_muted);
        if let Some(name) = q.source_label() {
            mark = mark.label(name).help(name);
        }
        words = words.inline_icon(0, mark);
    }
    let mut words = readable(p, words).dir_by_paragraph().shrink().min_w(0.0);
    if !open {
        words = words.max_lines(CLAMP);
    }
    if !expandable {
        return behind_bar(p, pending, words, tier == 0);
    }
    // `[data-expandable]:hover, :focus-visible`: the words take the base ink.
    col()
        .key("quote-text")
        .role("button")
        .label(quoted.to_owned())
        .expanded(open)
        .focusable(true)
        .shrink()
        .min_w(0.0)
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .hover_group_focus()
        .instant_changes()
        .child(words.group_color(p.text))
}

/// How many lines the quote `text` lays out to at `width`. Laid out, not `fold::lines`: that
/// answers its hard line breaks alone for a text too short to pass the prompt's twelve-line
/// fold, and a quote of four wrapped lines is one such. The answer is kept by text and width,
/// so a row built again (a streaming turn builds its rows each commit) lays nothing out: only
/// a new quote or a new width does, once. A quote past the clamp by its line breaks alone is
/// never laid out. With `icon`, a source's icon leads the first line: the text is laid out behind
/// no-break spaces as wide as the icon and its gap (rounded up to a whole space), which stay
/// with the first word as the icon does.
fn laid_out_lines(text: &str, width: f32, icon: bool, font: rune::TextStyle) -> (usize, bool) {
    let hard = text.split('\n').count();
    if hard > CLAMP {
        return (hard, true);
    }
    let lead = if icon { ICON + ICON_GAP + 8.0 } else { 0.0 };
    if hard == 1 && text.bytes().all(|b| (0x20..0x7f).contains(&b)) && (text.len() as f32) * 16.0 + lead <= width {
        return (1, width.is_finite());
    }
    let (epoch, sys_fonts) = (rune::text::font_epoch(), rune::text::system_fonts_enabled());
    let key = (text_digest(text, font), icon, f32_bits(width.max(1.0)), epoch, sys_fonts);
    match LINES.try_with(|kept| {
        let mut measured_ok = true;
        let lines = kept.get_or_measure(key, clear_quote_lines_on_rest, || {
            let (lines, ok) = measure_lines(text, width, icon, font, hard);
            measured_ok = ok;
            let stable = rune::text::font_epoch() == epoch && rune::text::system_fonts_enabled() == sys_fonts;
            Some((lines, ok && stable))
        });
        lines.map(|n| (n, measured_ok))
    }) {
        Ok(Some(res)) => res,
        _ => measure_lines(text, width, icon, font, hard),
    }
}

fn measure_lines(text: &str, width: f32, icon: bool, font: rune::TextStyle, hard: usize) -> (usize, bool) {
    let mut ok = width.is_finite();
    let led;
    let text = if icon {
        let raw_space = rune::text::measure("\u{a0}", &[], font, None).0;
        ok &= raw_space.is_finite();
        let space = raw_space.max(1.0);
        let count = ((ICON + ICON_GAP) / space).ceil() as usize;
        let mut buf = String::with_capacity(count.saturating_mul("\u{a0}".len()).saturating_add(text.len()));
        buf.extend(std::iter::repeat_n('\u{a0}', count));
        buf.push_str(text);
        led = buf;
        led.as_str()
    } else {
        text
    };
    let (_, height) = rune::text::measure_with(text, &[], font, Some(width.max(1.0)), rune::text::RichLayoutOptions::new().wrap_anywhere());
    let line_px = font.line_px();
    ok &= height.is_finite() && line_px.is_finite() && line_px > 0.0;
    (hard.max((height / line_px).round() as usize), ok)
}

/// `user-message-quote-reference` for a file: its icon, then its name and lines (`:118-124`,
/// `:42`, nothing for a whole file), left to right.
fn file(p: &Pal, f: &FileComment) -> El {
    let lines = f.lines_label();
    let name = crate::user_parts::filename_truncated(&f.path, 40);
    let pre_shortened = name != f.path;
    let (label, full) = if pre_shortened {
        let label = if lines.is_empty() {
            text(name)
        } else {
            rune::el::text_fmt(format_args!("{name}{lines}"))
        };
        let full = if lines.is_empty() {
            f.path.clone()
        } else {
            [f.path.as_str(), lines.as_str()].concat()
        };
        (label, full)
    } else {
        let full = if lines.is_empty() {
            name
        } else {
            [f.path.as_str(), lines.as_str()].concat()
        };
        let label = text(full.as_str());
        (label, full)
    };
    let label = label
        .font(bubble_font(p.dark))
        .color(p.muted)
        .dir(rune::Direction::Ltr)
        .truncate()
        .shrink()
        .min_w(0.0);
    let label = if pre_shortened { label.help(full) } else { label.help_when_truncated(full) }.help_above();
    row()
        .key("reference")
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(icon(rune_theme_opencode::file_icons::file(&f.path), 14.0))
        .child(label)
}

/// `user-message-quote-reference` for a note (`user-message-quotes.tsx:96-101`, `opencode#67505`):
/// its icon and its title (selector) or fallback label, without repeating its subtitle.
fn note(p: &Pal, n: &NoteComment) -> El {
    let glyph = match n.icon.as_deref() {
        Some("select-element") => &rune_theme_opencode::icons::SELECT_ELEMENT,
        _ => &rune_theme_opencode::icons::GLOBE,
    };
    let title = n.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(&n.label);
    row()
        .key("reference")
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(icon(glyph, 14.0).color(p.muted))
        .child(
            text(title)
                .font(bubble_font(p.dark))
                .color(p.muted)
                .dir(rune::Direction::Ltr)
                .truncate()
                .help_when_truncated(title.to_owned())
                .help_above()
                .shrink()
                .min_w(0.0),
        )
}

/// An MCP app's note: where the message came from and the context it carried, as one quiet
/// line under the words rather than a quoted passage.
fn app_provenance(p: &Pal, pending: bool, n: &NoteComment) -> El {
    let (source, detail) = crate::user_parts::app_note_parts(n);
    let ink = if pending { p.faint } else { p.muted };
    let line = match detail {
        Some(d) => format!("{source} · {d}"),
        None => source.to_owned(),
    };
    let font = rune::TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05);
    let words = text(line.as_str())
        .font(font)
        .color(ink)
        .spans(vec![rune::Span::new(0, source.len()).weight(530.0)])
        .dir(rune::Direction::Auto)
        .truncate()
        .help_when_truncated(line.clone())
        .help_above()
        .shrink()
        .min_w(0.0);
    row()
        .key("provenance")
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(icon(&rune_theme_opencode::icons::CUBE, 13.0).color(if pending { p.icon_faint } else { p.icon_muted }).shrink_by(0.0))
        .child(words)
}
/// `user-message-quote-comment`: the comment in the bubble's ink, its `@path` mentions (which
/// travel with the prompt as attached files) in the accent (`[data-highlight="file"]`).
fn remark(p: &Pal, pending: bool, comment: &str) -> El {
    let mut spans = Vec::new();
    let mut at = 0;
    for word in comment.split_inclusive(char::is_whitespace) {
        let bare = word.trim_end();
        if let Some(i) = bare.find('@').filter(|&i| bare.len() > i + 1)
            && let (Ok(start), Ok(end)) = (u32::try_from(at + i), u32::try_from(at + bare.len()))
        {
            spans.push(ColorSpan::new(start, end, p.accent));
        }
        at += word.len();
    }
    let body = text(comment).key("comment").font(bubble_font(p.dark)).color(if pending { p.muted } else { p.text }).wrap_anywhere();
    let body = if spans.is_empty() { body } else { body.color_spans_shared(Rc::from(spans)) };
    readable(p, body).dir_by_paragraph()
}
