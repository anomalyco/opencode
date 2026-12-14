use opencode_kit::model::{self, InboxItem, Message, Part, Transcript};
use rune::{El, TextStyle, Tx, col, el, row, text};

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::fold::Fold;
use crate::palette::Pal;
use crate::style::INSTANT;
pub use crate::style::{BUBBLE_MAX, markdown_style, markdown_tinted, markdown_with_highlights, readable};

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
    !a.trim().is_empty() && !b.text.trim().is_empty() && b.files.is_empty() && !super::attachments::any(&b.id)
}

pub(super) fn prompts_join_prose(a: &model::ProseText, b: &InboxItem) -> bool {
    !a.is_blank() && !b.text.trim().is_empty() && b.files.is_empty() && !super::attachments::any(&b.id)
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
        user_menu_button(p, format!("copy-{id}"), opencode_i18n::t!("ui.message.copyMessage"), false)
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
    let b = row().key(key).role("button").label(label.to_owned()).size(20.0, 20.0).center().radius(4.0).focus_inset(p);
    if open { b.fill(p.pressed) } else { b.hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT) }
}

/// The chevron's inset from the bubble's top and trailing edges: 8 plus half of what a 21 pt
/// line has over the 20 pt button (`message-part.css:507-511`).
const MENU_INSET: f32 = 8.0 + (21.0 - 20.0) / 2.0;

fn capitalize_variant(variant: &str) -> Option<String> {
    (!variant.is_empty() && variant != "default").then(|| {
        let mut v = variant.chars();
        v.next().map(|c| c.to_uppercase().chain(v).collect()).unwrap_or_default()
    })
}

fn resolve_fold<S: TimelineHost>(s: &S, session: &str, fold: Fold, src: &str) -> Fold {
    if fold.viewport != 0.0 {
        return fold;
    }
    let viewport = if s.fold_user_messages() && crate::fold::needs_viewport(src) {
        crate::fold::viewport_for(s, session, src)
    } else {
        crate::fold::default_viewport()
    };
    Fold { viewport, past: fold.past }
}

/// The last steer shares one caption slot with the run's Pending label.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptPosition {
    Delivered,
    Pending,
    PendingTail,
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
pub fn user_bubble<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, body: &str, place: Place, glow: f32, position: PromptPosition, quotes: Option<El>) -> El {
    let pending = position != PromptPosition::Delivered;
    let Place { above, below, top: over, fold } = place;
    let menu = s.user_menu(p, session, id, body, pending);
    let open = s.user_menu_open_on(id);
    let (top, end) = (if above { 4.0 } else { 10.0 }, if below { 4.0 } else { 10.0 });
    let fill = if pending { p.layer1 } else { p.layer2 };
    let mut bubble = col()
        .key("bubble")
        .max_w(crate::style::bubble_max())
        .shrink()
        .px(12.0)
        .pt(8.0)
        .corners([10.0, top, end, 10.0])
        .fill(fill)
        .hover_group_focus()
        // The bubble stays in the timeline's direction, so its tightened corners always face the
        // timeline's outer wall; its lines read their own way inside it (`dir_by_paragraph`).
        .hover_motion(INSTANT, INSTANT);
    if glow > 0.0 {
        // A quiet surface lift under the text, with no glow rim.
        let lift = p.lift;
        bubble = bubble.child(
            el().key("glow").absolute(0.0, 0.0).w_full().h_full().corners([10.0, top, end, 10.0])
                .fill(lift.alpha(0.1))
                .opacity(glow)
                .opacity_motion(INSTANT),
        );
    }
    let ink = if pending { p.muted } else { p.text };
    let inline = quotes.is_some() && s.inline_quotes();
    let has_body = !body.trim().is_empty();
    let quotes_beside = !inline && quotes.is_some() && has_body;
    let use_md = crate::user_markdown::active_on(body);
    let (words, plain_shown, fold) = if use_md {
        let resolved_fold = resolve_fold(s, session, fold, body);
        let wrap_w = crate::fold::text_width(resolved_fold.viewport, quotes_beside);
        let md = crate::user_markdown::view::<S>(s, p, session, id, body, pending, ink, wrap_w);
        (md, None, resolved_fold)
    } else {
        // Mentions read as badges (copying as their text); plain http(s) URLs become clickable links
        // (`packages/session-ui/src/message/message-content.tsx` `CurrentHighlightedText`,
        // `packages/session-ui/src/components/message-part.css:195-213`).
        let (shown, badges, spans, links, paths) = crate::user_parts::bubble_badges(s, p, id, body, ink);
        let highlights = if !pending { s.find_text_highlights(p, &format!("u-{id}")) } else { Vec::new() };
        // File and folder badges, and (when the prompt contains RTL text) the paths, calls, flags
        // and file names typed around them, each keep their own left-to-right order in the line.
        // Pure-LTR text needs no LRI/PDI isolates around ASCII tokens (`message-part.css:176,192-198`),
        // avoiding unnecessary run splits that perturb kerning and subpixel glyph placement.
        let units: Vec<_> = if has_rtl(&shown) {
            rune::text::ltr_units(&shown)
                .into_iter()
                .filter(|u| !badges.iter().any(|(r, _)| r.start < u.end && u.start < r.end))
                .collect()
        } else {
            Vec::new()
        };
        let mut words = text(shown.clone()).key(format!("text-{id}")).font(crate::style::bubble_font(p.dark)).color(ink).wrap_anywhere().pills(badges).text_highlights(highlights);
        if !spans.is_empty() {
            words = words.spans(spans);
        }
        for r in paths.into_iter().chain(units) {
            words = words.isolate(r, rune::Direction::Ltr);
        }
        if !links.is_empty() {
            for link in links {
                words = words.link(link);
            }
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
                            session: msg_session.clone().or_else(|| s.active_session_id().map(str::to_owned)),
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
    // Inline quotes follow the words inside the fold, 8 pt under them, so Collapse long messages
    // folds the whole bubble; without words they give the message a bubble of its own
    // (`message-content.tsx` `renderBody`, `bubble`).
    let (words, quotes) = if inline && has_body {
        (col().key("body").min_w(0.0).child(words).children(quotes.map(|q| q.mt(8.0))), None)
    } else {
        (words, quotes)
    };
    let fold_src = plain_shown.as_deref().unwrap_or(body);
    let base_surface = opencode_ui::palette::flat(fill, p.bg_base);
    let surface = if glow > 0.0 {
        opencode_ui::palette::flat(p.lift.alpha(0.1 * glow), base_surface)
    } else {
        base_surface
    };
    let rtl = fold_src.lines().next().and_then(rune::Direction::of) == Some(rune::Direction::Rtl);
    let match_pending = |e: El| {
        if pending && !session.is_empty() && !rtl {
            e.matched(format!("pending-words-{session}-{id}"))
                .matched_crop()
                .matched_motion(opencode_ui::roll::SLIDE)
        } else {
            e
        }
    };
    let quotes_below = quotes.is_some() && has_body;
    let words = if has_body { match_pending(words) } else { words };
    let (words, folded) = crate::fold::view(s, p, session, id, fold_src, words, fold, quotes_below, surface, if quotes_below { 0.0 } else { 8.0 });
    // One presented edge for the surface, its corners and the riding footer.
    // The final layout may be hundreds of points taller or shorter mid-fold.
    let moving_fold = folded && s.expanded().get_prefixed(crate::fold::KEY_PREFIX, id).is_some();
    let at_edge = |e: El| if moving_fold { e.ride_bottom(0.0) } else { e };
    if moving_fold {
        bubble = bubble.stretch_bottom().clip_y();
    }
    let mut face = match quotes {
        Some(quotes) if inline => bubble.pb(8.0).child(match_pending(quotes)),
        Some(cards) if !has_body => match_pending(cards.key("bubble")),
        Some(cards) if folded => bubble.w(342.0).child(words).child(at_edge(col().w_full().pb(12.0).fill(surface).child(cards))),
        Some(cards) => bubble.w(342.0).pb(12.0).child(words).child(cards),
        None if folded => bubble.child(words),
        None => bubble.pb(8.0).child(words),
    };
    if let Some(button) = menu {
        // The bubble's colour fades in over 16 pt behind the chevron, so words under the corner
        // never compete with it (`message-part.css:499-525`).
        // It stands at the end of the first line, on its right when that line reads left to right
        // and on its left when it reads right to left, so it never covers the prompt's first word.
        let (from, to) = if rtl { (fill, fill.alpha(0.0)) } else { (fill.alpha(0.0), fill) };
        let fade = el().key("menu-fade").w(16.0).h(20.0).linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, from), (1.0, to)]);
        let under = el().key("menu-under").size(20.0, 20.0).fill(fill).child(button);
        let corner = if rtl { row().pin(Some(MENU_INSET), Some(MENU_INSET), None, None).child(under).child(fade) } else { row().pin(None, Some(MENU_INSET), Some(MENU_INSET), None).child(fade).child(under) };
        let corner = corner.key("menu").unmirrored().dir(rune::Direction::Ltr).h(20.0).corners([4.0; 4]);
        face = face.child(if open || crate::style::hover_none() { corner.opacity(1.0).opacity_motion(INSTANT) } else { corner.group_opacity(0.0, 1.0) });
    }
    // A right-click anywhere on the bubble opens the chevron's menu, at the pointer.
    let face = crate::images::menu::on_message::<S>(face, session, id);
    let status = if position == PromptPosition::PendingTail { None } else { s.user_status(p, id) };
    let c = col()
        .w_full()
        .pt(over)
        .child(row().w_full().justify_end().child(row().w_frac(0.82).justify_end().child(face)));
    match status {
        Some(status) => {
            let act = row().key("actions").w_full().h(20.0).mt(8.0).justify_end().child(status);
            c.child(at_edge(act))
        }
        None => c,
    }
}

/// Keep the fade clear even without a Working lane. An expanded final prompt needs
/// enough room to scroll its last line clear of Show less; a pending caption
/// already supplies some of that space.
pub(super) fn fade_floor<S: TimelineHost>(s: &S, session: &str, specs: &super::Projection, lane: f32) -> f32 {
    let floor = crate::jump::fade(s, crate::jump::lane(true).max(lane));
    let mut tail = (0..specs.len()).rev().filter_map(|i| specs.get(i));
    let Some(last) = tail.next() else { return floor };
    let (row, extra) = if matches!(last.content, super::RowContent::PendingFooter) {
        (tail.next(), PENDING_H)
    } else {
        (Some(last), 0.0)
    };
    let Some(id) = row.and_then(|r| r.key.strip_prefix("u-")) else { return floor };
    if s.fold_user_messages() && s.expanded().get_prefixed(crate::fold::KEY_PREFIX, id).is_some() {
        floor.max(crate::jump::prompt_clearance(s, session) - extra)
    } else {
        floor
    }
}

const PENDING_H: f32 = 24.0;

/// Use the projected tail, which excludes delivered echoes and includes file-only steers.
pub(super) fn pending_tail(proj: &super::Projection) -> Option<&str> {
    let mut tail = (0..proj.len()).rev().filter_map(|i| proj.get(i));
    if !matches!(tail.next()?.content, super::RowContent::PendingFooter) { return None; }
    match &tail.next()?.content {
        super::RowContent::Pending { id, .. } | super::RowContent::UserImages { id, .. } => Some(id),
        _ => None,
    }
}

/// Dedicated right-aligned "Pending" row rendered once below all undelivered steers
/// (`RowContent::PendingFooter`). Presence enter/exit runs on the stable row root in `wrap.rs`
/// (rather than `Fades::pending_gate`) so the first steer fades `"Pending"` in as its rising
/// bubble clears the footer band, subsequent steers glide the already-mounted label smoothly down
/// at full opacity without blinking out, and delivery unmount fades it smoothly out.
pub fn pending_footer_row<S: TimelineHost>(s: &S, p: &Pal, id: Option<&str>) -> El {
    // The row owns the entry and exit. Changes inside the slot share a baseline
    // and never leave two different captions fading over each other.
    let label = id.and_then(|id| s.user_status(p, id)).unwrap_or_else(|| {
        text(opencode_i18n::t!("ui.message.pending")).key("pending").font(opencode_ui::style::UI_SMALL).color(p.faint)
    });
    row().key("pending-footer").w_full().pt(4.0).h(PENDING_H).justify_end().center_y()
        .instant_changes().child(label)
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
    !messages.iter().any(|m| matches!(m, Message::Assistant(a) if a.parts.iter().any(is_non_empty_text)))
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
    let Some(Message::Assistant(a)) = t.messages.get(message) else { return false };
    if a.parts.iter().rposition(is_non_empty_text) != Some(part) {
        return false;
    }
    let Some(next) = t.next_turn_boundary_from(message + 1) else { return false };
    no_assistant_text_in(&t.messages[message + 1..next])
}

/// Allocation-free predicate matching [`reply_hover`] for `RowContent::TurnText` memo keys.
pub(super) fn has_reply_hover(t: &Transcript, mi: usize, part: usize, live: bool, footer: bool) -> bool {
    footer || (!live && turn_footer_text(t, mi, part))
}

/// The hover group part `part` of message `mi` shares with its turn's tail, a row of its own,
/// as Desktop shows a footer while its text part is hovered: a finished turn's own
/// ([`settled_hover`]), or the running turn's ([`REPLY_HOVER`], `footer`: [`footer_text`]).
pub fn reply_hover(t: &Transcript, mi: usize, part: usize, live: bool, footer: bool) -> Option<String> {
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
    t.latest_copy_message(s.session_revert(&t.session), s.run_state(&t.session).is_running())
}

/// The footer's items after Copy (`text-part-meta`): the model's name (and a variant other
/// than default, with no separator), then how long the turn took, from its prompt to its last
/// finished step (`SessionTurn.duration`), as "1s" or "1m 5s", then its tokens per second
/// once every step has streamed (`SessionTurn.tokensPerSecond`), as "42.0 tok/s".
/// Relative age without falling back to a date (`relativeAge`, `relative-time.ts:29-45`, `opencode#67995`).
fn relative_age(at_ms: i64, now_ms: i64) -> String {
    use opencode_i18n::date::{Unit, relative};
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;
    const MONTH: i64 = 30 * DAY;
    const YEAR: i64 = 365 * DAY;
    let elapsed = (now_ms - at_ms).max(0);
    if elapsed < MINUTE {
        opencode_i18n::t!("ui.message.time.justNow").to_owned()
    } else if elapsed < HOUR {
        relative(-(elapsed / MINUTE), Unit::Minute)
    } else if elapsed < DAY {
        relative(-(elapsed / HOUR), Unit::Hour)
    } else if elapsed < WEEK {
        relative(-(elapsed / DAY), Unit::Day)
    } else if elapsed < MONTH {
        relative(-(elapsed / WEEK), Unit::Week)
    } else if elapsed < YEAR {
        relative(-(elapsed / MONTH).min(11), Unit::Month)
    } else {
        relative(-(elapsed / YEAR), Unit::Year)
    }
}

thread_local! {
    static ABS_CACHE: std::cell::RefCell<(i64, String, std::collections::HashMap<i64, String>)> =
        std::cell::RefCell::new((i64::MIN, String::new(), std::collections::HashMap::new()));
}

pub(super) fn rest_trim() {
    ABS_CACHE.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            g.2.clear();
            g.2.shrink_to_fit();
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    ABS_CACHE.with(|c| {
        c.try_borrow().map_or(0, |g| {
            let map = g.2.capacity().saturating_mul(std::mem::size_of::<i64>() + std::mem::size_of::<String>() + 1);
            let vals = g.2.values().fold(0usize, |a, s| a.saturating_add(s.capacity()));
            g.1.capacity().saturating_add(map).saturating_add(vals)
        })
    })
}

/// Sent-time tooltip on response duration (`SentTimeTooltip`, `message-content.tsx:130-163`, `opencode#67995`).
/// Caches formatted absolute timestamps per `(at_minute, now_minute, locale)` so repeated row/tail
/// builds within a minute skip `rune::LocalTime::at` (`localtime_r` / `tzsetwall_basic` on macOS)
/// while still picking up OS timezone changes at the next minute boundary.
fn sent_time_tooltip(at_ms: i64, now_ms: i64) -> String {
    let rel = relative_age(at_ms, now_ms);
    let at_min = at_ms.div_euclid(60_000);
    let now_min = now_ms.div_euclid(60_000);
    let locale_info = opencode_i18n::locale();
    let locale = locale_info.id();
    ABS_CACHE.with_borrow_mut(|(cached_min, cached_locale, map)| {
        if *cached_min != now_min || cached_locale != locale || (map.len() >= 1024 && !map.contains_key(&at_min)) {
            map.clear();
            *cached_min = now_min;
            if cached_locale != locale {
                cached_locale.clear();
                cached_locale.push_str(locale);
            }
        }
        let abs = map.entry(at_min).or_insert_with(|| {
            opencode_i18n::date::format(
                opencode_i18n::date::Style::MonthDayYearTime,
                crate::turn_errors::moment(rune::LocalTime::at(at_ms)),
            )
        });
        format!("{rel} \u{00b7} {abs}")
    })
}

struct TurnFooterFacts<'a> {
    narrow: bool,
    model: Option<&'a model::ModelRef>,
    duration: Option<(i64, i64)>,
    tps: Option<f64>,
}

fn turn_footer_facts(t: &Transcript, message: usize) -> TurnFooterFacts<'_> {
    let narrow = crate::style::narrow();
    // A narrow window leaves out the model (`message-content.tsx:1172`).
    let model = (!narrow)
        .then(|| {
            t.messages[..=message].iter().rev().find_map(|m| match m {
                Message::Assistant(a) => a.model.as_deref(),
                _ => None,
            })
        })
        .flatten()
        .filter(|m| !m.id.is_empty() || !m.provider.is_empty());
    let prompt = t.prev_turn_boundary_before(message);
    let started = prompt.and_then(|i| match &t.messages[i] {
        Message::User { id, .. } => model::user_created(id),
        _ => None,
    });
    let from = prompt.map_or(0, |i| i + 1);
    let first_step = t.messages[from..=message].iter().find_map(|m| match m {
        Message::Assistant(a) if a.created > 0 => Some(a.created),
        _ => None,
    });
    // The turn runs to the next prompt: its own last step's end, not the session's.
    let end = t.next_turn_boundary_from(message).unwrap_or(t.messages.len());
    let done = t.messages[from..end].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.completed.get(),
        _ => None,
    });
    let duration = done.zip(started.or(first_step)).map(|(done, since)| {
        (done, ((done - since).max(0) as f64 / 1000.0).round() as i64)
    });
    let last = t.messages[message..end].iter().rposition(|m| matches!(m, Message::Assistant(_))).map_or(message, |n| message + n);
    let tps = t.tokens_per_second(last);
    TurnFooterFacts { narrow, model, duration, tps }
}

/// Lightweight memo stamp for [`reply_meta`]: avoids formatting duration, tokens/sec, and
/// sent-time tooltip strings into a temporary `Vec` on every settled footer's memo hit.
pub(super) fn reply_meta_stamp<S: TimelineHost>(s: &S, t: &Transcript, message: usize) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let facts = turn_footer_facts(t, message);
    let mut h = DefaultHasher::new();
    facts.narrow.hash(&mut h);
    if let Some(m) = facts.model {
        (true, s.model_name(m), &m.variant).hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    if let Some((done, total)) = facts.duration {
        (true, total, (done > 0).then(|| (done, s.now_minute_ms()))).hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    facts.tps.map(f64::to_bits).hash(&mut h);
    h.finish()
}

pub(super) fn reply_meta<S: TimelineHost>(s: &S, t: &Transcript, message: usize) -> Vec<(String, bool, Option<String>)> {
    let facts = turn_footer_facts(t, message);
    let mut items = Vec::new();
    if let Some(m) = facts.model {
        items.push((s.model_name(m), false, None));
        if let Some(variant) = capitalize_variant(&m.variant) {
            items.push((variant, true, None));
        }
    }
    if let Some((done, total)) = facts.duration {
        let tip = (done > 0).then(|| sent_time_tooltip(done, s.now_minute_ms()));
        let label = if total < 60 {
            opencode_i18n::t!("ui.message.duration.seconds", count = opencode_i18n::integer(total))
        } else {
            opencode_i18n::t!("ui.message.duration.minutesSeconds", minutes = opencode_i18n::integer(total / 60), seconds = opencode_i18n::integer(total % 60))
        };
        items.push((label, false, tip));
    }
    // The turn's tokens per second through its last step (`session-timeline-row.tsx:550-564`), to
    // one decimal ("42.0 tok/s", `message-content.tsx:1204-1213`; the TUI's `toFixed(1)`,
    // `routes/session/index.tsx:2065-2067`).
    if let Some(tps) = facts.tps {
        items.push((opencode_i18n::t!("ui.message.tokensPerSecond", value = opencode_i18n::fraction_digits(tps, 1, 1)), false, None));
    }
    items
}

/// The Sources experiment's chip for the turn ending at `index`, when the experiment is on.
pub(crate) fn sources_of<S: TimelineHost>(s: &S, t: &Transcript, index: usize) -> Option<crate::sources_chip::Chip> {
    (s.knobs().get(&crate::knobs::SOURCES_ENABLED) > 0.5).then(|| crate::sources_chip::of(t, index)).flatten()
}

fn last_reply_part(message: &Message) -> Option<(usize, &model::ProseText)> {
    let Message::Assistant(a) = message else { return None };
    a.parts.iter().enumerate().rev().find_map(|(i, part)| match part {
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
    let Some((pi, text)) = last_reply_part(&t.messages[mi]) else { return gap };
    let epoch = t.text_append_proof(mi, pi).map(|p| p.epoch.get());
    text.with_str(|body| {
        let facts = super::row_height::reply_facts(body, epoch);
        if facts.code { gap.max(COPY_AT.1 + 16.0) } else { gap + facts.trim.round() }
    })
}

// ---------------------------------------------------------------------------------------------
// Markdown

pub fn markdown_view<S: TimelineHost>(p: &Pal, src: &str, fade: f32, streaming: bool) -> El {
    markdown_tinted::<S>(p, src, fade, streaming, p.text, crate::style::content_w())
}

/// Resolved top-level row container geometry and `MarkdownStyle` for a reply segment.
fn table_bleed_style<S: TimelineHost>(s: &S, p: &Pal, body: &str, allow_bleed: bool, scan: Option<super::row_height::TextScan>) -> (rune_kit::MarkdownStyle, bool, f32, f32) {
    use opencode_ui::readability::{TableWidth, table_width};
    use super::row_height::{FLAG_FENCE, FLAG_INDENT_FENCE, FLAG_MATH, FLAG_MERMAID, FLAG_PIPE};
    let col_w = crate::style::content_w().max(0.0);
    let tw = table_width();
    let may_pipe = scan.is_none_or(|sc| sc.has(FLAG_PIPE));
    if allow_bleed && tw != TableWidth::Column && may_pipe && super::group_hash::may_have_table(body) {
        let avail_w = crate::genui::pane_width(s);
        if avail_w > col_w {
            let measure = if p.readable { col_w.min(560.0) } else { col_w };
            return match tw {
                TableWidth::BleedRight => {
                    let gutter = (avail_w - col_w) * 0.5;
                    let style = markdown_style(p, p.text, col_w + gutter).prose_width(measure).diagram_max_width(col_w);
                    (style, false, avail_w, gutter)
                }
                TableWidth::BleedSymmetric => {
                    let style = markdown_style(p, p.text, avail_w).prose_width(measure).prose_center(true).diagram_max_width(col_w);
                    (style, false, avail_w, 0.0)
                }
                TableWidth::Column => unreachable!(),
            };
        }
    }
    let (width, bool_code_ov) = match scan {
        Some(sc) if !sc.has(FLAG_PIPE) && !sc.has(FLAG_MATH) => {
            if !sc.has(FLAG_FENCE) { (crate::style::content_w(), false) }
            else if sc.has(FLAG_INDENT_FENCE) { (crate::genui::width(s), false) }
            else if sc.has(FLAG_MERMAID) { (crate::genui::diagram_width(s), false) }
            else { (crate::style::content_w(), true) }
        }
        _ => super::group_hash::markdown_width(s, body),
    };
    (markdown_style(p, p.text, width), bool_code_ov, col_w, 0.0)
}

/// A reply's markdown, `message` being the reply it is: a right-click on it (or on one of its
/// images) opens the reply's menu.
/// `prompt` is the direction of the prompt the reply answers, which it reads in until its own
/// words arrive.
#[allow(clippy::too_many_arguments)]
pub(crate) fn markdown_view_find_in<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, src: &str, fade: f32, streaming: bool, message: Option<&str>, prompt: Option<rune::Direction>) -> El {
    markdown_view_inner(s, p, session, row_key, src, fade, streaming, message, prompt, None, None, &[], None).0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn markdown_view_top<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, src: &str, fade: f32, streaming: bool, part: (&str, usize), prompt: Option<rune::Direction>, scan: Option<super::row_height::TextScan>, media_skip: &[String], stream_key: Option<rune_kit::markdown::StreamSourceKey>) -> (El, f32, f32) {
    markdown_view_inner(s, p, session, row_key, src, fade, streaming, Some(part.0), prompt, Some(part.1), scan, media_skip, stream_key)
}

#[allow(clippy::too_many_arguments)]
fn markdown_view_inner<S: TimelineHost>(s: &S, p: &Pal, session: &str, row_key: &str, src: &str, fade: f32, streaming: bool, message: Option<&str>, prompt: Option<rune::Direction>, text_part: Option<usize>, scan: Option<super::row_height::TextScan>, media_skip: &[String], stream_key: Option<rune_kit::markdown::StreamSourceKey>) -> (El, f32, f32) {
    use super::row_height::{FLAG_SES, FLAG_TICK, FLAG_VIDEO};
    // Session ids read as chips, except while Find marks the text as written.
    let hits = s.find_row_hits(row_key);
    let chips = if hits.is_none() && scan.is_none_or(|sc| sc.has(FLAG_SES)) { crate::session_chips::chips(s, src) } else { None };
    let tips = if chips.is_some() { crate::session_chips::tips(s, src) } else { Vec::new() };
    let src = chips.as_deref().unwrap_or(src);
    let scan = if chips.is_some() { None } else { scan };
    let stream_key = if chips.is_some() { None } else { stream_key };
    let links = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_TICK)) { s.code_links(session, src, false) } else { None };
    let col_w = crate::style::content_w().max(0.0);
    let msg_rc: Option<std::rc::Rc<str>> = message.map(std::rc::Rc::from);
    let make_media = || Some(crate::images::markdown::MdMedia { message: msg_rc.clone(), scope: Some(std::rc::Rc::from(row_key)), ..crate::images::md_media(s, session) });
    let hints = scan.map(super::row_height::TextScan::markdown_hints);
    let animate = crate::style::streaming_motion(s);
    // A reply with a ```ui outline in it draws it as parts (`genui`); any other takes this path.
    let render = |body: &str, section_hits, highlights| -> (El, f32, f32) {
        let whole_fade = || {
            if streaming && let Some((id, part)) = message.zip(text_part) {
                s.line_hold().document_fade(session, id, part, false, fade)
            } else { fade }
        };
        if scan.is_none_or(|sc| super::row_build::scan_may_have_ui(sc, streaming, body))
            && let Some(view) = crate::genui::reply(s, p, session, row_key, body, whole_fade, streaming, section_hits, &tips, links.clone())
        {
            return (view, col_w, 0.0);
        }
        let (style, bool_code_ov, row_max_w, row_pl) = table_bleed_style(s, p, body, text_part.is_some(), scan);
        if streaming && section_hits.is_none()
            && let Some(split_el) = super::stream_prefix::try_render_split(
                s, p, session, row_key, body, fade, animate, message, prompt, scan, &tips, stream_key,
                &style, bool_code_ov, row_max_w, row_pl, msg_rc.as_ref(), &make_media,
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
        let wrap = crate::style::CodeWrap::of(s, row_key)
            .with_overflow_frame(bool_code_ov.then(|| crate::genui::column_frame_key(s)).flatten());
        let el = crate::style::markdown_styled_wrap_scanned::<S, _>(
            p, body, fade, streaming, animate, style, highlights, crate::copied::current(s),
            msg_rc.clone(), make_media, &tips, prompt, links.clone(), wrap, hints, stream_key,
        );
        (el, row_max_w, row_pl)
    };
    let media = std::cell::OnceCell::new();
    let render_seg = |tag: char, range: std::ops::Range<usize>, suffix: &str| -> El {
        let marks = crate::genui::hits_in(hits, &range);
        let active = marks.iter().position(|(_, _, on)| *on);
        let ranges: Vec<_> = marks.iter().map(|(_, m, _)| m.clone()).collect();
        let highlights = marks.iter().map(|(i, m, on)| (m.as_slice(), crate::style::markdown_mark(p, *i, *on))).collect();
        let owned;
        let segment = if suffix.is_empty() { &src[range.clone()] } else { owned = format!("{}{suffix}", &src[range.clone()]); owned.as_str() };
        let seg_scope = format!("{row_key}-{tag}-{}", range.start);
        if let Some(view) = crate::genui::reply(s, p, session, &seg_scope, segment, || fade, streaming, hits.map(|_| (ranges.as_slice(), active)), &tips, links.clone()) {
            return view;
        }
        let (width, bool_code_ov) = super::group_hash::markdown_width(s, segment);
        let wrap = crate::style::CodeWrap::of(s, &seg_scope)
            .with_overflow_frame(bool_code_ov.then(|| crate::genui::column_frame_key(s)).flatten());
        crate::style::markdown_styled_wrap_scanned::<S, _>(
            p, segment, fade, streaming, animate, markdown_style(p, p.text, width), highlights,
            crate::copied::current(s), msg_rc.clone(), || media.get_or_init(&make_media).clone(),
            &tips, prompt, links.clone(), wrap, None, None,
        )
    };
    let video_el = if !streaming && scan.is_none_or(|sc| sc.has(FLAG_VIDEO)) {
        crate::video::reply(s, p, session, row_key, src, streaming, |range, suffix| render_seg('v', range, suffix))
    } else {
        None
    };
    let media_el = if video_el.is_none()
        && !streaming
        && s.transcript_media()
        && scan.is_none_or(|sc| sc.has(FLAG_TICK))
    {
        let cfg = crate::media::Config::read(true, s.knobs());
        crate::media::gallery::reply_markdown(s, p, session, row_key, src, &cfg, media_skip, message, col_w, |range, suffix| render_seg('m', range, suffix))
    } else {
        None
    };
    let (el, row_max_w, row_pl) = video_el
        .or(media_el)
        .map_or_else(|| render(src, hits, s.find_markdown_highlights(p, row_key)), |v| (v, col_w, 0.0));
    let el = match message {
        Some(id) => crate::images::menu::on_message::<S>(el, "", id),
        None => el,
    };
    (el, row_max_w, row_pl)
}
