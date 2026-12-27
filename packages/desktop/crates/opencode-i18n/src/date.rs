//! Dates and times in the current locale, as Desktop's `Intl.DateTimeFormat` and
//! `Intl.RelativeTimeFormat` calls write them: month and weekday names, day periods, the locale's
//! digits, hour cycle and calendar (Thai's Buddhist years, Persian's solar months), from the CLDR
//! patterns `sync.ts` writes to `locales/intl`.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{I18N, Key, PluralKey, key, plural_key, t};

static USE_24_HOUR: AtomicBool = AtomicBool::new(false);

/// Overrides 12-hour locale patterns with 24-hour `HH:mm` (omitting the day period) when `enabled`
/// is true, matching the operating system's 24-hour clock preference.
pub fn set_24_hour(enabled: bool) {
    USE_24_HOUR.store(enabled, Ordering::Relaxed);
}

/// Whether 12-hour locale patterns are currently overridden to 24-hour time.
pub fn uses_24_hour() -> bool {
    USE_24_HOUR.load(Ordering::Relaxed)
}

/// A wall-clock moment in its own time zone, as the platform reports local time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    pub year: i32,
    /// 1–12.
    pub month: u32,
    /// 1–31.
    pub day: u32,
    /// 0–23.
    pub hour: u32,
    pub minute: u32,
    /// Seconds east of UTC.
    pub offset: i32,
}

impl Moment {
    /// 0 for Sunday through 6 for Saturday.
    pub fn weekday(&self) -> u32 {
        (days_from_civil(self.year, self.month, self.day) + 4).rem_euclid(7) as u32
    }

    /// Days since 1970-01-01 of its calendar date.
    pub fn days(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }
}

/// The `Intl.DateTimeFormat` options Desktop formats with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// `{ timeStyle: "short" }`: `3:45 PM`, `15:45`.
    Time,
    /// `{ month: "short", day: "numeric" }`: `Nov 3`, `3. Nov.`.
    MonthDay,
    /// `{ day: "numeric", month: "short", year: "numeric" }`: `Nov 3, 2026`.
    MonthDayYear,
    /// `{ dateStyle: "medium", timeStyle: "short" }`: `Nov 3, 2026, 3:45 PM`, `03.11.2026, 15:45`.
    DateTime,
    /// `{ month: "short", day: "numeric", hour: "numeric", minute: "2-digit" }`: `Nov 3, 3:45 PM`.
    MonthDayTime,
    /// `MonthDayTime` with `year: "numeric"`: `Nov 3, 2026, 3:45 PM`.
    MonthDayYearTime,
    /// `MonthDayTime` with `timeZoneName: "shortOffset"`: `Nov 3, 3:45 PM GMT-7`.
    MonthDayTimeZone,
}

/// A name's width: `Nov`, `November`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Short,
    Long,
}

/// A `Intl.RelativeTimeFormat` unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

/// `at` in `style`, as `new Intl.DateTimeFormat(locale, style).format(at)` writes it.
pub fn format(style: Style, at: Moment) -> String {
    format_in(I18N.locale(), style, at)
}

/// `at` in `style` in the locale at index `locale` (`crate::locales`), whatever the chosen one:
/// `format_in(crate::system_locale(), …)` is Desktop's `toLocaleTimeString(undefined, …)`.
pub fn format_in(locale: usize, style: Style, at: Moment) -> String {
    // The system's locale need not be the one the app shows: its messages may still be in the bundle.
    #[cfg(bundle_assets)]
    crate::bundle::load(locale);
    let text = |key| I18N.text_in(locale, key);
    let (pattern, months, periods) = style_keys(style);
    let (year, month, day) = calendar_date(locale, at);
    let digit_table = locale_digits(locale);
    let table = digit_table.as_ref();
    let use_24h = uses_24_hour();
    let mut rest = text(pattern);
    let mut out = String::with_capacity(rest.len());
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find("}}") else { break };
        let token = &rest[open + 2..open + close];
        rest = &rest[open + close + 2..];
        let twelve = match at.hour % 12 { 0 => 12, h => h };
        match token {
            "month" => out.push_str(months.map_or("", |k| nth(text(k), month))),
            "dayPeriod" if use_24h => {
                if let Some(after) = rest.strip_prefix(' ') {
                    rest = after;
                } else if rest.is_empty() && out.ends_with(' ') {
                    out.pop();
                }
            }
            "dayPeriod" => out.push_str(periods.map_or("", |k| nth(text(k), at.hour + 1))),
            "zone" => out.push_str(&zone_in(locale, at.offset, table)),
            "y" => push_i32(&mut out, year, table),
            "d" => push_u32(&mut out, day, 1, table),
            "dd" => push_u32(&mut out, day, 2, table),
            "m" => push_u32(&mut out, at.minute, 1, table),
            "mm" => push_u32(&mut out, at.minute, 2, table),
            "h" | "hh" | "K" | "KK" if use_24h => push_u32(&mut out, at.hour, 2, table),
            "h" => push_u32(&mut out, twelve, 1, table),
            "hh" => push_u32(&mut out, twelve, 2, table),
            "K" => push_u32(&mut out, at.hour % 12, 1, table),
            "KK" => push_u32(&mut out, at.hour % 12, 2, table),
            "H" => push_u32(&mut out, at.hour, 1, table),
            "HH" => push_u32(&mut out, at.hour, 2, table),
            "k" => push_u32(&mut out, if at.hour == 0 { 24 } else { at.hour }, 1, table),
            "kk" => push_u32(&mut out, if at.hour == 0 { 24 } else { at.hour }, 2, table),
            _ => {}
        }
    }
    out.push_str(rest);
    out
}

/// The name of `weekday` (0 for Sunday) on its own (`{ weekday: "short" }`).
pub fn weekday_name(weekday: u32, width: Width) -> &'static str {
    let names = match width {
        Width::Short => t!("intl.date.weekdays.short"),
        Width::Long => t!("intl.date.weekdays.long"),
    };
    nth(names, weekday % 7 + 1)
}

/// `yesterday`, `today` or `tomorrow` for -1, 0 and 1, as `{ numeric: "auto" }` names those days.
pub fn relative_day(days: i64) -> Option<&'static str> {
    match days {
        -1 => Some(t!("intl.relative.day.yesterday")),
        0 => Some(t!("intl.relative.day.today")),
        1 => Some(t!("intl.relative.day.tomorrow")),
        _ => None,
    }
}

/// `n` units from now, `3 days ago` or `in 3 days`, as `{ numeric: "always" }` writes it.
pub fn relative(n: i64, unit: Unit) -> String {
    let (past, future) = unit_keys(unit);
    let key = if n < 0 { past } else { future };
    let count = n.unsigned_abs();
    let template = I18N.plural_form(key, crate::intl::relative_category(count));
    crate::render(template, &[("count", &crate::integer(count as i64))])
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let (m, d) = (month as i64, day as i64);
    let y = year as i64 - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// A style's pattern, and the month names and day periods it writes (when it writes them).
fn style_keys(style: Style) -> (Key, Option<Key>, Option<Key>) {
    match style {
        Style::Time => (key!("intl.date.time"), None, Some(key!("intl.date.time.dayPeriods"))),
        Style::MonthDay => (key!("intl.date.monthDay"), Some(key!("intl.date.monthDay.months")), None),
        Style::MonthDayYear => (key!("intl.date.monthDayYear"), Some(key!("intl.date.monthDayYear.months")), None),
        Style::DateTime => (
            key!("intl.date.dateTime"),
            Some(key!("intl.date.dateTime.months")),
            Some(key!("intl.date.dateTime.dayPeriods")),
        ),
        Style::MonthDayTime => (
            key!("intl.date.monthDayTime"),
            Some(key!("intl.date.monthDayTime.months")),
            Some(key!("intl.date.monthDayTime.dayPeriods")),
        ),
        Style::MonthDayYearTime => (
            key!("intl.date.monthDayYearTime"),
            Some(key!("intl.date.monthDayYearTime.months")),
            Some(key!("intl.date.monthDayYearTime.dayPeriods")),
        ),
        Style::MonthDayTimeZone => (
            key!("intl.date.monthDayTimeZone"),
            Some(key!("intl.date.monthDayTimeZone.months")),
            Some(key!("intl.date.monthDayTimeZone.dayPeriods")),
        ),
    }
}

fn unit_keys(unit: Unit) -> (PluralKey, PluralKey) {
    match unit {
        Unit::Second => (plural_key!("intl.relative.second.past"), plural_key!("intl.relative.second.future")),
        Unit::Minute => (plural_key!("intl.relative.minute.past"), plural_key!("intl.relative.minute.future")),
        Unit::Hour => (plural_key!("intl.relative.hour.past"), plural_key!("intl.relative.hour.future")),
        Unit::Day => (plural_key!("intl.relative.day.past"), plural_key!("intl.relative.day.future")),
        Unit::Week => (plural_key!("intl.relative.week.past"), plural_key!("intl.relative.week.future")),
        Unit::Month => (plural_key!("intl.relative.month.past"), plural_key!("intl.relative.month.future")),
        Unit::Year => (plural_key!("intl.relative.year.past"), plural_key!("intl.relative.year.future")),
    }
}

/// The `n`th (1-based) of a `|`-separated list.
fn nth(list: &'static str, n: u32) -> &'static str {
    list.split('|').nth(n.saturating_sub(1) as usize).unwrap_or("")
}

/// The locale's ten decimal digits (`0`–`9`), or `None` when it uses ASCII Latin digits.
fn locale_digits(locale: usize) -> Option<[char; 10]> {
    let raw = I18N.text_in(locale, key!("intl.date.digits"));
    // Latin digits (most locales) stay ASCII without scanning the table.
    if raw.starts_with('0') {
        return None;
    }
    // Exactly ten digits, on the stack.
    let mut chars = raw.chars();
    let mut local = ['0'; 10];
    for slot in &mut local {
        *slot = chars.next()?;
    }
    chars.next().is_none().then_some(local)
}

/// Appends `value` in base 10 to `out`, keeping a leading ASCII `'-'` for negative values.
fn push_i32(out: &mut String, value: i32, table: Option<&[char; 10]>) {
    if value < 0 {
        out.push('-');
    }
    push_u32(out, value.unsigned_abs(), 1, table);
}

/// Appends `value` in base 10 to `out`, zero-padded to at least `width` digits, using `table`
/// when the locale does not use ASCII digits.
fn push_u32(out: &mut String, mut value: u32, width: usize, table: Option<&[char; 10]>) {
    // `u32::MAX` is 10 decimal digits (`4_294_967_295`).
    let mut buf = [b'0'; 10];
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let slice_start = start.min(buf.len().saturating_sub(width));
    let extra = width.saturating_sub(buf.len());
    if let Some(local) = table {
        for _ in 0..extra {
            out.push(local[0]);
        }
        for &byte in &buf[slice_start..] {
            out.push(local[usize::from(byte - b'0')]);
        }
        return;
    }
    if extra > 0 {
        out.reserve(width);
        for _ in 0..extra {
            out.push('0');
        }
    }
    if let Ok(ascii) = std::str::from_utf8(&buf[slice_start..]) {
        out.push_str(ascii);
    }
}

/// The `shortOffset` zone: `GMT+0`, `GMT-7`, `GMT+5:30`.
pub fn zone(offset: i32) -> String {
    let locale = I18N.locale();
    if offset == 0 {
        return I18N.text_in(locale, key!("intl.date.zone.utc")).to_owned();
    }
    let table = locale_digits(locale);
    zone_in(locale, offset, table.as_ref())
}

/// `zone` in the locale at index `locale`.
fn zone_in(locale: usize, offset: i32, table: Option<&[char; 10]>) -> String {
    let text = |key| I18N.text_in(locale, key);
    if offset == 0 {
        return text(key!("intl.date.zone.utc")).to_owned();
    }
    let sign = text(if offset < 0 { key!("intl.date.zone.minus") } else { key!("intl.date.zone.plus") });
    let (hours, minutes) = (offset.unsigned_abs() / 3600, offset.unsigned_abs() % 3600 / 60);
    let mut offset = String::with_capacity(sign.len() + 12);
    offset.push_str(sign);
    push_u32(&mut offset, hours, 1, table);
    if minutes != 0 {
        offset.push_str(text(key!("intl.date.zone.separator")));
        push_u32(&mut offset, minutes, 2, table);
    }
    crate::render(text(key!("intl.date.zone")), &[("offset", &offset as &dyn std::fmt::Display)])
}

/// `at`'s year, month and day in the locale's calendar.
fn calendar_date(locale: usize, at: Moment) -> (i32, u32, u32) {
    match I18N.text_in(locale, key!("intl.date.calendar")) {
        "buddhist" => (at.year + 543, at.month, at.day),
        "persian" => persian(at.days()),
        _ => (at.year, at.month, at.day),
    }
}

/// ICU's arithmetic Persian calendar (`persncal.cpp`), from days since 1970-01-01.
fn persian(days: i64) -> (i32, u32, u32) {
    const MONTH_START: [i64; 12] = [0, 31, 62, 93, 124, 155, 186, 216, 246, 276, 306, 336];
    let since = days + 2_440_588 - 1_948_320;
    let year = 1 + (33 * since + 3).div_euclid(12_053);
    let farvardin1 = 365 * (year - 1) + (8 * year + 21).div_euclid(33);
    let day_of_year = since - farvardin1;
    let month = if day_of_year < 216 { day_of_year / 31 } else { (day_of_year - 6) / 30 };
    (year as i32, month as u32 + 1, (day_of_year - MONTH_START[month as usize] + 1) as u32)
}

/// The week's first day for the system's region (0 Sunday … 6 Saturday), as CLDR's `weekData`
/// says (`localeWeekStart`, which asks `Intl.Locale`); Monday where the region doesn't tell.
pub fn week_start() -> u32 {
    static START: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        let languages = rune_i18n::system_languages();
        let region = languages.first().and_then(|tag| {
            tag.split(['-', '_']).skip(1).find(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
        });
        region.map_or(1, |r| first_day(&r.to_ascii_uppercase()))
    })
}

const RAW_SUNDAY: &[&str] = &[
    "AG", "AS", "BD", "BR", "BS", "BT", "BW", "BZ", "CA", "CN", "CO", "DM", "DO", "ET", "GT", "GU", "HK", "HN", "ID",
    "IL", "IN", "JM", "JP", "KE", "KH", "KR", "LA", "MH", "MM", "MO", "MT", "MX", "MZ", "NI", "NP", "PA", "PE", "PH",
    "PK", "PR", "PT", "PY", "SA", "SG", "SV", "TH", "TT", "TW", "UM", "US", "VE", "VI", "WS", "YE", "ZA", "ZW",
];
const RAW_SATURDAY: &[&str] = &["AE", "AF", "BH", "DJ", "DZ", "EG", "IQ", "IR", "JO", "KW", "LY", "OM", "QA", "SD", "SY"];

const fn pack_regions<const N: usize>(raw: &[&str]) -> [[u8; 2]; N] {
    assert!(raw.len() == N, "region table length mismatch");
    let mut out = [[0u8; 2]; N];
    let mut i = 0usize;
    while i < N {
        let b = raw[i].as_bytes();
        assert!(b.len() == 2, "region code must be 2 ASCII bytes");
        assert!(b[0].is_ascii_uppercase() && b[1].is_ascii_uppercase(), "region code must be uppercase ASCII");
        if i > 0 {
            assert!(
                out[i - 1][0] < b[0] || (out[i - 1][0] == b[0] && out[i - 1][1] < b[1]),
                "region codes must be strictly ascending",
            );
        }
        out[i] = [b[0], b[1]];
        i += 1;
    }
    out
}

/// Relocation-free two-letter region tables packed at compile time from [`RAW_SUNDAY`] and [`RAW_SATURDAY`].
static SUNDAY: [[u8; 2]; RAW_SUNDAY.len()] = pack_regions(RAW_SUNDAY);
static SATURDAY: [[u8; 2]; RAW_SATURDAY.len()] = pack_regions(RAW_SATURDAY);

fn first_day(region: &str) -> u32 {
    let &[a, b] = region.as_bytes() else {
        return 1;
    };
    let code = [a, b];
    if SUNDAY.binary_search(&code).is_ok() {
        0
    } else if SATURDAY.binary_search(&code).is_ok() {
        6
    } else if code == *b"MV" {
        5
    } else {
        1
    }
}
