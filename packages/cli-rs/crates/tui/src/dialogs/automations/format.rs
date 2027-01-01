//! Words for the automations dialog: a schedule in plain words, the last and next run as a row shows them, the rows'
//! order, the actions a row offers, and the lines its open view starts with. Each function takes "now" and the time
//! zone, so none reads a clock.

use std::cmp::Ordering;

use opencode_api::generated::{
    AutomationOutcome, AutomationStatus, ExperimentalAutomationAction, ExperimentalAutomationInfo,
    ExperimentalAutomationTarget, ExperimentalAutomationTrigger,
};
use opencode_api::js::locale_compare;
use opencode_util::time::{self, DateTime, Zone};

const MINUTE: f64 = 60_000.0;
const HOUR: f64 = 60.0 * MINUTE;
const DAY: f64 = 24.0 * HOUR;
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const DAY_NAMES: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// The schedule in words: "Weekdays at 9:00 AM", "Every 15 minutes", "Once, Dec 2, 10:00 AM", "push from github".
/// A cron expression with no plain form shows as written after "Cron".
pub fn schedule(automation: &ExperimentalAutomationInfo, zone: Zone) -> String {
    match &automation.trigger {
        ExperimentalAutomationTrigger::At(at) => {
            // The due time, else the trigger's own (an instant, or a wall clock in the automation's zone), else when it
            // ran: "in 10 minutes" says nothing once it is due.
            let instant = automation.next_due_at.map(|at| at as i64).or_else(|| time::parse_rfc3339(at.at.trim()));
            let when = instant
                .and_then(|instant| zone.at(instant))
                .or_else(|| time::parse(at.at.trim(), "%Y-%m-%dT%H:%M"))
                .or_else(|| automation.last_run_at.and_then(|ran| zone.at(ran as i64)));
            match (when, at.at.trim()) {
                (Some(when), _) => format!("Once, {}", date_time(&when)),
                (None, "") => "Once".to_owned(),
                (None, text) => format!("Once, {text}"),
            }
        }
        ExperimentalAutomationTrigger::Every(every) => interval(every.every.as_str()),
        ExperimentalAutomationTrigger::Cron(cron) => match cron_words(&cron.cron) {
            Some(phrases) => phrases[0].clone(),
            None => format!("Cron {}", cron.cron.trim()),
        },
        ExperimentalAutomationTrigger::Event(event) => format!("{} from {}", event.event, event.server),
        ExperimentalAutomationTrigger::Unknown(_) => match automation.trigger.tag() {
            "" => "Unknown schedule".to_owned(),
            tag => format!("On {tag}"),
        },
    }
}

/// The schedule in at most `width` characters where it has a shorter phrase, as the list's column shows it; else as
/// [`schedule`] says it.
pub fn schedule_in(automation: &ExperimentalAutomationInfo, zone: Zone, width: usize) -> String {
    let ExperimentalAutomationTrigger::Cron(cron) = &automation.trigger else { return schedule(automation, zone) };
    let Some(phrases) = cron_words(&cron.cron) else { return schedule(automation, zone) };
    let fits = phrases.iter().find(|phrase| phrase.chars().count() <= width);
    fits.or(phrases.last()).cloned().unwrap_or_default()
}
/// `at` against `now`, both in milliseconds: "in 12m", "in 14h", "3m ago", "just now", and the date a week or more
/// away.
fn relative(at: f64, now: f64, zone: Zone) -> String {
    let delta = at - now;
    let far = || zone.at(at as i64).map(|when| when.month_day()).unwrap_or_default();
    if delta > 0.0 {
        return match delta {
            delta if delta < HOUR => format!("in {}m", (delta / MINUTE).ceil()),
            delta if delta < DAY => format!("in {}h", (delta / HOUR).floor()),
            delta if delta < 7.0 * DAY => format!("in {}d", (delta / DAY).floor()),
            _ => far(),
        };
    }
    match -delta {
        ago if ago < MINUTE => "just now".to_owned(),
        ago if ago < HOUR => format!("{}m ago", (ago / MINUTE).floor()),
        ago if ago < DAY => format!("{}h ago", (ago / HOUR).floor()),
        ago if ago < 7.0 * DAY => format!("{}d ago", (ago / DAY).floor()),
        _ => far(),
    }
}

/// How the last run went, in the color a row and the open view give it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Warning,
    Error,
}

/// The last run as a row shows it: "27m ago", "failed 3m ago", "skipped 11h ago"; nothing before the first run or
/// for a slot that expired.
pub fn last_run(automation: &ExperimentalAutomationInfo, now: f64, zone: Zone) -> Option<(String, Tone)> {
    let at = automation.last_run_at?;
    let ago = relative(at, now, zone);
    match automation.last_outcome {
        Some(AutomationOutcome::Expired) => None,
        Some(AutomationOutcome::Failed) => Some((format!("failed {ago}"), Tone::Error)),
        Some(AutomationOutcome::Skipped) => Some((format!("skipped {ago}"), Tone::Warning)),
        Some(AutomationOutcome::Disabled) => Some((format!("disabled {ago}"), Tone::Warning)),
        _ => Some((ago, Tone::Plain)),
    }
}

/// The next run as a row shows it: "in 12m" within the hour, "7:53 PM" today, "Mon 9:00 AM" within the week, "Jan 1"
/// after; else the state: "paused", "done", "expired", or nothing for an event trigger.
pub fn next_run(automation: &ExperimentalAutomationInfo, now: f64, zone: Zone) -> String {
    match automation.status {
        AutomationStatus::Paused => "paused".to_owned(),
        AutomationStatus::Done if automation.last_outcome == Some(AutomationOutcome::Expired) => "expired".to_owned(),
        AutomationStatus::Done => "done".to_owned(),
        AutomationStatus::Unknown(_) => String::new(),
        AutomationStatus::Active => automation.next_due_at.map(|at| when(at, now, zone, false)).unwrap_or_default(),
    }
}

/// `at` as the next run: relative within the hour, a clock time beyond it; `full` gives a date past the week its time.
fn when(at: f64, now: f64, zone: Zone, full: bool) -> String {
    if at <= now {
        return "due now".to_owned();
    }
    let (Some(then), Some(today)) = (zone.at(at as i64), zone.at(now as i64)) else { return relative(at, now, zone) };
    if at - now < HOUR {
        let ago = relative(at, now, zone);
        return if full { format!("{ago}, at {}", then.short_time()) } else { ago };
    }
    match then.date.days() - today.date.days() {
        0 => then.short_time(),
        1..=6 => format!("{} {}", WEEKDAYS[(then.date.weekday_from_monday() as usize + 1) % 7], then.short_time()),
        _ if full => date_time(&then),
        _ => then.month_day(),
    }
}

/// The open view's first line, the last run in words: "Failed 3m ago, on run 312", "Ran 10h ago, on run 41".
pub fn last_line(automation: &ExperimentalAutomationInfo, now: f64, zone: Zone) -> (String, Tone) {
    let Some((text, tone)) = last_run(automation, now, zone) else {
        let never = automation.run_count == 0 && automation.status == AutomationStatus::Done;
        return ((if never { "Never ran" } else { "Not run yet" }).to_owned(), Tone::Plain);
    };
    let text = if tone == Tone::Plain { format!("ran {text}") } else { text };
    let mut chars = text.chars();
    let text = chars.next().map(|first| first.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default();
    match automation.run_count {
        0 => (text, tone),
        run => (format!("{text}, on run {run}"), tone),
    }
}

/// The open view's second line, the schedule and the next run: "Every 15 minutes · next in 12m, at 7:53 PM",
/// "Weekdays at 9:00 AM · next Mon 9:00 AM", "Every day at 2:00 AM · paused".
pub fn schedule_line(automation: &ExperimentalAutomationInfo, now: f64, zone: Zone) -> String {
    let schedule = schedule(automation, zone);
    let next = match (&automation.status, automation.next_due_at) {
        (AutomationStatus::Active, Some(at)) => format!("next {}", when(at, now, zone, true)),
        _ => next_run(automation, now, zone),
    };
    match next.as_str() {
        "" => schedule,
        _ => format!("{schedule} · {next}"),
    }
}

/// The rows' order: the ones whose last run failed and that can still run, then the active ones by next run (an event
/// trigger after the timers), then the paused, then the done; by name inside each.
pub fn order(a: &ExperimentalAutomationInfo, b: &ExperimentalAutomationInfo) -> Ordering {
    let rank = |automation: &ExperimentalAutomationInfo| match automation.status {
        AutomationStatus::Done => 3,
        _ if automation.last_outcome == Some(AutomationOutcome::Failed) => 0,
        AutomationStatus::Active => 1,
        AutomationStatus::Paused => 2,
        AutomationStatus::Unknown(_) => 4,
    };
    let next = |automation: &ExperimentalAutomationInfo| match automation.status {
        AutomationStatus::Active => automation.next_due_at.unwrap_or(f64::INFINITY),
        _ => f64::INFINITY,
    };
    rank(a)
        .cmp(&rank(b))
        .then_with(|| next(a).total_cmp(&next(b)))
        .then_with(|| locale_compare(&a.name, &b.name))
        .then_with(|| a.id.cmp(&b.id))
}
/// The actions a row offers. The server runs now only an active automation that a timer fires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offered {
    pub pause: bool,
    pub resume: bool,
    pub run: bool,
    pub delete: bool,
}

pub fn offered(automation: &ExperimentalAutomationInfo) -> Offered {
    let active = automation.status == AutomationStatus::Active;
    Offered {
        pause: active,
        resume: automation.status == AutomationStatus::Paused,
        run: active && !matches!(automation.trigger, ExperimentalAutomationTrigger::Event(_)),
        delete: true,
    }
}

/// The session the last run used: the one the server's summary of a delivery names ("Prompted ses_…" or "Started
/// subagent ses_…", the first line of the output, also of a code action's hand-off), else a prompt's target session,
/// else the child a subagent target's last run started, `ses_<automation>_<run>`. A shell or code run without a
/// hand-off uses none.
pub fn run_session(automation: &ExperimentalAutomationInfo) -> Option<String> {
    let first = automation.last_output.as_deref().and_then(|output| output.lines().next()).unwrap_or_default();
    let summary = first.strip_prefix("Prompted ").or_else(|| first.strip_prefix("Started subagent "));
    if let Some(id) = summary.filter(|id| id.starts_with("ses_") && !id.contains(char::is_whitespace)) {
        return Some(id.to_owned());
    }
    let ExperimentalAutomationAction::Prompt(prompt) = &automation.action else { return None };
    match &prompt.to {
        _ if automation.run_count == 0 => None,
        ExperimentalAutomationTarget::Object(target) => Some(target.session.as_str().to_owned()),
        ExperimentalAutomationTarget::Object2(_) => {
            Some(format!("ses_{}_{}", automation.id.as_str(), automation.run_count))
        }
        ExperimentalAutomationTarget::Unknown(_) => None,
    }
}

/// The prompt of a session that fixes the automation, with the last 2000 characters of its output, as Rune desktop's
/// (`automations.fixPromptWithError`).
pub fn fix_prompt(automation: &ExperimentalAutomationInfo) -> String {
    let head = format!("Fix the failing automation “{}” ({}).", automation.name, automation.id.as_str());
    match automation.last_output.as_deref().map(str::trim).filter(|output| !output.is_empty()) {
        Some(output) => {
            let skip = output.chars().count().saturating_sub(2000);
            format!("{head}\n\nError:\n{}", output.chars().skip(skip).collect::<String>())
        }
        None => head,
    }
}

/// When it stops for good, "Dec 9, 5:00 PM", if it does.
pub fn expires(automation: &ExperimentalAutomationInfo, zone: Zone) -> Option<String> {
    automation.expires.and_then(|at| zone.at(at as i64)).map(|when| date_time(&when))
}

/// The last output without the server's line naming the session a prompt went to, which the open view's key opens; none
/// when nothing else is left.
pub fn output(automation: &ExperimentalAutomationInfo) -> Option<String> {
    let output = automation.last_output.as_deref()?.trim_end();
    let first = output.lines().next().unwrap_or_default();
    let delivered = first.strip_prefix("Prompted ses_").or_else(|| first.strip_prefix("Started subagent ses_"));
    let rest = match delivered {
        Some(id) if !id.contains(char::is_whitespace) => output.split_once('\n').map_or("", |(_, rest)| rest),
        _ => output,
    };
    (!rest.trim().is_empty()).then(|| rest.to_owned())
}
/// "Dec 2, 10:00 AM".
fn date_time(when: &DateTime) -> String {
    format!("{}, {}", when.month_day(), when.short_time())
}

/// "Every 15 minutes", "Every hour"; a duration it cannot read shows as written.
fn interval(every: &str) -> String {
    let every = every.trim();
    let mut words = every.split_whitespace();
    let (Some(count), Some(unit), None) = (words.next(), words.next(), words.next()) else {
        return format!("Every {every}");
    };
    let unit = match unit.to_ascii_lowercase().trim_end_matches('s') {
        "nano" | "nanosecond" => "nanosecond",
        "micro" | "microsecond" => "microsecond",
        "milli" | "millisecond" => "millisecond",
        "second" => "second",
        "minute" => "minute",
        "hour" => "hour",
        "day" => "day",
        "week" => "week",
        _ => return format!("Every {every}"),
    };
    match count.parse::<f64>() {
        Ok(1.0) => format!("Every {unit}"),
        Ok(count) if count.is_finite() && count > 0.0 => format!("Every {count} {unit}s"),
        _ => format!("Every {every}"),
    }
}

/// A five-field cron expression in words, when it has a plain form: phrases from the fullest to the shortest, so a
/// narrow column can take a shorter one. A month other than every month, and hours or minutes past a short list or a
/// range, have none.
fn cron_words(cron: &str) -> Option<Vec<String>> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hour, day, month, weekday] = fields[..] else { return None };
    // Every month, or every few from January: `*/3` runs in January, April, July and October.
    let months = match month {
        "*" => None,
        month => Some(month.strip_prefix("*/")?.parse::<u32>().ok().filter(|every| (2..12).contains(every))?),
    };
    let (minutes, hours) = (values(minute, 59)?, values(hour, 23)?);
    let day = match day {
        "*" => None,
        day => Some(day.parse::<u32>().ok().filter(|day| (1..=31).contains(day))?),
    };
    let days = match weekday {
        "*" => None,
        field => Some(days(field)?).filter(|days| days != "Every day"),
    };
    let time = |hour: u32, minute: u32| DateTime { hour, minute, ..DateTime::default() }.short_time();
    // "5 AM" for "5:00 AM", where room is short.
    let clock = |hour: u32, minute: u32| time(hour, minute).replace(":00", "");
    if let ([minute], [hour]) = (&minutes[..], &hours[..]) {
        let (at, short) = (time(*hour, *minute), clock(*hour, *minute));
        return match (day, days) {
            (Some(_), Some(_)) => None,
            (Some(day), None) => Some(match months {
                Some(every) => vec![
                    format!("Every {every} months on day {day} at {at}"),
                    format!("Every {every} months, {} at {short}", ordinal(day)),
                    format!("Every {every} months"),
                ],
                None => vec![format!("Monthly on day {day} at {at}"), format!("Monthly, {} at {short}", ordinal(day))],
            }),
            (None, Some(days)) => Some(vec![format!("{days} at {at}"), format!("{days} at {short}")]),
            (None, None) => Some(vec![format!("Every day at {at}")]),
        };
    }
    if day.is_some() || months.is_some() {
        return None;
    }
    let (first, last) = (hours[0], hours[hours.len() - 1]);
    let range = hours.len() > 1 && hours.len() < 24 && last - first + 1 == hours.len() as u32;
    let mut phrases = match (&minutes[..], step(&minutes, 59), step(&hours, 23)) {
        (_, Some(1), Some(1)) => vec!["Every minute".to_owned()],
        (_, Some(every), Some(1)) => vec![format!("Every {every} minutes"), format!("Every {every} min")],
        ([minute], _, Some(1)) => vec![format!("Every hour at :{minute:02}"), "Hourly".to_owned()],
        ([minute], _, Some(every)) => {
            vec![format!("Every {every} hours at :{minute:02}"), format!("Every {every} hours")]
        }
        ([minute], _, _) if range => vec![
            format!("Every hour at :{minute:02} from {} to {}", time(first, *minute), time(last, *minute)),
            format!("Hourly, {}–{}", clock(first, *minute), clock(last, *minute)),
            "Hourly".to_owned(),
        ],
        ([minute], _, _) if hours.len() <= 6 => {
            let times: Vec<String> = hours.iter().map(|hour| time(*hour, *minute)).collect();
            let (head, tail) = times.split_at(times.len() - 1);
            let gaps: Vec<u32> = hours.windows(2).map(|pair| pair[1] - pair[0]).collect();
            let mut phrases = vec![format!("Every day at {} and {}", head.join(", "), tail[0])];
            if gaps.windows(2).all(|pair| pair[0] == pair[1]) {
                phrases.push(format!("Every {} hours from {}", gaps[0], clock(first, *minute)));
            }
            phrases.push(format!("{} times a day", hours.len()));
            phrases
        }
        (_, Some(every), _) if range => {
            let end = minutes[minutes.len() - 1];
            vec![
                format!("Every {every} minutes from {} to {}", time(first, 0), time(last, end)),
                format!("Every {every} min, {}–{}", clock(first, 0), clock(last, end)),
                format!("Every {every} min"),
            ]
        }
        _ => return None,
    };
    if let Some(days) = days {
        let named = match days.as_str() {
            "Weekdays" | "Weekends" => days.to_lowercase(),
            _ => days,
        };
        let full = phrases.iter().map(|phrase| format!("{phrase} on {named}"));
        let short = phrases.iter().map(|phrase| format!("{phrase}, {named}"));
        phrases = full.chain(short).collect();
        phrases.sort_by_key(|phrase| std::cmp::Reverse(phrase.chars().count()));
    }
    Some(phrases)
}

/// The values a cron field takes from 0 to `max`: `*`, `n`, `a-b`, `*/s`, `a-b/s` and lists of them.
fn values(field: &str, max: u32) -> Option<Vec<u32>> {
    let mut set = vec![false; max as usize + 1];
    for part in field.split(',') {
        let (range, every) = match part.split_once('/') {
            Some((range, every)) => (range, every.parse::<u32>().ok().filter(|every| *every > 0)?),
            None => (part, 1),
        };
        let (from, to): (u32, u32) = match (range, range.split_once('-')) {
            ("*", _) => (0, max),
            (_, Some((from, to))) => (from.parse().ok()?, to.parse().ok()?),
            (single, None) => (single.parse().ok()?, single.parse().ok()?),
        };
        if from > to || to > max {
            return None;
        }
        (from..=to).step_by(every as usize).for_each(|value| set[value as usize] = true);
    }
    Some((0..=max).filter(|value| set[*value as usize]).collect())
}

/// The step of `values` when they run evenly from 0 to `max`, as `*/s` does.
fn step(values: &[u32], max: u32) -> Option<u32> {
    let every = match values {
        [0, next, ..] => *next,
        [0] if max == 0 => 1,
        _ => return None,
    };
    values.iter().copied().eq((0..=max).step_by(every as usize)).then_some(every)
}

fn ordinal(day: u32) -> String {
    let suffix = match (day % 10, day % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{day}{suffix}")
}
/// The days of a cron weekday field in words: "Weekdays", "Weekends", "Mondays", "Mon, Wed, Fri". It reads the field as
/// the server's parser does (`effect`'s `Cron.parse`): values 0 to 7 or `sun` to `sat`, ranges `a-b` with `a` not
/// after `b`, steps `/n` from 1 to 7, and 7 as Sunday once a range is counted out. A field it refuses has no words.
fn days(field: &str) -> Option<String> {
    let number = |text: &str| -> Option<usize> {
        text.bytes().all(|byte| byte.is_ascii_digit()).then(|| text.parse().ok()).flatten()
    };
    let value = |text: &str| -> Option<usize> {
        let value = WEEKDAYS.iter().position(|name| name.eq_ignore_ascii_case(text)).or_else(|| number(text))?;
        (value <= 7).then_some(value)
    };
    let mut set = [false; 7];
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, Some(number(step).filter(|step| (1..=7).contains(step))?)),
            None => (part, None),
        };
        // A single value with a step runs to the end of the week, as `5/1` is Friday to Sunday.
        let (from, to) = match (range, range.split_once('-')) {
            ("*", _) => (0, 7),
            (_, Some((from, to))) => (value(from)?, value(to)?),
            (single, None) => (value(single)?, if step.is_some() { 7 } else { value(single)? }),
        };
        if from > to {
            return None;
        }
        (from..=to).step_by(step.unwrap_or(1)).for_each(|day| set[day % 7] = true);
    }
    let chosen: Vec<usize> = (0..7).filter(|index| set[*index]).collect();
    Some(match chosen[..] {
        [1, 2, 3, 4, 5] => "Weekdays".to_owned(),
        [0, 6] => "Weekends".to_owned(),
        [0, 1, 2, 3, 4, 5, 6] => "Every day".to_owned(),
        [one] => format!("{}s", DAY_NAMES[one]),
        _ => chosen.iter().map(|index| WEEKDAYS[*index]).collect::<Vec<_>>().join(", "),
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use opencode_api::generated::{
        AgentID, AutomationDuration, AutomationID, BlobImageTime, ExperimentalAutomationActionCode,
        ExperimentalAutomationActionPrompt, ExperimentalAutomationActionShell, ExperimentalAutomationTargetObject,
        ExperimentalAutomationTargetObject2, ExperimentalAutomationTriggerAt, ExperimentalAutomationTriggerCron,
        ExperimentalAutomationTriggerEvent, ExperimentalAutomationTriggerEvery, ProjectID, SessionID,
    };
    use opencode_util::rng::SplitMix64;
    use std::collections::BTreeSet;

    pub(in crate::dialogs::automations) const NOW: f64 = 1_764_669_600_000.0;
    const STATUSES: [AutomationStatus; 3] =
        [AutomationStatus::Active, AutomationStatus::Paused, AutomationStatus::Done];

    fn pick<'a, T>(rng: &mut SplitMix64, items: &'a [T]) -> &'a T {
        &items[rng.below(items.len() as u64) as usize]
    }

    /// A cron expression with a plain form, from each shape [`cron_words`] words.
    fn plain_cron(rng: &mut SplitMix64) -> String {
        let (minute, hour) = (rng.below(60), rng.below(24));
        let weekday = pick(rng, &["1-5", "MON-FRI", "0,6", "6,0", "1", "fri", "1,3,5", "0-6", "7"]).to_string();
        // Two to five hours, evenly apart, all within the day.
        let (span, gap) = (rng.below(4) + 2, rng.below(3) + 1);
        let first = rng.below(24 - span * gap);
        let hours: Vec<String> = (0..span).map(|step| (first + step * gap).to_string()).collect();
        match rng.below(10) {
            0 => format!("*/{} * * * *", rng.below(59) + 1),
            1 => format!("{minute} * * * *"),
            2 => format!("{minute} */{} * * *", rng.below(23) + 1),
            3 => format!("{minute} {hour} * * *"),
            4 => format!("{minute} {hour} * * {weekday}"),
            5 => format!("{minute} {hour} {} * *", rng.below(31) + 1),
            6 => format!("{minute} {} * * *", hours.join(",")),
            7 => format!("{minute} {first}-{} * * {weekday}", first + span),
            8 => format!("*/{} {first}-{} * * *", pick(rng, &[5, 10, 15, 20, 30]), first + span),
            _ => format!("{minute} {hour} {} */{} *", rng.below(28) + 1, rng.below(10) + 2),
        }
    }

    fn action(rng: &mut SplitMix64) -> ExperimentalAutomationAction {
        let prompt = |to| {
            ExperimentalAutomationAction::Prompt(ExperimentalAutomationActionPrompt {
                r#type: Default::default(),
                prompt: "Summarize".into(),
                to,
            })
        };
        match rng.below(5) {
            0 => prompt(ExperimentalAutomationTarget::Object(ExperimentalAutomationTargetObject {
                session: SessionID("ses_target".into()),
            })),
            1 => prompt(ExperimentalAutomationTarget::Object2(ExperimentalAutomationTargetObject2 {
                subagent: AgentID("general".into()),
                ..Default::default()
            })),
            2 => ExperimentalAutomationAction::Code(ExperimentalAutomationActionCode {
                code: "return".into(),
                ..Default::default()
            }),
            3 => ExperimentalAutomationAction::Shell(ExperimentalAutomationActionShell {
                command: "cargo test".into(),
                ..Default::default()
            }),
            _ => ExperimentalAutomationAction::Unknown(serde_json::json!({ "type": "webhook" })),
        }
    }

    fn trigger(rng: &mut SplitMix64) -> ExperimentalAutomationTrigger {
        let text = |rng: &mut SplitMix64| {
            pick(
                rng,
                &[
                    "",
                    " ",
                    "x",
                    "in 10 minutes",
                    "2026-12-02T10:00",
                    "2026-12-02T10:00:00Z",
                    "5 0 * * *",
                    "0 9 1-7 * 1",
                    "1 fortnight",
                    "1.5 hours",
                ],
            )
            .to_string()
        };
        match rng.below(5) {
            0 => ExperimentalAutomationTrigger::At(ExperimentalAutomationTriggerAt {
                at: text(rng),
                ..Default::default()
            }),
            1 => {
                let every = format!(
                    "{} {}",
                    rng.below(100),
                    pick(rng, &["minute", "minutes", "Hours", "day", "weeks", "millis"])
                );
                ExperimentalAutomationTrigger::Every(ExperimentalAutomationTriggerEvery {
                    every: AutomationDuration(if rng.below(4) == 0 { text(rng) } else { every }),
                    ..Default::default()
                })
            }
            2 => {
                let cron = if rng.below(2) == 0 { plain_cron(rng) } else { text(rng) };
                ExperimentalAutomationTrigger::Cron(ExperimentalAutomationTriggerCron { cron, ..Default::default() })
            }
            3 => ExperimentalAutomationTrigger::Event(ExperimentalAutomationTriggerEvent {
                server: "github".into(),
                event: "push".into(),
                ..Default::default()
            }),
            _ => ExperimentalAutomationTrigger::Unknown(serde_json::json!({ "type": pick(rng, &["", "webhook"]) })),
        }
    }

    pub(in crate::dialogs::automations) fn automation(rng: &mut SplitMix64, id: u64) -> ExperimentalAutomationInfo {
        let time =
            |rng: &mut SplitMix64| (rng.below(3) > 0).then(|| NOW + (rng.below(40 * DAY as u64) as f64 - 20.0 * DAY));
        ExperimentalAutomationInfo {
            id: AutomationID(format!("aut_{id}")),
            name: pick(rng, &["a", "b", "PR digest", "backup"]).to_string(),
            project_id: ProjectID::default(),
            session_id: None,
            directory: "/project".into(),
            trigger: trigger(rng),
            tz: "UTC".into(),
            action: action(rng),
            expires: None,
            status: pick(rng, &STATUSES).clone(),
            next_due_at: time(rng),
            run_count: rng.below(4) as i64,
            last_run_at: time(rng),
            last_outcome: (rng.below(2) == 0).then(|| {
                pick(rng, &[AutomationOutcome::Failed, AutomationOutcome::Fired, AutomationOutcome::Late]).clone()
            }),
            last_output: pick(rng, &[None, Some("Prompted ses_x"), Some("Exit code: 1\nboom")]).map(str::to_owned),
            timeout: None,
            running: None,
            state: None,
            time: BlobImageTime::default(),
        }
    }

    #[test]
    fn every_schedule_has_words_and_a_plain_cron_never_shows_raw() {
        let mut rng = SplitMix64(11);
        for id in 0..4000 {
            let row = automation(&mut rng, id);
            let words = schedule(&row, Zone::Fixed(rng.below(50_400) as i32 - 25_200));
            assert!(!words.trim().is_empty(), "{:?}", row.trigger);
            // Every phrase is words, the fullest first, and the column takes the fullest that fits, else the shortest.
            let cron = plain_cron(&mut rng);
            let phrases = cron_words(&cron).unwrap_or_else(|| panic!("{cron:?} has no words"));
            let length = |phrase: &String| phrase.chars().count();
            assert!(phrases.iter().all(|words| !words.is_empty() && !words.contains('*')), "{cron:?} -> {phrases:?}");
            assert!(phrases.windows(2).all(|pair| length(&pair[0]) >= length(&pair[1])), "{cron:?} -> {phrases:?}");
            let mut row = automation(&mut rng, id);
            row.trigger = ExperimentalAutomationTrigger::Cron(ExperimentalAutomationTriggerCron {
                cron: cron.clone(),
                ..Default::default()
            });
            let width = rng.below(40) as usize + 8;
            let fits = phrases.iter().find(|phrase| length(phrase) <= width).unwrap_or(phrases.last().unwrap());
            assert_eq!(&schedule_in(&row, Zone::Fixed(0), width), fits, "{cron:?} at {width}");
        }
        // Every weekday range the server takes (`a` not after `b`, 7 is Sunday), and each single day, is worded as exactly
        // the days it fires on.
        let named = |words: &str| -> BTreeSet<usize> {
            match words {
                "Every day" => (0..7).collect(),
                "Weekdays" => (1..6).collect(),
                "Weekends" => [0, 6].into(),
                _ => words
                    .split(", ")
                    .map(|day| (0..7).find(|at| day == WEEKDAYS[*at] || day == format!("{}s", DAY_NAMES[*at])).unwrap())
                    .collect(),
            }
        };
        for (a, b) in (0..=7).flat_map(|a| (a..=7).map(move |b| (a, b))) {
            for field in [format!("{a}-{b}"), format!("{a}")] {
                let words = cron_words(&format!("0 9 * * {field}")).unwrap().remove(0);
                let fired: BTreeSet<usize> = (a..=if field.contains('-') { b } else { a }).map(|day| day % 7).collect();
                assert_eq!(named(words.strip_suffix(" at 9:00 AM").unwrap()), fired, "{field} -> {words}");
            }
        }
    }

    #[test]
    fn the_run_session_is_the_one_the_server_delivered_the_last_run_to() {
        let mut rng = SplitMix64(13);
        for id in 0..2000 {
            let mut row = automation(&mut rng, id);
            let child = format!("ses_{}_{}", row.id.as_str(), row.run_count);
            // What the server writes for the last run (`deliverySummary`, `handoffOutput`, a shell's exit code), and the
            // session that run used.
            let (output, used) = match (&row.action, row.run_count) {
                (_, 0) => (None, None),
                (ExperimentalAutomationAction::Prompt(prompt), _) => match &prompt.to {
                    ExperimentalAutomationTarget::Object(to) => {
                        (Some(format!("Prompted {}", to.session.as_str())), Some(to.session.0.clone()))
                    }
                    _ => (Some(format!("Started subagent {child}")), Some(child)),
                },
                (ExperimentalAutomationAction::Code(_), _) if rng.below(2) == 0 => {
                    (Some("Prompted ses_owner\nlogs".to_owned()), Some("ses_owner".to_owned()))
                }
                (_, _) => (Some("Exit code: 1\nerror".to_owned()), None),
            };
            row.last_output = output;
            assert_eq!(run_session(&row), used, "{:?}", row.action);
            // A prompt run the server refused before delivery leaves its reason: the last delivered run's session stays.
            if matches!(row.action, ExperimentalAutomationAction::Prompt(_)) {
                row.last_output = Some("The session that created this automation no longer exists".to_owned());
                assert_eq!(run_session(&row), used);
            }
        }
    }

    #[test]
    fn relative_says_in_before_and_ago_after_within_a_week() {
        let mut rng = SplitMix64(5);
        for _ in 0..4000 {
            let delta = rng.below(16 * DAY as u64) as f64 - 8.0 * DAY;
            let text = relative(NOW + delta, NOW, time::UTC);
            match delta {
                delta if delta >= 7.0 * DAY || delta <= -7.0 * DAY => {
                    assert!(time::MONTHS.iter().any(|month| text.starts_with(month)), "{delta}: {text}")
                }
                delta if delta > 0.0 => {
                    assert!(text.starts_with("in ") && !text.starts_with("in 0"), "{delta}: {text}")
                }
                delta if delta > -MINUTE => assert_eq!(text, "just now"),
                delta => assert!(text.ends_with(" ago") && !text.starts_with('0'), "{delta}: {text}"),
            }
        }
    }

    #[test]
    fn a_cron_with_no_short_phrase_shows_as_written() {
        let mut rng = SplitMix64(31);
        let raw = [
            "0 9 * 6 *",
            "0 9 1 * 1-5",
            "5,10 9 * * *",
            "0 1,3,5,7,9,11,13 * * *",
            "@daily",
            "0 9 * * * *",
            "0 9 L * *",
        ];
        for cron in raw {
            let mut row = automation(&mut rng, 0);
            row.trigger = ExperimentalAutomationTrigger::Cron(ExperimentalAutomationTriggerCron {
                cron: cron.to_owned(),
                ..Default::default()
            });
            assert_eq!(schedule(&row, Zone::Fixed(0)), format!("Cron {cron}"));
            assert_eq!(schedule_in(&row, Zone::Fixed(0), 24), format!("Cron {cron}"));
        }
    }

    #[test]
    fn order_puts_failures_first_then_the_next_run_then_paused_then_done_whatever_the_input_order() {
        let mut rng = SplitMix64(3);
        let failing = |row: &ExperimentalAutomationInfo| {
            row.last_outcome == Some(AutomationOutcome::Failed) && row.status != AutomationStatus::Done
        };
        for _ in 0..500 {
            let mut rows: Vec<ExperimentalAutomationInfo> =
                (0..rng.below(12)).map(|id| automation(&mut rng, id)).collect();
            rows.sort_by(order);
            let mut shuffled = rows.clone();
            (1..shuffled.len()).rev().for_each(|at| shuffled.swap(at, rng.below(at as u64 + 1) as usize));
            shuffled.sort_by(order);
            assert_eq!(rows, shuffled);
            for pair in rows.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                assert!(failing(a) || !failing(b), "a failure after a row without one");
                assert!(
                    b.status == AutomationStatus::Done || a.status != AutomationStatus::Done,
                    "done before the rest"
                );
                let active = |row: &ExperimentalAutomationInfo| row.status == AutomationStatus::Active && !failing(row);
                assert!(!active(b) || failing(a) || active(a), "paused or done before an active row");
                if active(a) && active(b) {
                    let next = |row: &ExperimentalAutomationInfo| row.next_due_at.unwrap_or(f64::INFINITY);
                    assert!(next(a) <= next(b), "active rows by next run");
                }
            }
        }
    }
}
