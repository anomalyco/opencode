#[path = "markdown.rs"]
mod markdown;
#[path = "parts_ui.rs"]
mod ui;

pub use markdown::markdown_view;
pub(crate) use markdown::markdown_view_find_in;
pub(super) use markdown::markdown_view_top;
pub(crate) use ui::footer_reply_agent;

use opencode_kit::model::{self, InboxItem, Message, Part, Transcript};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, TextHighlight, TextStyle, Tx, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::fold::Fold;
use crate::palette::Pal;
use crate::working::{COPY, COPY_GLYPH};
pub use crate::style::{
    BUBBLE_MAX, markdown_style, markdown_tinted, markdown_with_highlights, readable,
};

/// Where a prompt's bubble sits in its run (see `user_bubble`), and where it lays out.
#[derive(Clone, Copy)]
pub struct Place {
    pub above: bool,
    pub below: bool,
    /// The room over the bubble in its own row: none under a row that holds it (`rhythm`), 8
    /// where it starts the session.
    pub top: f32,
    pub fold: Fold,
}

/// Whether prompt `b` joins the run of prompt `a` just above it: both have words and `b` brings
/// no files (Desktop's `user-runs.ts`).
pub fn joins(a: &Message, b: &Message) -> bool {
    match (a, b) {
        (Message::User { text: x, .. }, Message::User { id, text: y }) => {
            !x.is_blank() && !y.is_blank() && !super::attachments::any(id)
        }
        _ => false,
    }
}

/// Whether pending steer `b` joins the run of the prompt (or steer) with text `a` above it.
pub fn prompts_join(a: &str, b: &InboxItem) -> bool {
    !a.trim().is_empty()
        && !b.text.trim().is_empty()
        && b.files.is_empty()
        && !super::attachments::any(&b.id)
}

pub(super) fn prompts_join_prose(a: &model::ProseText, b: &InboxItem) -> bool {
    !a.is_blank()
        && !b.text.trim().is_empty()
        && b.files.is_empty()
        && !super::attachments::any(&b.id)
}

/// A button in a prompt's hover footer (`IconButton` small ghost-muted, `icon-button.css`): 20 pt
/// with 4 pt corners and the overlay's hover and press fills, as a reply's Copy. The caller adds
/// the glyph and the press.
#[inline]
pub fn user_action_button(p: &Pal, key: impl AsRef<str>, label: &str) -> El {
    user_action_button_inner(p, key.as_ref(), label)
}

#[inline(never)]
fn user_action_button_inner(p: &Pal, key: &str, label: &str) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .help_above()
        .size(COPY, COPY)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
}

enum CopyPromptSource {
    Transcript { session: String, id: String },
    Inline { id: String, body: String },
}

/// A prompt's Copy in its hover footer, resolving live transcript messages lazily on press so
/// multi-MB prompts do not retain a duplicate heap copy inside the button closure.
fn copy_prompt_button<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, body: &str, turn: Option<usize>) -> El {
    let in_transcript = !session.is_empty()
        && s.with_transcript(session, |t| {
            matches!(t.hot_index_of(id).and_then(|i| t.messages.get(i)), Some(Message::User { .. }))
        }) == Some(true);
    let source = if in_transcript {
        CopyPromptSource::Transcript { session: session.to_owned(), id: id.to_owned() }
    } else {
        CopyPromptSource::Inline { id: id.to_owned(), body: body.to_owned() }
    };
    let glyph = with_prefixed_key("copy-u-", id, |k| crate::copied::glyph(s, k, COPY_GLYPH, p.icon_muted));
    let base = opencode_i18n::t!("ui.message.copyMessage");
    let button = with_prefixed_key("copy-", id, |k| user_action_button(p, k, base));
    let button = match turn {
        Some(n) => button.label(format!("{base} ({n})")),
        None => button,
    };
    button
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let (id, text) = match &source {
                CopyPromptSource::Transcript { session, id } => (
                    id.as_str(),
                    s.with_transcript(session, |t| {
                        let i = t.hot_index_of(id)?;
                        let Message::User { text, .. } = t.messages.get(i)? else { return None };
                        Some(text.as_cow().into_owned())
                    })
                    .flatten(),
                ),
                CopyPromptSource::Inline { id, body } => (id.as_str(), Some(body.clone())),
            };
            if let Some(copied) = text {
                tx.copy(copied);
                with_prefixed_key("copy-u-", id, |k| crate::copied::mark_copied_str(s, k, tx));
            }
        })
        .child(glyph)
}

fn resolve_fold_scan<S: TimelineHost>(
    s: &S,
    session: &str,
    fold: Fold,
    src: &str,
    scan: crate::user_markdown::UserMarkdownScan,
) -> Fold {
    if fold.viewport != 0.0 {
        return fold;
    }
    let viewport = if s.fold_user_messages() && crate::fold::needs_viewport_scan(scan, src.len()) {
        crate::fold::viewport_for_scan(s, session, src, scan)
    } else {
        crate::fold::default_viewport()
    };
    Fold { viewport }
}

fn resolve_fold<S: TimelineHost>(s: &S, session: &str, fold: Fold, src: &str) -> Fold {
    if fold.viewport != 0.0 {
        return fold;
    }
    resolve_fold_scan(s, session, fold, src, crate::user_markdown::scan_str(src))
}

/// The last steer shares one caption slot with the run's Pending label.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptPosition {
    Delivered,
    Pending,
    PendingTail,
}

#[inline(never)]
fn build_plain_bubble_words(
    p: &Pal,
    id: &str,
    ink: Color,
    parts: crate::user_parts::BubbleBadges,
    highlights: Vec<TextHighlight>,
) -> (El, String, bool) {
    let (shown, badges, spans, links, paths) = parts;
    // File and folder badges, and (when the prompt contains RTL text) the paths, calls, flags
    // and file names typed around them, each keep their own left-to-right order in the line.
    // Pure-LTR text needs no LRI/PDI isolates around ASCII tokens (`message-part.css:176,192-198`),
    // avoiding unnecessary run splits that perturb kerning and subpixel glyph placement.
    let units: Vec<_> = if has_rtl(&shown) {
        rune::text::ltr_units(&shown)
            .into_iter()
            .filter(|u| {
                !badges
                    .iter()
                    .any(|b| b.range.start < u.end && u.start < b.range.end)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut words = with_prefixed_key("text-", id, |k| text(shown.as_str()).key(k))
        .font(crate::style::bubble_font(p.dark))
        .color(ink)
        .wrap_anywhere()
        .text_highlights(highlights);
    for badge in badges {
        if let Some(help) = badge.help {
            words = words.text_helps([rune::TextHelp::new(badge.range.clone(), help).side(rune::Side::Top)]);
        }
        words = match badge.image {
            Some(image) => words.pill_with_image(badge.range, badge.style, image),
            None => words.pill(badge.range, badge.style),
        };
    }
    if !spans.is_empty() {
        words = words.spans(spans);
    }
    for r in paths.into_iter().chain(units) {
        words = words.isolate(r, rune::Direction::Ltr);
    }
    let has_links = !links.is_empty();
    for link in links {
        words = words.link(link);
    }
    (words, shown, has_links)
}

/// A prompt's bubble, as Desktop's `user-message` (`message-part.css:10-567`): 14/21 text on
/// `layer-02`, 8 by 12 inside, 10 pt corners, at most `min(82%, 64ch)` wide. A run of prompts
/// sits 4 apart with the trailing corners tightened where they meet (`above`, `below`).
///
/// Hovering a delivered prompt shows the run's actions and send time under its last bubble.
/// Right-clicking a bubble opens that prompt's own menu.
///
/// A pending steer draws on `layer-01`. The shared footer owns the final steer's status,
/// so the caption never rides its bubble's flight in from the composer.
///
/// `quotes` are the prompt's comment cards: inside the bubble under its words (`message-content.tsx:697-699`,
/// `message-part.css:1931-1967`), or in its place when it has none.
struct UserBubbleArgs<'a> {
    session: &'a str, id: &'a str, body: &'a str, place: Place, glow: f32,
    position: PromptPosition, quotes: Option<El>,
}

struct MdBubbleArgs<'a> {
    session: &'a str, id: &'a str, body: &'a str, pending: bool, ink: Color,
    wrap_w: f32, scan: crate::user_markdown::UserMarkdownScan, find_limit: Option<usize>,
}

struct FoldViewArgs<'a> {
    session: &'a str, id: &'a str, fold_src: &'a str, words: El, fold: Fold,
    quotes_below: bool, surface: Color, bottom_pad: f32, force_overflow: bool,
}

#[inline(never)]
fn on_bubble_link(s: &mut dyn ops::BubbleLinkOps, link: &str, tx: &mut Tx) {
    if let Some(sid) = crate::user_parts::session_of_link(link) {
        if tx.button() != rune::PointerButton::Middle {
            s.dismiss_chip_preview(tx);
            s.open_session(sid, tx);
        }
    } else {
        tx.instant();
        s.open_link(link, tx);
    }
}

#[inline(never)]
fn on_bubble_link_secondary(
    s: &mut dyn ops::BubbleLinkOps,
    link: &str,
    press: rune::PointerPress,
    msg_session: Option<&str>,
    msg_id: &str,
    tx: &mut Tx,
) {
    if let Some(sid) = crate::user_parts::session_of_link(link) {
        s.dismiss_chip_preview(tx);
        s.session_chip_menu(sid, press, tx);
    } else if !s.reply_link_menu(link, press, tx) {
        let at = crate::images::menu::MenuAt {
            session: msg_session.map(str::to_owned).or_else(|| s.active_session_id().map(str::to_owned)),
            message: Some(msg_id.to_owned()),
            image: None,
        };
        s.context_menu(at, press, tx);
    }
}

mod ops {
    use rune::{Color, El, PointerPress, TextHighlight, Tx};
    use super::{
        Fold, FoldViewArgs, MdBubbleArgs, copy_prompt_button, on_bubble_link,
        on_bubble_link_secondary, prompt_agent, prompt_hover, prompt_run, resolve_fold, resolve_fold_scan,
    };
    use crate::TimelineHost;
    use crate::disclosure::Disclosures;
    use crate::images::menu::MenuAt;
    use crate::palette::Pal;
    use crate::user_markdown::UserMarkdownScan;
    use crate::user_parts::BubbleBadges;

    pub(super) trait BubbleLinkOps: 'static {
        fn dismiss_chip_preview(&mut self, tx: &mut Tx);
        fn open_session(&mut self, sid: &str, tx: &mut Tx);
        fn open_link(&mut self, link: &str, tx: &mut Tx);
        fn session_chip_menu(&mut self, sid: &str, press: PointerPress, tx: &mut Tx);
        fn reply_link_menu(&mut self, link: &str, press: PointerPress, tx: &mut Tx) -> bool;
        fn active_session_id(&self) -> Option<&str>;
        fn context_menu(&mut self, at: MenuAt, press: PointerPress, tx: &mut Tx);
    }

    pub(super) trait BubbleOps: 'static {
        fn user_menu_open_on(&self, id: &str) -> bool;
        fn inline_quotes(&self) -> bool;
        fn fold_user_messages(&self) -> bool;
        fn resolve_fold_scan(&self, session: &str, fold: Fold, body: &str, scan: UserMarkdownScan) -> Fold;
        fn resolve_fold(&self, session: &str, fold: Fold, shown: &str) -> Fold;
        fn block_viewport(&self, session: &str, live: bool) -> f32;
        fn view_scanned(&self, p: &Pal, a: MdBubbleArgs<'_>) -> El;
        fn large_user_words(&self, p: &Pal, id: &str, body: &str, pending: bool, ink: Color, find: (u64, Vec<TextHighlight>)) -> El;
        fn bubble_badges(&self, p: &Pal, id: &str, body: &str, ink: Color) -> BubbleBadges;
        fn plain_url_badges(&self, display: &str, body: &str, ink: Color) -> BubbleBadges;
        fn find_row_version(&self, key: &str) -> u64;
        fn find_text_highlights(&self, p: &Pal, key: &str) -> Vec<TextHighlight>;
        fn attach_link_handlers(&self, words: El, session: &str, id: &str) -> El;
        fn fold_view(&self, p: &Pal, a: FoldViewArgs<'_>) -> (El, bool);
        fn expanded(&self) -> &Disclosures;
        fn on_message(&self, face: El, session: &str, id: &str) -> El;
        fn user_status(&self, p: &Pal, id: &str) -> Option<El>;
        fn assistive(&self) -> bool;
        fn prompt_run_info(&self, session: &str, id: &str, assistive: bool) -> (String, bool, Option<usize>, Option<String>);
        fn copy_prompt_button(&self, p: &Pal, session: &str, id: &str, body: &str, turn: Option<usize>) -> El;
        fn user_actions(&self, p: &Pal, session: &str, id: &str) -> Option<El>;
        fn now_minute_ms(&self) -> i64;
    }

    const _: Option<&dyn BubbleLinkOps> = None;
    const _: Option<&dyn BubbleOps> = None;

    impl<S: TimelineHost> BubbleLinkOps for S {
        fn dismiss_chip_preview(&mut self, tx: &mut Tx) { crate::session_chips::preview::dismiss(self, tx); }
        fn open_session(&mut self, sid: &str, tx: &mut Tx) { <S as TimelineHost>::open_session(self, sid, tx); }
        fn open_link(&mut self, link: &str, tx: &mut Tx) { <S as TimelineHost>::open_link(self, link, tx); }
        fn session_chip_menu(&mut self, sid: &str, press: PointerPress, tx: &mut Tx) { <S as TimelineHost>::session_chip_menu(self, sid, press, tx); }
        fn reply_link_menu(&mut self, link: &str, press: PointerPress, tx: &mut Tx) -> bool { <S as TimelineHost>::reply_link_menu(self, link, press, tx) }
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn context_menu(&mut self, at: MenuAt, press: PointerPress, tx: &mut Tx) { <S as TimelineHost>::context_menu(self, at, press, tx); }
    }

    impl<S: TimelineHost> BubbleOps for S {
        fn user_menu_open_on(&self, id: &str) -> bool { <S as TimelineHost>::user_menu_open_on(self, id) }
        fn inline_quotes(&self) -> bool { <S as TimelineHost>::inline_quotes(self) }
        fn fold_user_messages(&self) -> bool { <S as TimelineHost>::fold_user_messages(self) }
        fn resolve_fold_scan(&self, session: &str, fold: Fold, body: &str, scan: UserMarkdownScan) -> Fold { resolve_fold_scan(self, session, fold, body, scan) }
        fn resolve_fold(&self, session: &str, fold: Fold, shown: &str) -> Fold { resolve_fold(self, session, fold, shown) }
        fn block_viewport(&self, session: &str, live: bool) -> f32 { crate::user_markdown::block_viewport(self, session, live) }
        fn view_scanned(&self, p: &Pal, a: MdBubbleArgs<'_>) -> El {
            crate::user_markdown::view_scanned::<S>(self, p, a.session, a.id, a.body, a.pending, a.ink, a.wrap_w, a.scan, a.find_limit)
        }
        fn large_user_words(&self, p: &Pal, id: &str, body: &str, pending: bool, ink: Color, find: (u64, Vec<TextHighlight>)) -> El {
            super::super::user_large::view::<S>(p, id, body, pending, ink, find)
        }
        fn bubble_badges(&self, p: &Pal, id: &str, body: &str, ink: Color) -> BubbleBadges { crate::user_parts::bubble_badges(self, p, id, body, ink) }
        fn plain_url_badges(&self, display: &str, body: &str, ink: Color) -> BubbleBadges { crate::user_parts::plain_url_badges(display, body, ink, <S as TimelineHost>::reply_link_help) }
        fn find_row_version(&self, key: &str) -> u64 { <S as TimelineHost>::find_row_version(self, key) }
        fn find_text_highlights(&self, p: &Pal, key: &str) -> Vec<TextHighlight> { <S as TimelineHost>::find_text_highlights(self, p, key) }
        fn attach_link_handlers(&self, words: El, session: &str, id: &str) -> El {
            let msg_session = (!session.is_empty()).then(|| session.to_owned());
            let msg_id = id.to_owned();
            let words = words
                .on_link(|s: &mut S, link: &str, tx: &mut Tx| on_bubble_link(s, link, tx))
                .on_link_secondary(move |s: &mut S, link: &str, press, tx: &mut Tx| {
                    on_bubble_link_secondary(s, link, press, msg_session.as_deref(), &msg_id, tx);
                });
            if S::HAS_CHIP_PREVIEW {
                words.on_link_hover(crate::session_chips::preview::on_link_hover::<S>)
            } else {
                words
            }
        }
        fn fold_view(&self, p: &Pal, a: FoldViewArgs<'_>) -> (El, bool) {
            crate::fold::view_or_force(self, p, a.session, a.id, a.fold_src, a.words, a.fold, a.quotes_below, a.surface, a.bottom_pad, a.force_overflow)
        }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn on_message(&self, face: El, session: &str, id: &str) -> El { crate::images::menu::on_message::<S>(face, session, id) }
        fn user_status(&self, p: &Pal, id: &str) -> Option<El> { <S as TimelineHost>::user_status(self, p, id) }
        fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
        fn prompt_run_info(&self, session: &str, id: &str, assistive: bool) -> (String, bool, Option<usize>, Option<String>) {
            <S as TimelineHost>::with_transcript(self, session, |t| {
                let (end, compact) = prompt_run(t, id).unwrap_or((id, false));
                let turn = assistive.then(|| t.hot_index_of(id).map(|i| super::super::turn_of::message_turn(t, i))).flatten();
                (prompt_hover(end), compact, turn, prompt_agent(t, id))
            })
            .unwrap_or_else(|| (prompt_hover(id), false, None, None))
        }
        fn copy_prompt_button(&self, p: &Pal, session: &str, id: &str, body: &str, turn: Option<usize>) -> El { copy_prompt_button(self, p, session, id, body, turn) }
        fn user_actions(&self, p: &Pal, session: &str, id: &str) -> Option<El> { <S as TimelineHost>::user_actions(self, p, session, id) }
        fn now_minute_ms(&self) -> i64 { <S as TimelineHost>::now_minute_ms(self) }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn user_bubble<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, id: &str, body: &str, place: Place, glow: f32,
    position: PromptPosition, quotes: Option<El>,
) -> El {
    user_bubble_inner(s, p, UserBubbleArgs { session, id, body, place, glow, position, quotes })
}

#[inline(never)]
fn user_bubble_inner(s: &dyn ops::BubbleOps, p: &Pal, a: UserBubbleArgs<'_>) -> El {
    let UserBubbleArgs { session, id, body, place, glow, position, quotes } = a;
    let pending = position != PromptPosition::Delivered;
    let Place { above, below, top: over, fold } = place;
    let open = s.user_menu_open_on(id);
    let chrome = ui::user_bubble_shell(p, pending, above, below, glow);
    let ink = if pending { p.muted } else { p.text };
    let inline = quotes.is_some() && s.inline_quotes();
    let has_body = !body.trim().is_empty();
    let quotes_beside = !inline && quotes.is_some() && has_body;
    let scan = crate::user_markdown::scan_str(body);
    let prompt_state = s.expanded().get_prefixed(crate::fold::KEY_PREFIX, id);
    let fold_open = prompt_state.as_ref().is_some_and(crate::disclosure::Disclosure::open);
    let (display, truncated) = if s.fold_user_messages() && !fold_open {
        super::user_large::folded_prefix(body)
    } else {
        (body, false)
    };
    let virtualized = !truncated && crate::user_markdown::skips_bubble_badges(body.len(), scan.is_active());
    let default_fold = || if fold.viewport != 0.0 { fold } else { Fold { viewport: crate::fold::default_viewport() } };
    let (words, plain_shown, fold) = if scan.is_active() {
        let resolved_fold = if truncated { default_fold() } else { s.resolve_fold_scan(session, fold, body, scan) };
        let md_vp = if scan.needs_block_width() { s.block_viewport(session, scan.has_pipe()) } else { resolved_fold.viewport };
        let wrap_w = crate::fold::text_width(md_vp, quotes_beside);
        let md = s.view_scanned(p, MdBubbleArgs { session, id, body: display, pending, ink, wrap_w, scan, find_limit: truncated.then_some(display.len()) });
        (md, None, resolved_fold)
    } else if virtualized {
        let find = if !pending {
            with_prefixed_key("u-", id, |key| (s.find_row_version(key), s.find_text_highlights(p, key)))
        } else {
            (0, Vec::new())
        };
        (s.large_user_words(p, id, body, pending, ink, find), None, default_fold())
    } else {
        let parts = if crate::user_markdown::skips_bubble_badges(body.len(), false) {
            if truncated {
                s.plain_url_badges(display, body, ink)
            } else {
                (display.to_owned(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
            }
        } else {
            s.bubble_badges(p, id, display, ink)
        };
        let highlights = if !pending {
            let mut hits = with_prefixed_key("u-", id, |key| s.find_text_highlights(p, key));
            if truncated {
                let shown = &parts.0;
                hits.retain(|h| {
                    let (hs, he) = (h.start as usize, h.end as usize);
                    hs < he && he <= shown.len() && shown.is_char_boundary(hs) && shown.is_char_boundary(he)
                });
            }
            hits
        } else {
            Vec::new()
        };
        let (mut words, shown, has_links) = build_plain_bubble_words(p, id, ink, parts, highlights);
        if has_links {
            words = s.attach_link_handlers(words, session, id);
        }
        let words = readable(p, words);
        let words = if has_rtl(&shown) && plain_bubble_dir(&shown) == Some(rune::Direction::Rtl) {
            words.dir(rune::Direction::Rtl)
        } else {
            words.dir_by_paragraph()
        };
        let resolved_fold = if truncated { default_fold() } else { s.resolve_fold(session, fold, &shown) };
        (words, Some(shown), resolved_fold)
    };
    let (words, quotes) = ui::wrap_inline_quotes(words, quotes, inline, has_body);
    let fold_src = plain_shown.as_deref().unwrap_or(display);
    let rtl = super::user_large::folded_prefix(fold_src).0
        .lines()
        .find_map(rune_kit::markdown::prose_dir)
        == Some(rune::Direction::Rtl);
    let quotes_below = quotes.is_some() && has_body;
    let words = if has_body { ui::match_pending_el(words, pending, session, id, rtl) } else { words };
    let force_overflow = truncated || body.len() > crate::user_markdown::MAX_USER_MARKDOWN_BYTES;
    let (words, folded) = s.fold_view(p, FoldViewArgs {
        session, id, fold_src, words, fold, quotes_below, surface: chrome.surface,
        bottom_pad: if quotes_below { 0.0 } else { 8.0 },
        force_overflow,
    });
    let moving_fold = folded && prompt_state.is_some();
    let mut face = ui::build_bubble_face(
        chrome.bubble,
        words,
        quotes,
        ui::BubbleFinish { session, id, surface: chrome.surface, pending, rtl, inline, has_body, folded, moving_fold },
    );
    if virtualized && !quotes_below {
        face = face.w_full();
    }
    let face = s.on_message(face, session, id);
    let status = if position == PromptPosition::PendingTail { None } else { s.user_status(p, id) };
    let definite_width = (scan.is_active() && scan.has_block()) || virtualized;
    if pending {
        return ui::wrap_bubble_row(face, status, None, over, moving_fold, definite_width);
    }
    let assistive = s.assistive();
    let (hover, compact, turn, agent) = s.prompt_run_info(session, id, assistive);
    let face = face.hover_group_shared(hover.clone());
    let footer = (!below).then(|| {
        let copy = has_body.then(|| s.copy_prompt_button(p, session, id, body, turn));
        let actions = s.user_actions(p, session, id);
        ui::prompt_footer(p, copy, actions, sent_label(id, s.now_minute_ms()), agent, hover, open, compact)
    });
    ui::wrap_bubble_row(face, status, footer.flatten(), over, moving_fold, definite_width)
}

/// The hover group a run of prompts shares with the footer under its last bubble (`end`), which
/// hangs outside the bubble's row.
fn prompt_hover(end: &str) -> String {
    ["prompt-hover:", end].concat()
}

/// The last bubble shares its footer with the run. A separate prompt immediately after
/// it (for example, one with an attachment) leaves a smaller gap than a reply does.
fn prompt_run<'t>(t: &'t Transcript, id: &str) -> Option<(&'t str, bool)> {
    let mut i = t.hot_index_of(id)?;
    while t.messages.get(i + 1).is_some_and(|next| joins(&t.messages[i], next)) {
        i += 1;
    }
    Some((t.messages[i].id(), matches!(t.messages.get(i + 1), Some(Message::User { .. }))))
}

/// The agent name a delivered prompt's footer shows; a narrow window leaves it out with the model
/// (`message-content.tsx:312-348`).
fn prompt_agent(t: &Transcript, id: &str) -> Option<String> {
    (!crate::style::narrow()).then(|| ui::user_agent_label(t, id)).flatten()
}

/// What a delivered prompt's row memo keys on for its footer: its sent time, agent, the run it ends,
/// whether its Copy just copied, and the host's actions.
pub(super) fn footer_stamp<S: TimelineHost>(s: &S, t: &Transcript, id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        sent_label(id, s.now_minute_ms()),
        prompt_agent(t, id),
        prompt_run(t, id),
        with_prefixed_key("copy-u-", id, |k| crate::copied::is_copied(s, k)),
        s.user_actions_version(&t.session, id),
        s.user_menu_open_on(id),
    )
        .hash(&mut h);
    h.finish()
}

/// When user message `id` was sent, as its menu and the time under its bubble name it: "Today,
/// 6:03 AM", "Yesterday, …", "Nov 7, 6:03 AM", then "Nov 7, 2025, 6:03 AM". `now` is the app's
/// clock (ms); prompt row memos key on the label, so it turns over at midnight.
pub fn sent_label(id: &str, now: i64) -> Option<String> {
    ui::sent_label(id, now)
}

const PENDING_H: f32 = 24.0;

/// Use the projected tail, which excludes delivered echoes and includes file-only steers.
pub(super) fn pending_tail(proj: &super::Projection) -> Option<&str> {
    let mut tail = (0..proj.len()).rev().filter_map(|i| proj.get(i));
    if !matches!(tail.next()?.content, super::RowContent::PendingFooter) {
        return None;
    }
    match &tail.next()?.content {
        super::RowContent::Pending { id, .. } | super::RowContent::UserImages { id, .. } => {
            Some(id)
        }
        _ => None,
    }
}

/// Dedicated right-aligned "Pending" row rendered once below all undelivered steers
/// (`RowContent::PendingFooter`). Presence enter/exit runs on the stable row root in `wrap.rs`
/// (rather than `Fades::pending_gate`) so the first steer fades `"Pending"` in as its rising
/// bubble clears the footer band, subsequent steers glide the already-mounted label smoothly down
/// at full opacity without blinking out, and delivery unmount fades it smoothly out.
pub fn pending_footer_row<S: TimelineHost>(s: &S, p: &Pal, id: Option<&str>) -> El {
    ui::pending_footer_row_inner(p, id.and_then(|id| s.user_status(p, id)))
}

/// Whether `s` contains any right-to-left script character or bidi override/isolate mark
/// (UAX #9 R / AL / RLE / RLO / RLI). Pure-LTR messages already resolve at bidi level 0 under
/// `dir_by_paragraph`, so isolating ASCII `ltr_units` only splits shaping runs unnecessarily.
pub(super) fn has_rtl(s: &str) -> bool {
    !s.is_ascii()
        && s.chars().any(|c| {
            matches!(
                c as u32,
                0x0590..=0x08FF
                    | 0x200F
                    | 0x202B
                    | 0x202E
                    | 0x2067
                    | 0xFB1D..=0xFDFF
                    | 0xFE70..=0xFEFF
                    | 0x10800..=0x10FFF
                    | 0x1E800..=0x1EFFF
            )
        })
}

/// Shared prose direction across all non-neutral lines of a plain-text user bubble, or `None`
/// when no line has a resolved direction or lines disagree (keeping `dir_by_paragraph` for mixed
/// multi-line prompts).
fn plain_bubble_dir(s: &str) -> Option<rune::Direction> {
    let mut unified = None;
    for line in s.lines() {
        let Some(dir) = rune_kit::markdown::prose_dir(line) else {
            continue;
        };
        match unified {
            None => unified = Some(dir),
            Some(prev) if prev == dir => {}
            Some(_) => return None,
        }
    }
    unified
}

/// The hover group a reply's footer shares with the reply text above it (separate virtual
/// rows), as Desktop shows the footer while its text part is hovered.
pub const REPLY_HOVER: &str = "reply-hover";

/// The footer's "Model · 1s" (`text-part-meta`): 12/18 at weight 440 in `text-faint`.
pub(super) const META: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05);

fn is_non_empty_text(p: &Part) -> bool {
    matches!(p, Part::Text { text } if !text.is_blank())
}

fn no_assistant_text_in(messages: &[Message]) -> bool {
    !messages
        .iter()
        .any(|m| matches!(m, Message::Assistant(a) if a.parts.iter().any(is_non_empty_text)))
}

/// The last non-empty assistant `(message, part)` in `t` (`O(1)` via `Transcript`'s index).
pub(super) fn last_text_part(t: &Transcript) -> Option<(usize, usize)> {
    t.last_text_part()
}

/// Whether part `part` of message `message` is the reply text the turn's footer copies: the
/// last text of the last reply with any (`copyContentID`, `O(1)` via `Transcript::last_text_part`).
pub fn footer_text(t: &Transcript, message: usize, part: usize) -> bool {
    t.last_text_part() == Some((message, part))
}

/// Whether part `part` of message `message` ends a turn a later prompt follows: the last text of
/// the turn's last reply with any (`session-timeline-row.tsx:310-323`'s `copyContentID`), whose
/// footer is its turn's tail, a row of its own under it ([`super::tail::settled_tail`]).
pub fn turn_footer_text(t: &Transcript, message: usize, part: usize) -> bool {
    let Some(Message::Assistant(a)) = t.messages.get(message) else {
        return false;
    };
    if a.parts.iter().rposition(is_non_empty_text) != Some(part) {
        return false;
    }
    let Some(next) = t.next_turn_boundary_from(message + 1) else {
        return false;
    };
    no_assistant_text_in(&t.messages[message + 1..next])
}

/// Allocation-free predicate matching [`reply_hover`] for `RowContent::TurnText` memo keys.
pub(super) fn has_reply_hover(
    t: &Transcript,
    mi: usize,
    part: usize,
    live: bool,
    footer: bool,
) -> bool {
    footer || (!live && turn_footer_text(t, mi, part))
}

/// The hover group part `part` of message `mi` shares with its turn's tail, a row of its own,
/// as Desktop shows a footer while its text part is hovered: a finished turn's own
/// ([`settled_hover`]), or the running turn's ([`REPLY_HOVER`], `footer`: [`footer_text`]).
pub fn reply_hover(
    t: &Transcript,
    mi: usize,
    part: usize,
    live: bool,
    footer: bool,
) -> Option<String> {
    has_reply_hover(t, mi, part, live, footer).then(|| settled_hover(t.messages[mi].id()))
}

/// The hover group of a finished turn whose reply is message `id`.
pub fn settled_hover(id: &str) -> String {
    [REPLY_HOVER, "-", id].concat()
}

/// The message index of the latest turn that has a finished reply to copy
/// (`session-timeline-row.tsx`'s `latestCopyTurn`, anomalyco/opencode#64640): computed once per
/// timeline build by walking backwards from the last non-live message, so each row check is `O(1)`
/// even in a 10,000-message session.
pub fn latest_copy_message<S: TimelineHost>(s: &S, t: &Transcript) -> Option<usize> {
    t.latest_copy_message(
        s.session_revert(&t.session),
        s.run_state(&t.session).is_running(),
    )
}

pub(super) fn rest_trim() {
    ui::rest_trim();
    super::rhythm::rest_trim();
    super::user_large::rest_trim();
}

pub(super) fn cache_bytes() -> usize {
    ui::cache_bytes()
        .saturating_add(super::rhythm::cache_bytes())
        .saturating_add(super::user_large::cache_bytes())
}

/// Lightweight memo stamp for [`reply_meta`]: avoids formatting duration, tokens/sec, and
/// sent-time tooltip strings into a temporary `Vec` on every settled footer's memo hit.
pub(super) fn reply_meta_stamp<S: TimelineHost>(s: &S, t: &Transcript, message: usize) -> u64 {
    let facts = ui::turn_footer_facts(t, message);
    let model_name = facts.model.map(|m| s.model_name(m));
    let now_min = facts
        .duration
        .filter(|&(done, _)| done > 0)
        .map(|_| s.now_minute_ms());
    ui::hash_reply_meta(&facts, model_name, now_min)
}

pub(super) fn reply_meta<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    message: usize,
) -> Vec<(String, bool, Option<String>)> {
    let facts = ui::turn_footer_facts(t, message);
    let model_name = facts.model.map(|m| s.model_name(m));
    let now_min = facts
        .duration
        .filter(|&(done, _)| done > 0)
        .map(|_| s.now_minute_ms());
    ui::build_reply_meta(&facts, model_name, now_min)
}

/// The Sources experiment's chip for the turn ending at `index`, when the experiment is on.
pub(crate) fn sources_of<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    index: usize,
) -> Option<crate::sources_chip::Chip> {
    s.sources_enabled()
        .then(|| crate::sources_chip::of(t, index))
        .flatten()
}

fn last_reply_part(message: &Message) -> Option<(usize, &model::ProseText)> {
    let Message::Assistant(a) = message else {
        return None;
    };
    a.parts
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, part)| match part {
            Part::Text { text } if !text.is_blank() => Some((i, text)),
            _ => None,
        })
}

pub(crate) fn last_reply_text(message: &Message) -> Option<&model::ProseText> {
    last_reply_part(message).map(|(_, text)| text)
}

/// The footer follows the received reply, even while Drip shows a shorter prefix.
/// A closed code block's 24 px margin collapses with Copy's 8 (markdown.css:486-488).
pub(super) fn footer_top(t: &Transcript, reply: Option<usize>, sources: bool) -> f32 {
    use crate::working::COPY_AT;
    let gap = if sources { 16.0 } else { COPY_AT.1 };
    let Some(mi) = reply else { return gap };
    let Some((pi, text)) = last_reply_part(&t.messages[mi]) else {
        return gap;
    };
    let (code, trim) = super::rhythm::reply_tail_prose(text, || {
        t.text_append_proof(mi, pi).map(|p| p.epoch.get())
    });
    if code {
        gap.max(COPY_AT.1 + 16.0)
    } else {
        gap + trim.round()
    }
}
