//! The schedule and end time as the dialog edits them: one set of fields per kind, read from an
//! automation's trigger and written back in the server's own syntax.

use opencode_i18n::date;
use opencode_i18n::t;
use opencode_kit::model::{AutomationInfo, AutomationTrigger};
use rune::TextEdit;
use rune_kit::{DateTimeFieldState, DateTimeValue, DateValue, NumberFieldState, TimeFieldState, TimeValue};

#[cfg(not(target_arch = "wasm32"))]
use super::super::format::{at_trigger_instant, parse_cron_field, parse_iso_instant};
use super::super::format::instant_input;
#[cfg(target_arch = "wasm32")]
use super::split_bridge::{at_trigger_instant, parse_cron_field, parse_iso_instant};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Once,
    Interval,
    Daily,
    Cron,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Once, Kind::Interval, Kind::Daily, Kind::Cron];

    pub fn index(self) -> usize {
        self as usize
    }
}

/// An interval's unit, written as the server's duration words ("30 minutes").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    Seconds,
    Minutes,
    #[default]
    Hours,
    Days,
}

impl Unit {
    fn seconds(self) -> u64 {
        match self {
            Unit::Seconds => 1,
            Unit::Minutes => 60,
            Unit::Hours => 3_600,
            Unit::Days => 86_400,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Unit::Seconds => "second",
            Unit::Minutes => "minute",
            Unit::Hours => "hour",
            Unit::Days => "day",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Unit::Seconds => t!("rune.automations.edit.seconds"),
            Unit::Minutes => t!("rune.automations.edit.minutes"),
            Unit::Hours => t!("rune.automations.edit.hours"),
            Unit::Days => t!("rune.automations.edit.days"),
        }
    }
}

/// What keeps a save from going through, shown under the field it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    NoName,
    NoBody,
    NoTime,
    Past,
    TooOften { code: bool },
    NoDays,
    NoCron,
}

impl Problem {
    pub fn message(self) -> &'static str {
        match self {
            Problem::NoName => t!("rune.automations.edit.needName"),
            Problem::NoBody => t!("rune.automations.edit.needBody"),
            Problem::NoTime => t!("rune.automations.edit.needTime"),
            Problem::Past => t!("rune.automations.edit.past"),
            Problem::TooOften { code: false } => t!("rune.automations.edit.tooOften"),
            Problem::TooOften { code: true } => t!("rune.automations.edit.tooOftenCode"),
            Problem::NoDays => t!("rune.automations.edit.needDays"),
            Problem::NoCron => t!("rune.automations.edit.needCron"),
        }
    }
}

/// Every field the dialog edits, reset each time it opens.
#[derive(Default)]
pub struct Fields {
    pub name: TextEdit,
    pub kind: Kind,
    pub once: DateTimeFieldState,
    pub every: NumberFieldState,
    pub unit: Unit,
    /// Cron weekdays, Sunday first.
    pub days: [bool; 7],
    pub at: TimeFieldState,
    pub cron: TextEdit,
    pub body: TextEdit,
    pub ends_on: bool,
    pub ends: DateTimeFieldState,
}

impl Fields {
    /// The fields for `row`: its own kind filled in from its trigger, and the other kinds with a
    /// default that runs, so switching kinds never starts from a blank field.
    pub fn new(row: &AutomationInfo, body: &str, now: i64) -> Fields {
        let next_hour = now - now.rem_euclid(HOUR_MS) + HOUR_MS;
        let mut name = TextEdit::new(row.name.trim());
        name.focused = true;
        let mut fields = Fields {
            name,
            once: DateTimeFieldState::new(local_value(next_hour)),
            every: NumberFieldState::new(Some(1.0)),
            unit: Unit::Hours,
            days: [true; 7],
            at: TimeFieldState::new(TimeValue::hm(9, 0)),
            cron: TextEdit::new("0 9 * * *"),
            body: TextEdit::new(body),
            ends_on: row.expires.is_some(),
            ends: DateTimeFieldState::new(local_value(row.expires.unwrap_or(next_hour + 7 * DAY_MS))),
            ..Fields::default()
        };
        match &row.trigger {
            AutomationTrigger::At { .. } => {
                fields.kind = Kind::Once;
                fields.once = DateTimeFieldState::new(at_trigger_instant(row).or(row.next_due_at).and_then(local_value));
            }
            AutomationTrigger::Every { every, .. } => {
                fields.kind = Kind::Interval;
                if let Some((count, unit)) = parse_every(every) {
                    fields.every = NumberFieldState::new(Some(count as f64));
                    fields.unit = unit;
                }
            }
            AutomationTrigger::Cron { cron, .. } => {
                fields.cron = TextEdit::new(cron);
                fields.kind = Kind::Cron;
                if let Some((days, at)) = parse_daily(cron) {
                    (fields.kind, fields.days, fields.at) = (Kind::Daily, days, TimeFieldState::new(Some(at)));
                }
            }
            AutomationTrigger::Event { .. } => {}
        }
        fields
    }

    /// The trigger the fields describe, in `tz`, or what it still needs.
    pub fn trigger(&self, tz: &Option<String>) -> Result<AutomationTrigger, Problem> {
        let tz = tz.clone();
        Ok(match self.kind {
            Kind::Once => AutomationTrigger::At { at: instant_input(self.once_ms().ok_or(Problem::NoTime)?), tz },
            Kind::Interval => AutomationTrigger::Every { every: self.every_text().ok_or(Problem::NoTime)?, tz },
            Kind::Daily => AutomationTrigger::Cron { cron: self.daily_cron()?, tz },
            Kind::Cron => match self.cron.text.trim() {
                "" => return Err(Problem::NoCron),
                cron => AutomationTrigger::Cron { cron: cron.to_owned(), tz },
            },
        })
    }

    /// What the server refuses in a new trigger: a time already past, or a timer more often
    /// than once a minute (every 15 seconds for code).
    pub fn check(&self, now: i64, code: bool) -> Result<(), Problem> {
        let least = if code { 15 } else { 60 };
        match self.kind {
            Kind::Once if self.once_ms().is_some_and(|ms| ms <= now) => Err(Problem::Past),
            Kind::Interval if self.every_count().is_some_and(|n| n * self.unit.seconds() < least) => Err(Problem::TooOften { code }),
            _ => Ok(()),
        }
    }

    pub fn once_ms(&self) -> Option<i64> {
        self.once.value().map(instant_of)
    }

    pub fn ends_ms(&self) -> Option<i64> {
        self.ends.value().map(instant_of)
    }

    pub fn daily_cron(&self) -> Result<String, Problem> {
        let at = self.at.value().ok_or(Problem::NoTime)?;
        let days: Vec<u32> = (0..7).filter(|&d| self.days[d as usize]).collect();
        let weekdays = match days.len() {
            0 => return Err(Problem::NoDays),
            7 => "*".to_owned(),
            _ => cron_days(&days),
        };
        Ok(format!("{} {} * * {weekdays}", at.minute(), at.hour()))
    }

    /// Switches to `next`, carrying the days and time over between Daily and Cron.
    pub fn switch(&mut self, next: Kind) {
        match (self.kind, next) {
            (Kind::Daily, Kind::Cron) => {
                if let Ok(cron) = self.daily_cron() {
                    self.cron = TextEdit::new(&cron);
                }
            }
            (Kind::Cron, Kind::Daily) => {
                if let Some((days, at)) = parse_daily(&self.cron.text) {
                    (self.days, self.at) = (days, TimeFieldState::new(Some(at)));
                }
            }
            _ => {}
        }
        self.kind = next;
    }

    fn every_count(&self) -> Option<u64> {
        self.every.value().filter(|n| *n >= 1.0 && n.fract() == 0.0).map(|n| n as u64)
    }

    fn every_text(&self) -> Option<String> {
        let (count, word) = (self.every_count()?, self.unit.word());
        Some(if count == 1 { ["1 ", word].concat() } else { format!("{count} {word}s") })
    }
}

/// Where a fixture's new trigger next runs. Fixture rows run in UTC, and a cron the Daily
/// fields can't show has no next run here.
pub fn fixture_next_run(trigger: &AutomationTrigger, now: i64) -> Option<i64> {
    match trigger {
        AutomationTrigger::At { at, .. } => parse_iso_instant(at, "UTC"),
        AutomationTrigger::Every { every, .. } => parse_every(every).map(|(count, unit)| now + (count * unit.seconds()) as i64 * 1000),
        AutomationTrigger::Cron { cron, .. } => {
            let (days, at) = parse_daily(cron)?;
            let clock = i64::from(at.hour()) * HOUR_MS + i64::from(at.minute()) * 60_000;
            // 1970-01-01 was a Thursday, cron weekday 4.
            (0..8)
                .map(|n| now.div_euclid(DAY_MS) + n)
                .find(|day| days[(day + 4).rem_euclid(7) as usize] && day * DAY_MS + clock > now)
                .map(|day| day * DAY_MS + clock)
        }
        AutomationTrigger::Event { .. } => None,
    }
}

/// `minute hour * * weekdays` with one minute and one hour, the crons the Daily fields can show.
fn parse_daily(cron: &str) -> Option<([bool; 7], TimeValue)> {
    let [minute, hour, "*", "*", weekdays] = cron.split_whitespace().collect::<Vec<_>>()[..] else {
        return None;
    };
    let at = TimeValue::hm(hour.parse().ok()?, minute.parse().ok()?)?;
    let listed = parse_cron_field(weekdays, 0, 6, true)?;
    let mut days = [listed.is_empty(); 7];
    listed.iter().for_each(|&d| days[d as usize] = true);
    Some((days, at))
}

/// Cron weekdays with runs of three or more as ranges: `1-5`, `0,6`.
fn cron_days(days: &[u32]) -> String {
    let runs = days.iter().fold(Vec::<(u32, u32)>::new(), |mut runs, &d| {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == d => *end = d,
            _ => runs.push((d, d)),
        }
        runs
    });
    runs.iter()
        .map(|&(start, end)| match end - start {
            0 => start.to_string(),
            1 => format!("{start},{end}"),
            _ => format!("{start}-{end}"),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// A server duration ("90 minutes", "1 week") as a count of the largest unit that divides it.
fn parse_every(every: &str) -> Option<(u64, Unit)> {
    let (count, word) = every.trim().split_once(char::is_whitespace)?;
    let unit = match word.trim().trim_end_matches('s') {
        "second" => 1.0,
        "minute" => 60.0,
        "hour" => 3_600.0,
        "day" => 86_400.0,
        "week" => 604_800.0,
        _ => return None,
    };
    let total = count.parse::<f64>().ok()? * unit;
    if total < 1.0 || total.fract() != 0.0 {
        return None;
    }
    let total = total as u64;
    [Unit::Days, Unit::Hours, Unit::Minutes, Unit::Seconds]
        .into_iter()
        .find(|unit| total.is_multiple_of(unit.seconds()))
        .map(|unit| (total / unit.seconds(), unit))
}

/// Unix milliseconds as the pickers show them: the system's local date and time.
fn local_value(ms: i64) -> Option<DateTimeValue> {
    let t = rune::LocalTime::at(ms);
    let date = DateValue::new(t.year, u8::try_from(t.month).ok()?, u8::try_from(t.day).ok()?)?;
    Some(DateTimeValue::new(date, TimeValue::hm(u8::try_from(t.hour).ok()?, u8::try_from(t.minute).ok()?)?))
}

/// A picked local date and time as Unix milliseconds.
fn instant_of(value: DateTimeValue) -> i64 {
    let (d, t) = (value.date(), value.time());
    let days = date::days_from_civil(d.year(), u32::from(d.month()), u32::from(d.day()));
    let wall = days * DAY_MS + i64::from(t.hour()) * HOUR_MS + i64::from(t.minute()) * 60_000;
    // The offset at the wall time read as UTC is off by a DST change between the two, so read it
    // again at that first guess.
    let guess = wall - i64::from(rune::LocalTime::at(wall).offset) * 1000;
    wall - i64::from(rune::LocalTime::at(guess).offset) * 1000
}