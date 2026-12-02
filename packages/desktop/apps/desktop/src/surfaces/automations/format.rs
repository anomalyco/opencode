//! Trigger, date, relative-time, status and ordering formatters for Automations
//! (packages/app/src/automations/format.ts, opencode#66393).

use std::cmp::Ordering;
use std::sync::OnceLock;

use opencode_i18n::date::{self, Moment, Style, Unit, Width};
use opencode_i18n::{list, t};
use opencode_kit::model::{AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTrigger};

/// Fallback reference instant (2026-01-01T00:00:00Z) when a record has no timestamp yet.
const FALLBACK_REF_MS: i64 = 1_767_225_600_000;

/// Splits a schedule label into `(before, time, after)` so the wall-clock time can show the
/// timezone in a tooltip (`packages/app/src/automations/format.ts:11-26`, `opencode#67373`).
/// Intervals (`Every`) and event triggers have no wall-clock time and return `None`.
pub fn trigger_time_span(row: &AutomationInfo, label: &str) -> Option<(String, String, String)> {
    match &row.trigger {
        AutomationTrigger::Event { .. } | AutomationTrigger::Every { .. } => return None,
        AutomationTrigger::At { .. } => return Some((String::new(), label.to_owned(), String::new())),
        AutomationTrigger::Cron { .. } => {}
    }
    let bytes = label.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_digit() && bytes[i + 2].is_ascii_digit() {
            let mut start = i;
            if start >= 1 && bytes[start - 1].is_ascii_digit() {
                start -= 1;
                if start >= 1 && bytes[start - 1].is_ascii_digit() {
                    start -= 1;
                }
            }
            let mut end = i + 3;
            let rest = &label[end..];
            let trimmed = rest.strip_prefix(' ').unwrap_or(rest);
            let lead = rest.len() - trimmed.len();
            if trimmed.len() >= 2
                && (trimmed.as_bytes()[0].eq_ignore_ascii_case(&b'a') || trimmed.as_bytes()[0].eq_ignore_ascii_case(&b'p'))
                && trimmed.as_bytes()[1].eq_ignore_ascii_case(&b'm')
                && trimmed.as_bytes().get(2).is_none_or(|b| !b.is_ascii_alphanumeric())
            {
                end += lead + 2;
            }
            return Some((label[..start].to_owned(), label[start..end].to_owned(), label[end..].to_owned()));
        }
        i += 1;
    }
    Some((String::new(), label.to_owned(), String::new()))
}

/// Human-readable description of row.trigger (format.ts:triggerLabel).
///
/// Intentional departure from official (`packages/app/src/automations/format.ts`): single-instant
/// `At` schedules render in the system's local time, and recurring cron schedules that depend on a
/// wall-clock hour or zone append `row.tz` when it differs from the system's zone so the list does
/// not require hover or mental zone conversion (`opencode-rune#2142`).
pub fn trigger_label(row: &AutomationInfo) -> String {
    match &row.trigger {
        AutomationTrigger::At { at, .. } => {
            t!("automations.trigger.at", date = wall_clock(at, row))
        }
        AutomationTrigger::Every { every, .. } => {
            let interval = every.strip_prefix("1 ").unwrap_or(every.as_str());
            t!("automations.trigger.every", interval = interval)
        }
        AutomationTrigger::Cron { cron, .. } => {
            let (base, kind) = match describe_cron(cron) {
                Some(desc) => (desc.label, desc.zone_kind),
                None => (cron.clone(), CronZoneKind::Clock),
            };
            let tz = row.tz.trim();
            if !tz.is_empty() && cron_zone_differs(row, cron, kind) {
                format!("{base} {tz}")
            } else {
                base
            }
        }
        AutomationTrigger::Event { server, event, .. } => {
            t!("automations.trigger.event", event = event, server = server)
        }
    }
}

/// The raw cron text of a cron trigger whose label is a description of it, for the inspector to
/// show beside the description. One with no description is already its own label.
pub fn described_cron(row: &AutomationInfo) -> Option<&str> {
    match &row.trigger {
        AutomationTrigger::Cron { cron, .. } if describe_cron(cron).is_some() => Some(cron.as_str()),
        _ => None,
    }
}

/// The exact Unix-millisecond instant of a one-time `At` trigger, when known from `next_due_at`,
/// an explicit offset in `at` (`Z` or `±HH:MM`), or a fixed-offset `row.tz` (such as `UTC`).
pub fn at_trigger_instant(row: &AutomationInfo) -> Option<i64> {
    let AutomationTrigger::At { at, .. } = &row.trigger else {
        return None;
    };
    if let Some(next) = row.next_due_at {
        return Some(next);
    }
    parse_iso_instant(at, &row.tz)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CronZoneKind {
    /// Fixed hour(s) and/or day-of-month/weekday (shifts with any offset difference).
    Clock,
    /// Hourly at a fixed minute (`Every hour at :15`): shifts only on sub-hour offset differences.
    HourlyMinute(u32),
    /// Pure minute interval (`Every 15 minutes`): zone-invariant.
    None,
}

struct CronDesc {
    label: String,
    zone_kind: CronZoneKind,
}

/// Covers the common cron shapes ("every weekday at 9"); anything else keeps its raw cron text
/// (packages/app/src/automations/format.ts:describeCron). This also reads a day of the month.
fn describe_cron(cron: &str) -> Option<CronDesc> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], 0, 59, false)?;
    let hours = parse_cron_field(fields[1], 0, 23, false)?;
    let days = parse_cron_field(fields[2], 1, 31, false)?;
    let months = parse_cron_field(fields[3], 1, 12, false)?;
    let weekdays = parse_cron_field(fields[4], 0, 6, true)?;
    if !months.is_empty() {
        return None;
    }
    let clock = |hour: u32, minute: u32| date::format(Style::Time, Moment { year: 2000, month: 1, day: 1, hour, minute, offset: 0 });

    if !days.is_empty() {
        if let ([day], [hour], [minute], true) = (&days[..], &hours[..], &minutes[..], weekdays.is_empty()) {
            let day = opencode_i18n::integer(i64::from(*day));
            return Some(CronDesc {
                label: t!("rune.automations.trigger.monthly", day = day, time = clock(*hour, *minute)),
                zone_kind: CronZoneKind::Clock,
            });
        }
        return None;
    }

    if let ([minute], [hour]) = (&minutes[..], &hours[..]) {
        let time = clock(*hour, *minute);
        let label = if weekdays.is_empty() {
            t!("automations.trigger.daily", time = time)
        } else if weekdays == [1, 2, 3, 4, 5] {
            t!("automations.trigger.weekdays", time = time)
        } else if weekdays == [0, 6] {
            t!("automations.trigger.weekends", time = time)
        } else {
            let names: Vec<&str> = weekdays.iter().map(|&d| date::weekday_name(d, Width::Long)).collect();
            let days = list(&names);
            t!("automations.trigger.days", days = days, time = time)
        };
        return Some(CronDesc { label, zone_kind: CronZoneKind::Clock });
    }

    if !weekdays.is_empty() {
        return None;
    }

    // Evenly spaced hours that fill the day (`30 */6 * * *`); `0 9-17 * * *` and `0 0-12/6 * * *`
    // keep their cron text (opencode#66900). Every hour of the day parses as `*`, the hourly label.
    if !hours.is_empty() {
        let [minute] = minutes[..] else { return None };
        let step = hours.get(1)?.checked_sub(hours[0]).filter(|step| *step > 0)?;
        let even = hours.len() as u32 * step == 24 && hours.iter().enumerate().all(|(i, &h)| h == hours[0] + i as u32 * step);
        return even.then(|| CronDesc {
            label: t!("automations.trigger.hours", count = step, minute = format!("{minute:02}")),
            zone_kind: CronZoneKind::Clock,
        });
    }

    if let [minute] = minutes[..] {
        return Some(CronDesc {
            label: t!("automations.trigger.hourly", minute = format!("{minute:02}")),
            zone_kind: CronZoneKind::HourlyMinute(minute),
        });
    }
    even_step(&minutes, 60).map(|step| CronDesc {
        label: t!("automations.trigger.minutes", count = step),
        zone_kind: CronZoneKind::None,
    })
}

/// The step of `values` when they run from 0 in equal steps through a cycle of `cycle` (`*/15`
/// minutes).
fn even_step(values: &[u32], cycle: u32) -> Option<u32> {
    let step = values.get(1)?.checked_sub(*values.first()?).filter(|step| *step > 0)?;
    let even = values[0] == 0
        && cycle.is_multiple_of(step)
        && values.len() == (cycle / step) as usize
        && values.iter().enumerate().all(|(i, &v)| v == i as u32 * step);
    even.then_some(step)
}

fn parse_cron_field(raw: &str, min: u32, max: u32, dow: bool) -> Option<Vec<u32>> {
    if raw == "*" {
        return Some(Vec::new());
    }
    let mut vals = Vec::new();
    for part in raw.split(',') {
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let st: u32 = s.parse().ok()?;
                if st == 0 {
                    return None;
                }
                (r, st)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            (parse_cron_atom(a, dow)?, parse_cron_atom(b, dow)?)
        } else {
            let v = parse_cron_atom(range_part, dow)?;
            if step == 1 { (v, v) } else { (v, max) }
        };
        if start < min || end > max || start > end {
            return None;
        }
        let mut cur = start;
        while cur <= end {
            vals.push(cur);
            cur = cur.saturating_add(step);
        }
    }
    vals.sort_unstable();
    vals.dedup();
    if vals.len() == (max - min + 1) as usize {
        return Some(Vec::new());
    }
    Some(vals)
}

fn parse_cron_atom(s: &str, dow: bool) -> Option<u32> {
    if dow {
        match s.to_ascii_uppercase().as_str() {
            "SUN" => return Some(0),
            "MON" => return Some(1),
            "TUE" => return Some(2),
            "WED" => return Some(3),
            "THU" => return Some(4),
            "FRI" => return Some(5),
            "SAT" => return Some(6),
            _ => {}
        }
    }
    let n: u32 = s.parse().ok()?;
    if dow && n == 7 { Some(0) } else { Some(n) }
}

fn wall_clock(at: &str, row: &AutomationInfo) -> String {
    if let Some(instant) = at_trigger_instant(row) {
        return format_date(instant);
    }
    if let Some(m) = parse_iso_wall_clock(at) {
        let base = date::format(Style::DateTime, m);
        let tz = row.tz.trim();
        let ref_ms = reference_ms(row);
        if !tz.is_empty() && zone_differs_from_local(tz, ref_ms) {
            return format!("{base} {tz}");
        }
        return base;
    }
    at.to_owned()
}

fn parse_iso_wall_clock(s: &str) -> Option<Moment> {
    let (d, t) = s.split_once(['T', 't'])?;
    let (year, month, day) = parse_iso_date(d)?;
    let (time_part, _) = split_iso_time_and_offset(t)?;
    let (hour, minute, _) = parse_iso_time(time_part)?;
    Some(Moment { year, month, day, hour, minute, offset: 0 })
}

fn parse_iso_instant(s: &str, tz: &str) -> Option<i64> {
    let (d, t) = s.split_once(['T', 't'])?;
    let (year, month, day) = parse_iso_date(d)?;
    let (time_part, offset_secs) = split_iso_time_and_offset(t)?;
    let (hour, minute, second) = parse_iso_time(time_part)?;
    let offset = match offset_secs {
        Some(off) => off,
        None => fixed_tz_offset(tz)?,
    };
    let days = date::days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(i64::from(offset))?;
    secs.checked_mul(1000)
}

fn parse_iso_date(d: &str) -> Option<(i32, u32, u32)> {
    let mut dp = d.split('-');
    let year: i32 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn split_iso_time_and_offset(t: &str) -> Option<(&str, Option<i32>)> {
    if let Some(time_part) = t.strip_suffix(['Z', 'z']) {
        return Some((time_part, Some(0)));
    }
    if let Some(pos) = t.find(['+', '-']) {
        let off = parse_hhmm_offset(&t[pos..])?;
        return Some((&t[..pos], Some(off)));
    }
    Some((t, None))
}

fn parse_iso_time(s: &str) -> Option<(u32, u32, u32)> {
    let main = s.split_once(['.', ',']).map_or(s, |(m, _)| m);
    let mut tp = main.split(':');
    let hour: u32 = tp.next()?.parse().ok()?;
    let minute: u32 = tp.next()?.parse().ok()?;
    let second: u32 = match tp.next() {
        Some(sec) => sec.parse().ok()?,
        None => 0,
    };
    if tp.next().is_some() || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some((hour, minute, second))
}

fn parse_hhmm_offset(s: &str) -> Option<i32> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1i32, &s[1..]),
        b'-' => (-1i32, &s[1..]),
        _ => return None,
    };
    let (hours, minutes): (i32, i32) = if let Some((h, m)) = rest.split_once(':') {
        if !(1..=2).contains(&h.len()) || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (h.parse().ok()?, m.parse().ok()?)
    } else if rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_digit()) {
        (rest[..2].parse().ok()?, rest[2..].parse().ok()?)
    } else if (1..=2).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_digit()) {
        (rest.parse().ok()?, 0)
    } else {
        return None;
    };
    if hours > 14 || minutes > 59 || (hours == 14 && minutes > 0) {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

/// Formats Unix milliseconds in the system's local time as medium date + short time.
///
/// Intentional departure from official (`packages/app/src/automations/format.ts:formatDate`),
/// which converts instants to `row.tz` via `Intl.DateTimeFormat(..., { timeZone })`: Rune has no
/// bundled IANA tz database, and rendering single instants with the system's own DST offset for
/// `at_ms` via `rune::LocalTime::at` avoids mental zone conversion while keeping the automation's
/// zone in the tooltip (`opencode-rune#2142`).
pub fn format_date(at_ms: i64) -> String {
    date::format(Style::DateTime, opencode_ui::style::moment(rune::LocalTime::at(at_ms)))
}

/// Tooltip rows for an instant rendered in the system's local time so the displayed text and
/// tooltip never contradict each other while still showing the automation's configured zone.
pub fn instant_zone_tooltip(at_ms: i64, tz: &str) -> (String, Option<String>) {
    let local = rune::LocalTime::at(at_ms);
    let offset = date::zone(local.offset);
    let tz = tz.trim();
    let local_name = local_tz_name();

    if tz.is_empty() {
        let primary = match local_name {
            Some(name) => format!("{name} ({offset})"),
            None => offset,
        };
        return (primary, None);
    }

    let same_zone = local_name.is_some_and(|name| tz_eq(name, tz))
        || (local_name.is_none()
            && fixed_tz_offset(tz) == Some(local.offset)
            && (is_utc_zone(tz) || system_matches_fixed_offset(local.offset, at_ms)));
    if same_zone {
        let primary = if is_utc_zone(tz) && local.offset == 0 {
            tz.to_owned()
        } else {
            format!("{tz} ({offset})")
        };
        return (primary, None);
    }

    let local_row = match local_name {
        Some(name) => format!("Local · {name} ({offset})"),
        None => format!("Local ({offset})"),
    };
    (local_row, Some(format!("Automation · {tz}")))
}

fn reference_ms(row: &AutomationInfo) -> i64 {
    let ms = row.next_due_at.or(row.last_run_at).unwrap_or(row.time.updated);
    if ms == 0 { FALLBACK_REF_MS } else { ms }
}

fn cron_zone_differs(row: &AutomationInfo, cron: &str, kind: CronZoneKind) -> bool {
    let tz = row.tz.trim();
    if tz.is_empty() {
        return false;
    }
    match kind {
        CronZoneKind::None => false,
        CronZoneKind::HourlyMinute(minute) => {
            if let Some(next) = row.next_due_at {
                return rune::LocalTime::at(next).minute != minute;
            }
            let local_off = rune::LocalTime::at(reference_ms(row)).offset;
            if let Some(fixed_off) = fixed_tz_offset(tz) {
                return (local_off - fixed_off).rem_euclid(3600) != 0;
            }
            if local_tz_name().is_some_and(|name| tz_eq(name, tz)) {
                return false;
            }
            local_off.rem_euclid(3600) != 0
        }
        CronZoneKind::Clock => {
            if let Some(local_name) = local_tz_name() {
                return !tz_eq(local_name, tz);
            }
            if let Some(fixed_off) = fixed_tz_offset(tz) {
                return !system_matches_fixed_offset(fixed_off, reference_ms(row));
            }
            if let Some(next) = row.next_due_at
                && let Some(matches) = cron_matches_local_instant(cron, next)
            {
                return !matches;
            }
            true
        }
    }
}

fn zone_differs_from_local(tz: &str, ref_ms: i64) -> bool {
    if let Some(local_name) = local_tz_name() {
        return !tz_eq(local_name, tz);
    }
    if let Some(fixed_off) = fixed_tz_offset(tz) {
        return !system_matches_fixed_offset(fixed_off, ref_ms);
    }
    true
}

fn cron_matches_local_instant(cron: &str, instant_ms: i64) -> Option<bool> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], 0, 59, false)?;
    let hours = parse_cron_field(fields[1], 0, 23, false)?;
    let days = parse_cron_field(fields[2], 1, 31, false)?;
    let months = parse_cron_field(fields[3], 1, 12, false)?;
    let weekdays = parse_cron_field(fields[4], 0, 6, true)?;
    let local = rune::LocalTime::at(instant_ms);
    let wd = opencode_ui::style::moment(local).weekday();
    Some(
        (minutes.is_empty() || minutes.contains(&local.minute))
            && (hours.is_empty() || hours.contains(&local.hour))
            && (days.is_empty() || days.contains(&local.day))
            && (months.is_empty() || months.contains(&local.month))
            && (weekdays.is_empty() || weekdays.contains(&wd)),
    )
}

fn is_utc_zone(tz: &str) -> bool {
    matches!(
        tz.trim().to_ascii_uppercase().as_str(),
        "UTC" | "ETC/UTC" | "ETC/UCT" | "UCT" | "GMT" | "ETC/GMT" | "ETC/GMT+0" | "ETC/GMT-0" | "ETC/GMT0" | "GMT0" | "GMT+0" | "GMT-0" | "UTC+0" | "UTC-0" | "Z"
    )
}

fn tz_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    a.eq_ignore_ascii_case(b) || (is_utc_zone(a) && is_utc_zone(b))
}

fn fixed_tz_offset(tz: &str) -> Option<i32> {
    let t = tz.trim();
    if is_utc_zone(t) {
        return Some(0);
    }
    if t.starts_with(['+', '-']) {
        return parse_hhmm_offset(t);
    }
    let upper = t.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("ETC/GMT") {
        // IANA Etc/GMT uses POSIX signs: Etc/GMT+5 is UTC-5, Etc/GMT-3 is UTC+3.
        let (sign, digits) = match rest.as_bytes().first()? {
            b'+' => (-1i32, &rest[1..]),
            b'-' => (1i32, &rest[1..]),
            _ => return None,
        };
        if !(1..=2).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let hours: i32 = digits.parse().ok()?;
        return (hours <= 14).then_some(sign * hours * 3600);
    }
    if let Some(rest) = upper.strip_prefix("UTC").or_else(|| upper.strip_prefix("GMT"))
        && rest.starts_with(['+', '-'])
    {
        return parse_hhmm_offset(rest);
    }
    None
}

/// True when the system's local offset equals `offset` at `ref_ms` and on both Jan 1 and Jul 1 of
/// that year (ruling out DST zones like `Europe/London` that only match `UTC` in winter).
fn system_matches_fixed_offset(offset: i32, ref_ms: i64) -> bool {
    let local = rune::LocalTime::at(ref_ms);
    if local.offset != offset {
        return false;
    }
    let year = if (1970..=2100).contains(&local.year) { local.year } else { 2026 };
    let jan_ms = date::days_from_civil(year, 1, 1) * 86_400_000;
    let jul_ms = date::days_from_civil(year, 7, 1) * 86_400_000;
    rune::LocalTime::at(jan_ms).offset == offset && rune::LocalTime::at(jul_ms).offset == offset
}

fn local_tz_name() -> Option<&'static str> {
    static LOCAL_TZ: OnceLock<Option<String>> = OnceLock::new();
    LOCAL_TZ.get_or_init(detect_local_tz_name).as_deref()
}

#[cfg(not(target_arch = "wasm32"))]
fn env_tz_name() -> Option<String> {
    // Platform timezone override boundary (read once via OnceLock).
    #[allow(clippy::disallowed_methods)]
    let raw = std::env::var("TZ").ok()?;
    let trimmed = raw.trim().trim_start_matches(':');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('/') || is_utc_zone(trimmed) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

#[cfg(target_arch = "wasm32")]
fn detect_local_tz_name() -> Option<String> {
    let opts = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new()).resolved_options();
    js_sys::Reflect::get(&opts, &wasm_bindgen::JsValue::from_str("timeZone"))
        .ok()
        .and_then(|v| v.as_string())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn detect_local_tz_name() -> Option<String> {
    if let Some(tz) = env_tz_name() {
        return Some(tz);
    }
    if let Ok(target) = std::fs::read_link("/etc/localtime")
        && let Some(path) = target.to_str()
        && let Some((_, tail)) = path.rsplit_once("zoneinfo/")
    {
        let tz = tail.trim_start_matches('/').trim();
        if !tz.is_empty() {
            return Some(tz.to_owned());
        }
    }
    if let Ok(contents) = std::fs::read_to_string("/etc/timezone") {
        let tz = contents.trim();
        if !tz.is_empty() {
            return Some(tz.to_owned());
        }
    }
    None
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn detect_local_tz_name() -> Option<String> {
    env_tz_name()
}

/// Relative time matching Intl.RelativeTimeFormat(locale, { numeric: "auto" })
/// (format.ts:relativeTime).
pub fn relative_time(at_ms: i64, now_ms: i64) -> String {
    let seconds = (at_ms - now_ms) as f64 / 1000.0;
    let minutes = seconds / 60.0;
    let hours = minutes / 60.0;
    if seconds.abs() < 60.0 {
        return date::relative(0, Unit::Second);
    }
    if minutes.abs() < 60.0 {
        return date::relative(minutes.round() as i64, Unit::Minute);
    }
    if hours.abs() < 24.0 {
        return date::relative(hours.round() as i64, Unit::Hour);
    }
    let days = (hours / 24.0).round() as i64;
    date::relative_day(days)
        .map(str::to_owned)
        .unwrap_or_else(|| date::relative(days, Unit::Day))
}

/// How long until `at` in the list's chip: "5m", "2h", "3d", at least 1 (format.ts:shortDuration).
/// Official writes it with `Intl.NumberFormat`'s narrow units; the sidebar's elapsed times are
/// the same narrow forms, translated.
pub fn short_duration(at_ms: i64, now_ms: i64) -> String {
    let minutes = (((at_ms - now_ms) as f64 / 60_000.0).round() as i64).max(1);
    let count = |per: f64| ((minutes as f64 / per).round() as u64).max(1);
    if minutes < 60 {
        return opencode_i18n::plural!("sidebar.inbox.elapsed.minutes", count(1.0));
    }
    if minutes < 1440 {
        return opencode_i18n::plural!("sidebar.inbox.elapsed.hours", count(60.0));
    }
    opencode_i18n::plural!("sidebar.inbox.elapsed.days", count(1440.0))
}

/// Status string for the inspector subtitle (format.ts:statusLabel).
pub fn status_label(row: &AutomationInfo) -> &'static str {
    match (row.status, row.last_outcome) {
        (AutomationStatus::Paused, Some(AutomationOutcome::Failed)) => t!("automations.status.failed"),
        (AutomationStatus::Done, Some(AutomationOutcome::Expired)) => t!("automations.status.expired"),
        (AutomationStatus::Active, _) => t!("automations.status.active"),
        (AutomationStatus::Paused, _) => t!("automations.status.paused"),
        (AutomationStatus::Done, _) => t!("automations.status.done"),
    }
}

/// What a run that didn't simply fire says beside its time; a run that fired says nothing.
pub fn outcome_note(outcome: Option<AutomationOutcome>) -> Option<&'static str> {
    match outcome? {
        AutomationOutcome::Fired => None,
        AutomationOutcome::Late => Some(t!("rune.automations.outcome.late")),
        AutomationOutcome::Skipped => Some(t!("rune.automations.outcome.skipped")),
        AutomationOutcome::Disabled => Some(t!("rune.automations.outcome.disabled")),
        AutomationOutcome::Failed => Some(t!("automations.note.failed")),
        AutomationOutcome::Expired => Some(t!("automations.status.expired")),
    }
}

/// The session a run woke, from the first line of its output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery<'a> {
    Prompted(&'a str),
    Subagent(&'a str),
}

impl<'a> Delivery<'a> {
    pub fn session(self) -> &'a str {
        match self {
            Self::Prompted(id) | Self::Subagent(id) => id,
        }
    }
}

/// A run's output as the session it woke and what it logged after: the server writes
/// `Prompted <session>` or `Started subagent <session>` as the first line
/// (packages/core/src/automation.ts:217 `deliverySummary`). Output that starts any other way is
/// all log.
pub fn split_output(output: &str) -> (Option<Delivery<'_>>, &str) {
    let (first, rest) = output.split_once('\n').unwrap_or((output, ""));
    let session = |id: &'_ str| id.starts_with("ses_") && !id.contains(char::is_whitespace);
    let delivery = first
        .strip_prefix("Started subagent ")
        .filter(|id| session(id))
        .map(Delivery::Subagent)
        .or_else(|| first.strip_prefix("Prompted ").filter(|id| session(id)).map(Delivery::Prompted));
    match delivery {
        Some(delivery) => (Some(delivery), rest),
        None => (None, output),
    }
}

/// Row sort order: Active (earliest next_due_at first), then Paused, then Done; ties broken by
/// time.updated descending (format.ts:compareAutomations).
pub fn compare_automations(a: &AutomationInfo, b: &AutomationInfo) -> Ordering {
    let rank = |s: AutomationStatus| match s {
        AutomationStatus::Active => 0u8,
        AutomationStatus::Paused => 1u8,
        AutomationStatus::Done => 2u8,
    };
    rank(a.status)
        .cmp(&rank(b.status))
        .then_with(|| {
            if a.status == AutomationStatus::Active {
                a.next_due_at.unwrap_or(i64::MAX).cmp(&b.next_due_at.unwrap_or(i64::MAX))
            } else {
                Ordering::Equal
            }
        })
        .then_with(|| b.time.updated.cmp(&a.time.updated))
        .then_with(|| a.id.cmp(&b.id))
}
