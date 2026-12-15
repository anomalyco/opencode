//! Non-generic user-bubble assembly, reply metadata formatting, and table-bleed geometry
//! outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{self, Message, Transcript};
use rune::{Color, El, col, el, row, text};

use super::{MENU_INSET, PENDING_H, markdown_style};
use crate::palette::Pal;
use crate::style::INSTANT;

pub(super) struct BubbleChrome {
    pub(super) bubble: El,
    pub(super) fill: Color,
    pub(super) surface: Color,
}

#[inline(never)]
pub(super) fn user_bubble_shell(
    p: &Pal,
    pending: bool,
    above: bool,
    below: bool,
    glow: f32,
) -> BubbleChrome {
    let (top, end) = (
        if above { 4.0 } else { 10.0 },
        if below { 4.0 } else { 10.0 },
    );
    let fill = if pending { p.layer1 } else { p.layer2 };
    let mut bubble = col()
        .key("bubble")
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
            el().key("glow")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .corners([10.0, top, end, 10.0])
                .fill(lift.alpha(0.1))
                .opacity(glow)
                .opacity_motion(INSTANT),
        );
    }
    let base_surface = opencode_ui::palette::flat(fill, p.bg_base);
    let surface = if glow > 0.0 {
        opencode_ui::palette::flat(p.lift.alpha(0.1 * glow), base_surface)
    } else {
        base_surface
    };
    BubbleChrome {
        bubble,
        fill,
        surface,
    }
}

#[inline(never)]
pub(super) fn wrap_inline_quotes(
    words: El,
    quotes: Option<El>,
    inline: bool,
    has_body: bool,
) -> (El, Option<El>) {
    // Inline quotes follow the words inside the fold, 8 pt under them, so Collapse long messages
    // folds the whole bubble; without words they give the message a bubble of its own
    // (`message-content.tsx` `renderBody`, `bubble`).
    if inline && has_body {
        (
            col()
                .key("body")
                .min_w(0.0)
                .child(words)
                .children(quotes.map(|q| q.mt(8.0))),
            None,
        )
    } else {
        (words, quotes)
    }
}

#[inline(never)]
pub(super) fn match_pending_el(e: El, pending: bool, session: &str, id: &str, rtl: bool) -> El {
    if pending && !session.is_empty() && !rtl {
        e.matched(format!("pending-words-{session}-{id}"))
            .matched_crop()
            .matched_motion(opencode_ui::roll::SLIDE)
    } else {
        e
    }
}

pub(super) struct BubbleFinish<'a> {
    pub(super) session: &'a str,
    pub(super) id: &'a str,
    pub(super) fill: Color,
    pub(super) surface: Color,
    pub(super) pending: bool,
    pub(super) rtl: bool,
    pub(super) inline: bool,
    pub(super) has_body: bool,
    pub(super) folded: bool,
    pub(super) moving_fold: bool,
    pub(super) menu_open: bool,
}

#[inline(never)]
pub(super) fn build_bubble_face(
    mut bubble: El,
    words: El,
    quotes: Option<El>,
    menu: Option<El>,
    f: BubbleFinish<'_>,
) -> El {
    let at_edge = |e: El| if f.moving_fold { e.ride_bottom(0.0) } else { e };
    if f.moving_fold {
        bubble = bubble.stretch_bottom().clip_y();
    }
    let mut face = match quotes {
        Some(quotes) if f.inline => bubble
            .pb(8.0)
            .child(match_pending_el(quotes, f.pending, f.session, f.id, f.rtl)),
        Some(cards) if !f.has_body => {
            match_pending_el(cards.key("bubble"), f.pending, f.session, f.id, f.rtl)
        }
        Some(cards) if f.folded => bubble.w(342.0).child(words).child(at_edge(
            col().w_full().pb(12.0).fill(f.surface).child(cards),
        )),
        Some(cards) => bubble.w(342.0).pb(12.0).child(words).child(cards),
        None if f.folded => bubble.child(words),
        None => bubble.pb(8.0).child(words),
    };
    if let Some(button) = menu {
        // The bubble's colour fades in over 16 pt behind the chevron, so words under the corner
        // never compete with it (`message-part.css:499-525`).
        // It stands at the end of the first line, on its right when that line reads left to right
        // and on its left when it reads right to left, so it never covers the prompt's first word.
        let (from, to) = if f.rtl {
            (f.fill, f.fill.alpha(0.0))
        } else {
            (f.fill.alpha(0.0), f.fill)
        };
        let fade = el()
            .key("menu-fade")
            .w(16.0)
            .h(20.0)
            .linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, from), (1.0, to)]);
        let under = el()
            .key("menu-under")
            .size(20.0, 20.0)
            .fill(f.fill)
            .child(button);
        let corner = if f.rtl {
            row()
                .pin(Some(MENU_INSET), Some(MENU_INSET), None, None)
                .child(under)
                .child(fade)
        } else {
            row()
                .pin(None, Some(MENU_INSET), Some(MENU_INSET), None)
                .child(fade)
                .child(under)
        };
        let corner = corner
            .key("menu")
            .unmirrored()
            .dir(rune::Direction::Ltr)
            .h(20.0)
            .corners([4.0; 4]);
        face = face.child(if f.menu_open || crate::style::hover_none() {
            corner.opacity(1.0).opacity_motion(INSTANT)
        } else {
            corner.group_opacity(0.0, 1.0)
        });
    }
    face
}

#[inline(never)]
pub(super) fn wrap_bubble_row(
    face: El,
    status: Option<El>,
    sent: Option<El>,
    over: f32,
    moving_fold: bool,
) -> El {
    // A column sizes the bubble to its longest wrapped line instead of
    // shrinking the unwrapped text to the width limit.
    let mut lane = col()
        .w_frac(0.82)
        .max_w(crate::style::bubble_max())
        .self_end()
        .items_end()
        .child(face.max_w_frac(1.0));
    // The sent time hangs in the room under the bubble (`rhythm::L`), out of flow, so showing it
    // never moves a row; a status (Failed to send) takes its place.
    if let Some(sent) = sent.filter(|_| status.is_none() && !moving_fold) {
        lane = lane.child(sent.pin(None, None, Some(0.0), Some(-(SENT_GAP + SENT_H))));
    }
    let c = col().w_full().pt(over).child(lane);
    match status {
        Some(status) => {
            let act = row()
                .key("actions")
                .w_full()
                .h(20.0)
                .mt(8.0)
                .justify_end()
                .child(status);
            c.child(if moving_fold {
                act.ride_bottom(0.0)
            } else {
                act
            })
        }
        None => c,
    }
}

/// Room between a bubble's bottom edge and its sent time, and the time's lane (the reply footer's
/// 20 pt), which together leave the next row's text 6 pt of the 32 pt gap.
const SENT_GAP: f32 = 6.0;
const SENT_H: f32 = 20.0;

/// A prompt's sent time ("Today, 6:03 AM"), faint like a reply's "Model · 1s" footer and, like it,
/// shown while the bubble is hovered: `hover` is the group the bubble shares.
pub(super) fn sent_meta(p: &Pal, label: String, hover: String) -> El {
    let item = text(label).key("sent").font(super::META).color(p.faint);
    row()
        .key("sent-meta")
        .h(SENT_H)
        .center_y()
        .a11y_hidden()
        .hover_group_shared(hover)
        .hover_motion(INSTANT, INSTANT)
        .child(crate::style::hover_reveal(item))
}

#[inline(never)]
pub(super) fn pending_footer_row_inner(p: &Pal, status: Option<El>) -> El {
    // The row owns the entry and exit. Changes inside the slot share a baseline
    // and never leave two different captions fading over each other.
    let label = status.unwrap_or_else(|| {
        text(opencode_i18n::t!("ui.message.pending"))
            .key("pending")
            .font(opencode_ui::style::UI_SMALL)
            .color(p.faint)
    });
    row()
        .key("pending-footer")
        .w_full()
        .pt(4.0)
        .h(PENDING_H)
        .justify_end()
        .center_y()
        .instant_changes()
        .child(label)
}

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
    /// [`sent_label`]'s labels by sent minute, for one `now` minute and locale (as `ABS_CACHE`).
    static SENT_CACHE: std::cell::RefCell<(i64, String, std::collections::HashMap<i64, String>)> =
        std::cell::RefCell::new((i64::MIN, String::new(), std::collections::HashMap::new()));
}

pub(super) fn rest_trim() {
    for cache in [&ABS_CACHE, &SENT_CACHE] {
        cache.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                g.2.clear();
                g.2.shrink_to_fit();
            }
        });
    }
}

pub(super) fn cache_bytes() -> usize {
    [&ABS_CACHE, &SENT_CACHE]
        .into_iter()
        .map(|cache| {
            cache.with(|c| {
                c.try_borrow().map_or(0, |g| {
                    let map = g.2.capacity().saturating_mul(
                        std::mem::size_of::<i64>() + std::mem::size_of::<String>() + 1,
                    );
                    let vals =
                        g.2.values()
                            .fold(0usize, |a, s| a.saturating_add(s.capacity()));
                    g.1.capacity().saturating_add(map).saturating_add(vals)
                })
            })
        })
        .fold(0usize, usize::saturating_add)
}

/// When user message `id` was sent, as its menu names it (`message-content.tsx:313-336`): "Today,
/// 6:03 AM" or "Yesterday, …" by the local calendar, then "Nov 7, 6:03 AM" this year, then
/// "Nov 7, 2025, 6:03 AM". `now` is the app's clock (ms). Cached per `(sent minute, now minute,
/// locale)` so a timeline build skips `rune::LocalTime::at` for prompts it already labelled.
pub(super) fn sent_label(id: &str, now: i64) -> Option<String> {
    let ms = opencode_kit::mention::user_created(id).or_else(|| {
        let hex = id.strip_prefix("msg_")?.get(..12)?;
        u64::from_str_radix(hex, 16)
            .ok()
            .map(|v| (v >> 12) as i64)
            .filter(|&v| v > 1_500_000_000_000)
    })?;
    let (at_min, now_min) = (ms.div_euclid(60_000), now.div_euclid(60_000));
    let locale = opencode_i18n::locale().id();
    Some(
        SENT_CACHE.with_borrow_mut(|(cached_min, cached_locale, map)| {
            if *cached_min != now_min
                || cached_locale != locale
                || (map.len() >= 1024 && !map.contains_key(&at_min))
            {
                map.clear();
                *cached_min = now_min;
                if cached_locale != locale {
                    cached_locale.clear();
                    cached_locale.push_str(locale);
                }
            }
            map.entry(at_min)
                .or_insert_with(|| format_sent(ms, now))
                .clone()
        }),
    )
}

fn format_sent(ms: i64, now: i64) -> String {
    use opencode_i18n::date::{self, Style};
    let (sent, today) = (
        crate::turn_errors::moment(rune::LocalTime::at(ms)),
        crate::turn_errors::moment(rune::LocalTime::at(now)),
    );
    let days = today.days() - sent.days();
    // Today and Yesterday as `RelativeTimeFormat` names them, capitalised.
    if let Some(day) = date::relative_day(-days).filter(|_| days >= 0) {
        let mut word = day.chars();
        let first = word
            .next()
            .map(|c| c.to_uppercase().collect::<String>())
            .unwrap_or_default();
        return format!(
            "{first}{}, {}",
            word.as_str(),
            date::format(Style::Time, sent)
        );
    }
    date::format(
        if sent.year == today.year {
            Style::MonthDayTime
        } else {
            Style::DateTime
        },
        sent,
    )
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
        if *cached_min != now_min
            || cached_locale != locale
            || (map.len() >= 1024 && !map.contains_key(&at_min))
        {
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

pub(super) struct TurnFooterFacts<'a> {
    pub(super) narrow: bool,
    pub(super) model: Option<&'a model::ModelRef>,
    pub(super) duration: Option<(i64, i64)>,
    pub(super) tps: Option<f64>,
}

#[inline(never)]
pub(super) fn turn_footer_facts(t: &Transcript, message: usize) -> TurnFooterFacts<'_> {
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
    let end = t
        .next_turn_boundary_from(message)
        .unwrap_or(t.messages.len());
    let done = t.messages[from..end].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.completed.get(),
        _ => None,
    });
    let duration = done
        .zip(started.or(first_step))
        .map(|(done, since)| (done, ((done - since).max(0) as f64 / 1000.0).round() as i64));
    let last = t.messages[message..end]
        .iter()
        .rposition(|m| matches!(m, Message::Assistant(_)))
        .map_or(message, |n| message + n);
    let tps = t.tokens_per_second(last);
    TurnFooterFacts {
        narrow,
        model,
        duration,
        tps,
    }
}

fn capitalize_variant(variant: &str) -> Option<String> {
    (!variant.is_empty() && variant != "default").then(|| {
        let mut v = variant.chars();
        v.next()
            .map(|c| c.to_uppercase().chain(v).collect())
            .unwrap_or_default()
    })
}

#[inline(never)]
pub(super) fn hash_reply_meta(
    facts: &TurnFooterFacts<'_>,
    model_name: Option<String>,
    now_min: Option<i64>,
) -> u64 {
    let mut h = DefaultHasher::new();
    facts.narrow.hash(&mut h);
    if let Some(m) = facts.model {
        (true, model_name.unwrap_or_default(), &m.variant).hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    if let Some((done, total)) = facts.duration {
        (
            true,
            total,
            (done > 0).then(|| (done, now_min.unwrap_or(0))),
        )
            .hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    facts.tps.map(f64::to_bits).hash(&mut h);
    h.finish()
}

#[inline(never)]
pub(super) fn build_reply_meta(
    facts: &TurnFooterFacts<'_>,
    model_name: Option<String>,
    now_min: Option<i64>,
) -> Vec<(String, bool, Option<String>)> {
    let mut items = Vec::new();
    if let Some(m) = facts.model {
        items.push((model_name.unwrap_or_default(), false, None));
        if let Some(variant) = capitalize_variant(&m.variant) {
            items.push((variant, true, None));
        }
    }
    if let Some((done, total)) = facts.duration {
        let tip = (done > 0).then(|| sent_time_tooltip(done, now_min.unwrap_or(0)));
        let label = if total < 60 {
            opencode_i18n::t!(
                "ui.message.duration.seconds",
                count = opencode_i18n::integer(total)
            )
        } else {
            opencode_i18n::t!(
                "ui.message.duration.minutesSeconds",
                minutes = opencode_i18n::integer(total / 60),
                seconds = opencode_i18n::integer(total % 60)
            )
        };
        items.push((label, false, tip));
    }
    // The turn's tokens per second through its last step (`session-timeline-row.tsx:550-564`), to
    // one decimal ("42.0 tok/s", `message-content.tsx:1204-1213`; the TUI's `toFixed(1)`,
    // `routes/session/index.tsx:2065-2067`).
    if let Some(tps) = facts.tps {
        items.push((
            opencode_i18n::t!(
                "ui.message.tokensPerSecond",
                value = opencode_i18n::fraction_digits(tps, 1, 1)
            ),
            false,
            None,
        ));
    }
    items
}

#[inline(never)]
pub(super) fn bleed_style_for(
    p: &Pal,
    tw: opencode_ui::readability::TableWidth,
    col_w: f32,
    avail_w: f32,
) -> Option<(rune_kit::MarkdownStyle, bool, f32, f32)> {
    use opencode_ui::readability::TableWidth;
    if avail_w <= col_w {
        return None;
    }
    let measure = if p.readable { col_w.min(560.0) } else { col_w };
    match tw {
        TableWidth::BleedRight => {
            let gutter = (avail_w - col_w) * 0.5;
            let style = markdown_style(p, p.text, col_w + gutter)
                .prose_width(measure)
                .diagram_max_width(col_w);
            Some((style, false, avail_w, gutter))
        }
        TableWidth::BleedSymmetric => {
            let style = markdown_style(p, p.text, avail_w)
                .prose_width(measure)
                .prose_center(true)
                .diagram_max_width(col_w);
            Some((style, false, avail_w, 0.0))
        }
        TableWidth::Column => None,
    }
}
