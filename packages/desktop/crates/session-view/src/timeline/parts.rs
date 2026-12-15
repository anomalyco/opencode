#[path = "markdown.rs"]
mod markdown;
#[path = "parts_ui.rs"]
mod ui;

pub use markdown::markdown_view;
pub(crate) use markdown::markdown_view_find_in;
pub(super) use markdown::markdown_view_top;

use opencode_kit::model::{self, InboxItem, Message, Part, Transcript};
use rune::{Color, El, TextHighlight, TextStyle, Tx, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::fold::Fold;
use crate::palette::Pal;
use crate::style::INSTANT;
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

/// A read-only host's corner button for a user prompt: Copy message (`copied::glyph`), as
/// [`user_menu_button`] lays it out.
pub fn default_user_menu<S: TimelineHost>(s: &S, p: &Pal, id: &str, body: &str) -> Option<El> {
    if body.trim().is_empty() {
        return None;
    }
    let copy_key = format!("copy-u-{id}");
    let copied = body.to_owned();
    let glyph = crate::copied::glyph(s, &copy_key, 14.0, p.icon_muted);
    Some(
        user_menu_button(
            p,
            format!("copy-{id}"),
            opencode_i18n::t!("ui.message.copyMessage"),
            false,
        )
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.copy(copied.clone());
            crate::copied::mark_copied(s, copy_key.clone(), tx);
        })
        .child(glyph),
    )
}

/// The bubble's corner button (`Menu.Trigger` as a small ghost-muted `IconButton`,
/// `icon-button.css`): 20 pt with 4 pt corners, the overlay's hover and press fills, and the
/// pressed fill while its menu is `open`, which no hover or press adds to, as
/// `:not([data-expanded])` keeps Desktop's hover off it. The host adds the glyph and the press.
pub fn user_menu_button(p: &Pal, key: String, label: &str, open: bool) -> El {
    let b = row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_inset(p);
    if open {
        b.fill(p.pressed)
    } else {
        b.hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
    }
}

/// The chevron's inset from the bubble's top and trailing edges: 8 plus half of what a 21 pt
/// line has over the 20 pt button (`message-part.css:507-511`).
const MENU_INSET: f32 = 8.0 + (21.0 - 20.0) / 2.0;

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
    Fold {
        viewport,
        past: fold.past,
    }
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
                    .any(|(r, _)| r.start < u.end && u.start < r.end)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut words = text(shown.clone())
        .key(format!("text-{id}"))
        .font(crate::style::bubble_font(p.dark))
        .color(ink)
        .wrap_anywhere()
        .pills(badges)
        .text_highlights(highlights);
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
/// Its actions open from a chevron in its top trailing corner, shown while the bubble is
/// hovered (or its menu is open) over a 16 pt fade of the bubble's colour.
///
/// A pending steer draws on `layer-01`. The shared footer owns the final steer's status,
/// so the caption never rides its bubble's flight in from the composer.
///
/// `quotes` are the prompt's comment cards: inside the bubble under its words (`message-content.tsx:697-699`,
/// `message-part.css:1931-1967`), or in its place when it has none.
#[allow(clippy::too_many_arguments)]
pub fn user_bubble<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    body: &str,
    place: Place,
    glow: f32,
    position: PromptPosition,
    quotes: Option<El>,
) -> El {
    let pending = position != PromptPosition::Delivered;
    let Place {
        above,
        below,
        top: over,
        fold,
    } = place;
    let menu = s.user_menu(p, session, id, body, pending);
    let open = s.user_menu_open_on(id);
    let chrome = ui::user_bubble_shell(p, pending, above, below, glow);
    let ink = if pending { p.muted } else { p.text };
    let inline = quotes.is_some() && s.inline_quotes();
    let has_body = !body.trim().is_empty();
    let quotes_beside = !inline && quotes.is_some() && has_body;
    let scan = crate::user_markdown::scan_str(body);
    let (words, plain_shown, fold) = if scan.is_active() {
        let resolved_fold = resolve_fold_scan(s, session, fold, body, scan);
        let wrap_w = crate::fold::text_width(resolved_fold.viewport, quotes_beside);
        let md = crate::user_markdown::view_scanned::<S>(s, p, session, id, body, pending, ink, wrap_w, scan);
        (md, None, resolved_fold)
    } else {
        // Mentions read as badges (copying as their text); plain http(s) URLs become clickable links
        // (`packages/session-ui/src/message/message-content.tsx` `CurrentHighlightedText`,
        // `packages/session-ui/src/components/message-part.css:195-213`).
        let parts = crate::user_parts::bubble_badges(s, p, id, body, ink);
        let highlights = if !pending {
            s.find_text_highlights(p, &format!("u-{id}"))
        } else {
            Vec::new()
        };
        let (mut words, shown, has_links) = build_plain_bubble_words(p, id, ink, parts, highlights);
        if has_links {
            let msg_session = (!session.is_empty()).then(|| session.to_owned());
            let msg_id = id.to_owned();
            words = words
                .on_link(|s: &mut S, link: &str, tx: &mut Tx| {
                    if let Some(sid) = crate::user_parts::session_of_link(link) {
                        // A chip, not an address: a middle click on it does nothing.
                        if tx.button() != rune::PointerButton::Middle {
                            s.open_session(sid, tx);
                        }
                    } else {
                        tx.instant();
                        s.open_link(link, tx);
                    }
                })
                .on_link_secondary(move |s: &mut S, link: &str, press, tx: &mut Tx| {
                    if let Some(sid) = crate::user_parts::session_of_link(link) {
                        s.session_chip_menu(sid, press, tx);
                    } else if !s.reply_link_menu(link, press, tx) {
                        let at = crate::images::menu::MenuAt {
                            session: msg_session
                                .clone()
                                .or_else(|| s.active_session_id().map(str::to_owned)),
                            message: Some(msg_id.clone()),
                            image: None,
                        };
                        s.context_menu(at, press, tx);
                    }
                });
        }
        // Each line reads in the direction of its own words, inside the bubble's
        // (`message-part.css:176`, `:224`: `unicode-bidi: plaintext`).
        let words = readable(p, words).dir_by_paragraph();
        // A `0.0` sentinel requests exact boolean threshold evaluation against badge-expanded `shown`.
        let resolved_fold = resolve_fold(s, session, fold, &shown);
        (words, Some(shown), resolved_fold)
    };
    let (words, quotes) = ui::wrap_inline_quotes(words, quotes, inline, has_body);
    let fold_src = plain_shown.as_deref().unwrap_or(body);
    let rtl = fold_src.lines().next().and_then(rune::Direction::of) == Some(rune::Direction::Rtl);
    let quotes_below = quotes.is_some() && has_body;
    let words = if has_body {
        ui::match_pending_el(words, pending, session, id, rtl)
    } else {
        words
    };
    let (words, folded) = crate::fold::view(
        s,
        p,
        session,
        id,
        fold_src,
        words,
        fold,
        quotes_below,
        chrome.surface,
        if quotes_below { 0.0 } else { 8.0 },
    );
    // One presented edge for the surface, its corners and the riding footer.
    // The final layout may be hundreds of points taller or shorter mid-fold.
    let moving_fold = folded
        && s.expanded()
            .get_prefixed(crate::fold::KEY_PREFIX, id)
            .is_some();
    let face = ui::build_bubble_face(
        chrome.bubble,
        words,
        quotes,
        menu,
        ui::BubbleFinish {
            session,
            id,
            fill: chrome.fill,
            surface: chrome.surface,
            pending,
            rtl,
            inline,
            has_body,
            folded,
            moving_fold,
            menu_open: open,
        },
    );
    // A right-click anywhere on the bubble opens the chevron's menu, at the pointer.
    let face = crate::images::menu::on_message::<S>(face, session, id);
    let status = if position == PromptPosition::PendingTail {
        None
    } else {
        s.user_status(p, id)
    };
    // A prompt joined by the next one in its run has 4 pt under it, not room for its time.
    let sent = (!pending && !below).then(|| sent_label(id, s.now_minute_ms())).flatten();
    let face = match &sent {
        Some(_) => face.hover_group_shared(prompt_hover(id)),
        None => face,
    };
    let sent = sent.map(|label| ui::sent_meta(p, label, prompt_hover(id)));
    ui::wrap_bubble_row(face, status, sent, over, moving_fold)
}

/// The hover group a prompt's bubble shares with its sent time, which hangs outside its box.
fn prompt_hover(id: &str) -> String {
    format!("prompt-hover:{id}")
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
fn has_rtl(s: &str) -> bool {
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
    format!("{REPLY_HOVER}-{id}")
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
}

pub(super) fn cache_bytes() -> usize {
    ui::cache_bytes()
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
    let epoch = t.text_append_proof(mi, pi).map(|p| p.epoch.get());
    text.with_str(|body| {
        let facts = super::row_height::reply_facts(body, epoch);
        if facts.code {
            gap.max(COPY_AT.1 + 16.0)
        } else {
            gap + facts.trim.round()
        }
    })
}
