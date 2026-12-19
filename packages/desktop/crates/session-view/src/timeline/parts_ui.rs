//! Non-generic user-bubble assembly, reply metadata formatting, and table-bleed geometry
//! outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{self, Message, Transcript};
use rune::{Color, El, col, el, row, text};

use super::{PENDING_H, markdown_style};
use crate::palette::Pal;
use crate::style::INSTANT;

pub(super) struct BubbleChrome {
    pub(super) bubble: El,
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
        .hover_group_focus();
        // The bubble stays in the timeline's direction, so its tightened corners always face the
        // timeline's outer wall; its lines read their own way inside it (`dir_by_paragraph`).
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
    BubbleChrome { bubble, surface }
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
    pub(super) surface: Color,
    pub(super) pending: bool,
    pub(super) rtl: bool,
    pub(super) inline: bool,
    pub(super) has_body: bool,
    pub(super) folded: bool,
    pub(super) moving_fold: bool,
}

#[inline(never)]
pub(super) fn build_bubble_face(
    mut bubble: El,
    words: El,
    quotes: Option<El>,
    f: BubbleFinish<'_>,
) -> El {
    let at_edge = |e: El| if f.moving_fold { e.ride_bottom(0.0) } else { e };
    if f.moving_fold {
        bubble = bubble.stretch_bottom().clip_y();
    }
    match quotes {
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
    }
}

#[inline(never)]
pub(super) fn wrap_bubble_row(
    face: El,
    status: Option<El>,
    footer: Option<El>,
    over: f32,
    moving_fold: bool,
    definite_width: bool,
) -> El {
    // A column sizes the bubble to its longest wrapped line instead of shrinking unwrapped text to
    // the width limit. Block-level Markdown uses a horizontal row so `rune-layout` resolves `face`
    // to a definite width before measuring its height, preventing underestimated bubble heights
    // when a list item or blockquote contains a wide `scroll_x()` code block or table.
    let bubble = if definite_width {
        row()
            .w_full()
            .justify_end()
            .child(face.max_w_frac(1.0).shrink())
    } else {
        face.max_w_frac(1.0)
    };
    let mut lane = col()
        .w_frac(0.82)
        .max_w(crate::style::bubble_max())
        .self_end()
        .items_end()
        .child(bubble);
    // Use the existing space before the reply. The footer must not size the bubble or its row.
    if let Some(footer) = footer.filter(|_| status.is_none()) {
        lane = lane.child(if moving_fold { footer.ride_bottom(0.0) } else { footer });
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

/// Share the hover target across the run and the space from the last bubble to the buttons.
#[allow(clippy::too_many_arguments)]
pub(super) fn prompt_footer(
    p: &Pal,
    copy: Option<El>,
    actions: Option<El>,
    sent: Option<String>,
    agent: Option<String>,
    hover: String,
    open: bool,
    compact: bool,
) -> Option<El> {
    use super::super::rhythm;
    if copy.is_none() && actions.is_none() && sent.is_none() && agent.is_none() {
        return None;
    }
    let meta = {
        let mut meta = row()
            .key("prompt-meta")
            .h(crate::working::COPY)
            .gap(4.0)
            .center_y()
            .ml(4.0)
            .a11y_hidden();
        let mut any = false;
        if let Some(label) = agent {
            meta = meta.child(text(label).key("agent").font(super::META).color(p.faint));
            any = true;
        }
        if let Some(label) = sent {
            if any {
                meta = meta.child(text("\u{00b7}").key("sep").font(super::META).color(p.faint));
            }
            meta = meta.child(text(label).key("sent").font(super::META).color(p.faint));
            any = true;
        }
        any.then_some(meta)
    };
    let items = row()
        .key("prompt-footer-items")
        .h(crate::working::COPY)
        .gap(4.0)
        .center_y()
        .children(copy)
        .children(actions)
        .children(meta);
    let items = if open || crate::style::hover_none() {
        items.opacity(1.0).opacity_motion(INSTANT)
    } else {
        items.group_opacity(0.0, 1.0)
    };
    // Center the controls in the existing gap, clipping button fills at the next file card.
    let room = if compact { rhythm::S } else { rhythm::L };
    Some(
        row()
            .key("prompt-footer")
            .pin(None, None, Some(0.0), Some(-room))
            .h(room)
            .clip_y()
            .center_y()
            .hover_group_shared(hover)
            .child(items),
    )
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

type TimeCache = (i64, String, rustc_hash::FxHashMap<i64, String>, bool);

thread_local! {
    static ABS_CACHE: std::cell::RefCell<TimeCache> =
        std::cell::RefCell::new((i64::MIN, String::new(), rustc_hash::FxHashMap::default(), false));
    /// [`sent_label`]'s labels by sent minute, for one `now` minute, locale, and hour cycle (as `ABS_CACHE`).
    static SENT_CACHE: std::cell::RefCell<TimeCache> =
        std::cell::RefCell::new((i64::MIN, String::new(), rustc_hash::FxHashMap::default(), false));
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
    let ms = opencode_kit::mention::user_created(id)
        .or_else(|| model::user_created(id).filter(|&at| at > 0))?;
    let (at_min, now_min) = (ms.div_euclid(60_000), now.div_euclid(60_000));
    let locale = opencode_i18n::locale().id();
    let use_24h = opencode_i18n::date::uses_24_hour();
    Some(
        SENT_CACHE.with_borrow_mut(|(cached_min, cached_locale, map, cached_24h)| {
            if *cached_min != now_min
                || *cached_24h != use_24h
                || cached_locale != locale
                || (map.len() >= 1024 && !map.contains_key(&at_min))
            {
                map.clear();
                *cached_min = now_min;
                *cached_24h = use_24h;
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
    let use_24h = opencode_i18n::date::uses_24_hour();
    ABS_CACHE.with_borrow_mut(|(cached_min, cached_locale, map, cached_24h)| {
        if *cached_min != now_min
            || *cached_24h != use_24h
            || cached_locale != locale
            || (map.len() >= 1024 && !map.contains_key(&at_min))
        {
            map.clear();
            *cached_min = now_min;
            *cached_24h = use_24h;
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
    pub(super) agent: Option<&'a str>,
    pub(super) model: Option<&'a model::ModelRef>,
    pub(super) duration: Option<(i64, i64)>,
    pub(super) tps: Option<f64>,
}

/// The agent name metadata shows, as v2.4.x's `agent-label.ts`: first letter uppercased.
pub(super) fn agent_label(agent: Option<&str>) -> Option<String> {
    agent.filter(|a| !a.is_empty()).map(model::capitalize)
}

/// The agent on the turn's last assistant reply, if any.
#[inline(never)]
pub(crate) fn footer_reply_agent(t: &Transcript, ri: usize, narrow: bool) -> Option<&str> {
    let from = t.prev_turn_boundary_before(ri).map_or(0, |i| i + 1);
    (!narrow).then(|| t.messages[from..=ri].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.agent.as_deref().filter(|a| !a.is_empty()), _ => None,
    })).flatten()
}

/// The agent a prompt's footer names: the turn's last reply agent, else the agent its metadata
/// carries, else the latest agent selected before it (`indexUserContext`, `message-content.tsx`).
pub(super) fn user_agent_label(t: &Transcript, id: &str) -> Option<String> {
    let index = t.hot_index_of(id)?;
    let end = t.next_turn_boundary_from(index + 1).unwrap_or(t.messages.len());
    let reply = t.messages[index + 1..end].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.agent.as_deref().filter(|a| !a.is_empty()),
        _ => None,
    });
    if let Some(agent) = reply {
        return agent_label(Some(agent));
    }
    if let Some(agent) = model::user_agent(id) {
        return agent_label(Some(agent.as_str()));
    }
    let prior = t.messages[..index].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.agent.as_deref().filter(|a| !a.is_empty()),
        Message::Notice(n) => match &n.kind {
            model::NoticeKind::Agent { agent, .. } => Some(agent.as_str()).filter(|a| !a.is_empty()),
            _ => None,
        },
        _ => None,
    });
    agent_label(prior)
}

#[inline(never)]
pub(super) fn turn_footer_facts(t: &Transcript, message: usize) -> TurnFooterFacts<'_> {
    let narrow = crate::style::narrow();
    let prompt = t.prev_turn_boundary_before(message);
    let from = prompt.map_or(0, |i| i + 1);
    // A narrow window leaves out the agent and model (`message-content.tsx:1172`).
    let agent = footer_reply_agent(t, message, narrow);
    let model = (!narrow)
        .then(|| {
            t.messages[..=message].iter().rev().find_map(|m| match m {
                Message::Assistant(a) => a.model.as_deref(),
                _ => None,
            })
        })
        .flatten()
        .filter(|m| !m.id.is_empty() || !m.provider.is_empty());
    let started = prompt.and_then(|i| match &t.messages[i] {
        Message::User { id, .. } => model::user_created(id),
        _ => None,
    });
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
        agent,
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
    facts.agent.hash(&mut h);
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
    if let Some(agent) = agent_label(facts.agent) {
        items.push((agent, false, None));
    }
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

/// Matches `opencode_ui::style::markdown_style`'s High-readability prose measure cap.
const READABLE_PROSE_W: f32 = 560.0;

/// Maximum trailing-gutter breakout allowed before `TableBleed::EndFirst` centers a table.
const AUTO_END_BLEED_CAP: f32 = 424.0;
/// Maximum rescue width for dense wide tables under `TableColumns::Optimal`.
const AUTO_RESCUE_MAX_W: f32 = 1440.0;

/// Whether top-level reply tables may break out of `col_w` under `tw`.
#[inline]
pub(super) fn can_bleed(_p: &Pal, tw: opencode_ui::readability::TableWidth, _col_w: f32) -> bool {
    tw != opencode_ui::readability::TableWidth::Column
}

#[inline(never)]
pub(super) fn bleed_style_for(
    p: &Pal,
    tw: opencode_ui::readability::TableWidth,
    col_w: f32,
    avail_w: f32,
) -> Option<(rune_kit::MarkdownStyle, bool, f32, f32)> {
    use opencode_ui::readability::TableWidth;
    if avail_w <= col_w || !can_bleed(p, tw, col_w) {
        return None;
    }
    let measure = if p.readable { col_w.min(READABLE_PROSE_W) } else { col_w };
    let centered = |cap: f32, bleed: rune_kit::TableBleed| {
        let bleed_w = avail_w.min(cap);
        let mut style = markdown_style(p, p.text, bleed_w)
            .prose_width(col_w)
            .prose_center(true)
            .table_bleed(bleed)
            .diagram_max_width(col_w);
        if measure < col_w {
            style = style.prose_text_width(measure);
        }
        // Return `cap` as `row_max_w` so `col().w_full().max_w(cap)` tracks exact `pane_w - sides`
        // continuously during live resize while the solver still receives 4 pt bucketed `bleed_w`.
        (style, false, cap, 0.0)
    };
    match tw {
        TableWidth::BleedRight => {
            let gutter = (avail_w - col_w) * 0.5;
            let style = markdown_style(p, p.text, col_w + gutter)
                .prose_width(measure)
                .diagram_max_width(col_w);
            Some((style, false, avail_w, gutter))
        }
        TableWidth::BleedSymmetric => {
            // Normal tables stay capped at 1120 pt (via Rune's `STD_BLEED_MAX` under Optimal),
            // while dense wide tables keep the 1440 pt centered rescue on ultrawide panes.
            let is_opt = opencode_ui::readability::table_columns()
                == opencode_ui::readability::TableColumns::Optimal;
            let cap = if is_opt { col_w.max(AUTO_RESCUE_MAX_W) } else { col_w.max(1120.0) };
            Some(centered(cap, rune_kit::TableBleed::Symmetric))
        }
        TableWidth::Auto => {
            // Give the centered row enough symmetric gutter for a full 424 pt start-anchored
            // trailing breakout (and up to 1440 pt centered rescue under Optimal) without shifting
            // prose; non-Optimal shrink modes stay capped at 1120 pt.
            let is_opt = opencode_ui::readability::table_columns()
                == opencode_ui::readability::TableColumns::Optimal;
            let cap = if is_opt {
                (col_w + 2.0 * AUTO_END_BLEED_CAP).max(AUTO_RESCUE_MAX_W)
            } else {
                col_w.max(1120.0)
            };
            Some(centered(cap, rune_kit::TableBleed::EndFirst))
        }
        TableWidth::Column => None,
    }
}
