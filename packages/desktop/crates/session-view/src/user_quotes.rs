//! A sent prompt's quotes and comments inline in its bubble, after its words
//! (`packages/session-ui/src/message/user-message-quotes.tsx`, `message-part.css`'s
//! `user-message-quotes`; opencode#65897): each quote behind a bar, at most three lines until a
//! press opens it, with its comment under it; a file or a note as one line behind the bar.
//! Desktop ships this to local and dev builds first (`inline-quotes.ts`); the others keep the
//! comment cards (`user_parts::quotes_on_message`).

use opencode_kit::model::{FileComment, NoteComment, PromptComment, Quote};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Span, col, el, icon, rich, row, text};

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

fn open_key(id: &str, i: usize) -> String {
    format!("quote-open:{id}:{i}")
}

const QUOTE_BRACKET_KEPT: usize = 256;
type QuoteBracketKey = (u64, usize, bool, [u32; 3], u16, u64);
type QuoteBracket = (u8, Option<f32>, Option<f32>);
type QuoteBracketCache = crate::timeline::lru::SessionLru<QuoteBracketKey, QuoteBracket, QUOTE_BRACKET_KEPT>;

const LINES_CAP: usize = 512;
type QuoteLinesCache = crate::timeline::lru::SessionLru<(u64, u32), usize, LINES_CAP>;

thread_local! {
    static QUOTE_BRACKETS: std::cell::RefCell<QuoteBracketCache> =
        std::cell::RefCell::new(crate::timeline::lru::SessionLru::new());
    /// How many lines a quote lays out to, by its text and the width it wraps at.
    static LINES: std::cell::RefCell<QuoteLinesCache> =
        std::cell::RefCell::new(crate::timeline::lru::SessionLru::new());
    static REST_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn rest_quote_caches() {
    QUOTE_BRACKETS.with_borrow_mut(|cache| *cache = crate::timeline::lru::SessionLru::new());
    LINES.with_borrow_mut(|cache| *cache = crate::timeline::lru::SessionLru::new());
}

fn ensure_rest_hook() {
    REST_REGISTERED.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_quote_caches);
        }
    });
}

fn quote_w(viewport: f32) -> f32 {
    crate::fold::text_width(viewport, false) - BAR - BAR_GAP
}

fn line_tier(lines: usize) -> u8 {
    if lines > CLAMP { 2 } else if lines > 1 { 1 } else { 0 }
}

fn search_crossing(text: &str, icon: bool, font: rune::TextStyle, mut lo: f32, mut hi: f32, max_lines: usize) -> f32 {
    for _ in 0..10 {
        if hi - lo <= 1.0 {
            break;
        }
        let mid = 0.5 * (lo + hi);
        if laid_out_lines(text, quote_w(mid), icon, font) > max_lines {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi
}

mod ops {
    use rune::{El, Tx};

    use crate::TimelineHost;

    pub(super) trait QuotesOps: 'static {
        fn timeline_frame(&self) -> Option<&'static str>;
        fn is_shutting(&self, key: &str) -> bool;
        fn is_expanded(&self, key: &str) -> bool;
        fn bind_fold(&self, button: El, key: String, row_key: String) -> El;
    }

    const _: Option<&dyn QuotesOps> = None;

    impl<S: TimelineHost> QuotesOps for S {
        fn timeline_frame(&self) -> Option<&'static str> { <S as TimelineHost>::timeline_frame(self) }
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
fn quote_tier(s: &dyn ops::QuotesOps, session: &str, quoted: &str, icon: bool, font: rune::TextStyle) -> u8 {
    use std::hash::{Hash, Hasher};
    let def = crate::fold::default_viewport();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    quoted.hash(&mut h);
    font.hash(&mut h);
    let geom = [
        crate::style::content_w().to_bits(),
        crate::style::sides().to_bits(),
        crate::style::bubble_max().to_bits(),
    ];
    let key = (h.finish(), quoted.len(), icon, geom, opencode_ui::readability::stamp(), rune::text::font_epoch());
    ensure_rest_hook();
    let (t_def, clamp_hi, single_hi) = QUOTE_BRACKETS.with_borrow_mut(|cache| {
        *cache
            .get_or_insert_with(key, || {
                let t_def = line_tier(laid_out_lines(quoted, quote_w(def), icon, font));
                let lo = 48.0f32.min(def);
                let t_lo = line_tier(laid_out_lines(quoted, quote_w(lo), icon, font));
                if t_def == t_lo {
                    return (t_def, None, None);
                }
                let clamp_hi = (t_lo == 2 && t_def < 2).then(|| search_crossing(quoted, icon, font, lo, def, CLAMP));
                let single_hi = (t_lo >= 1 && t_def == 0).then(|| search_crossing(quoted, icon, font, lo, def, 1));
                (t_def, clamp_hi, single_hi)
            })
            .0
    });
    if clamp_hi.is_none() && single_hi.is_none() {
        return t_def;
    }
    let pred = move |r: [f32; 4]| {
        let vp = r[2].clamp(0.0, def);
        if clamp_hi.is_some_and(|hi| vp < hi) {
            2
        } else if single_hi.is_some_and(|hi| vp < hi) {
            1
        } else {
            t_def
        }
    };
    rune::memo::layout_with("timeline-area", pred)
        .or_else(|| match s.timeline_frame() {
            Some(frame) => rune::memo::layout_with(frame, pred),
            None => with_prefixed_key("scroll-", session, |key| rune::memo::layout_with(key, pred)),
        })
        .unwrap_or(t_def)
}

#[inline(never)]
fn view_inner(s: &dyn ops::QuotesOps, p: &Pal, session: &str, id: &str, pending: bool) -> Option<El> {
    let comments = opencode_kit::model::user_comments(id);
    if comments.is_empty() {
        return None;
    }
    let mut out = col().key("quotes").gap(8.0).min_w(0.0);
    for (i, c) in comments.iter().enumerate() {
        let (quoted, comment) = match c {
            PromptComment::Quote(q) => (quote(s, p, session, id, i, q, pending), q.comment().map(str::to_owned)),
            PromptComment::File(f) => (Some(behind_bar(p, pending, file(p, f), true)), Some(f.comment.clone())),
            PromptComment::Note(n) => (Some(behind_bar(p, pending, note(p, n), true)), Some(n.comment.clone())),
        };
        let comment = comment.filter(|c| !c.trim().is_empty()).map(|c| remark(p, pending, c.trim()));
        out = out.child(col().key(format!("quote-{i}")).gap(4.0).min_w(0.0).children(quoted).children(comment));
    }
    Some(out)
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
fn quote(s: &dyn ops::QuotesOps, p: &Pal, session: &str, id: &str, i: usize, q: &Quote, pending: bool) -> Option<El> {
    let quoted = q.text.trim();
    if quoted.is_empty() {
        return None;
    }
    let key = open_key(id, i);
    // Shutting, the words clamp at once: the row's height drops on the press frame so its fold
    // spring starts then, and the words stay painted under the row's clip.
    let shutting = s.is_shutting(&key);
    let open = s.is_expanded(&key);
    // A source's icon leads the quote, inline, so wrapped lines return to the bar
    // (`user-message-quotes.tsx:76`, `message-part.css:2058` `user-message-quote-icon`: 14 px in
    // icon-muted, 6 before the words). The clamp counts the lines with the icon's room taken.
    let glyph = crate::user_parts::source_glyph(q);
    let font = bubble_font(p.dark);
    let tier = quote_tier(s, session, quoted, glyph.is_some(), font);
    // Shutting, it stays a button under the pointer so a press mid-fold springs it back open.
    let expandable = open || shutting || tier >= 2;
    let built = quote_inner(p, quoted, q, glyph, font, pending, open, tier, expandable);
    if !expandable {
        return Some(built);
    }
    let row_key = format!("u-{id}");
    let button = s.bind_fold(built, key, row_key);
    Some(behind_bar(p, pending, button, !open && tier == 0))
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
    let mut words = text(quoted.to_owned()).key("text").font(font).color(ink).wrap_anywhere();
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
fn laid_out_lines(text: &str, width: f32, icon: bool, font: rune::TextStyle) -> usize {
    use std::hash::{Hash, Hasher};
    let hard = text.split('\n').count();
    if hard > CLAMP {
        return hard;
    }
    let lead = if icon { ICON + ICON_GAP + 8.0 } else { 0.0 };
    if hard == 1 && text.bytes().all(|b| (0x20..0x7f).contains(&b)) && (text.len() as f32) * 16.0 + lead <= width {
        return 1;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    icon.hash(&mut hasher);
    font.hash(&mut hasher);
    rune::text::font_epoch().hash(&mut hasher);
    let key = (hasher.finish(), width.to_bits());
    if let Some(lines) = LINES.with_borrow_mut(|kept| kept.get_mut(&key).copied()) {
        return lines;
    }
    let led;
    let text = if icon {
        let space = rune::text::measure("\u{a0}", &[], font, None).0.max(1.0);
        led = format!("{}{text}", "\u{a0}".repeat(((ICON + ICON_GAP) / space).ceil() as usize));
        led.as_str()
    } else {
        text
    };
    let (_, height) = rune::text::measure_with(text, &[], font, Some(width.max(1.0)), rune::text::RichLayoutOptions::new().wrap_anywhere());
    let lines = hard.max((height / font.line_px()).round() as usize);
    ensure_rest_hook();
    LINES.with_borrow_mut(|kept| {
        kept.insert_or_evict(key, lines);
    });
    lines
}

/// `user-message-quote-reference` for a file: its icon, then its name and lines (`:118-124`,
/// `:42`, nothing for a whole file), left to right.
fn file(p: &Pal, f: &FileComment) -> El {
    let lines = f.lines_label();
    let shown = format!("{}{}", crate::user_parts::filename_truncated(&f.path, 40), lines);
    let full = format!("{}{}", f.path, lines);
    let pre_shortened = shown != full;
    let label = text(shown)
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
            text(title.to_owned())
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

/// `user-message-quote-comment`: the comment in the bubble's ink, its `@path` mentions (which
/// travel with the prompt as attached files) in the accent (`[data-highlight="file"]`).
fn remark(p: &Pal, pending: bool, comment: &str) -> El {
    let mut spans = Vec::new();
    let mut at = 0;
    for word in comment.split_inclusive(char::is_whitespace) {
        let bare = word.trim_end();
        if let Some(i) = bare.find('@').filter(|&i| bare.len() > i + 1) {
            spans.push(Span::new(at + i, at + bare.len()).color(p.accent));
        }
        at += word.len();
    }
    readable(p, rich(comment.to_owned(), spans).key("comment").font(bubble_font(p.dark)).color(if pending { p.muted } else { p.text }).wrap_anywhere()).dir_by_paragraph()
}
