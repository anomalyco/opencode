//! Group by Date: which day section a session's last activity falls in (`dateSectioner`,
//! `localeWeekStart`, `view.ts`, `opencode#69418`).

use std::cell::RefCell;

use opencode_i18n::date::Moment;
use rustc_hash::FxHashMap;

use super::DateSection;

/// Which date section an activity time falls in, by local calendar day, from `now` and the week's
/// first day (0 Sunday … 6 Saturday).
pub(super) fn date_sectioner(now: i64, week_start: u32) -> impl Fn(i64) -> DateSection {
    let day_of = move |ms: i64| {
        let (year, month, day) = local_day_cached(ms, now);
        Moment { year, month, day, ..Moment::default() }
    };
    let today = day_of(now);
    let t = today.days();
    let week = t - i64::from((today.weekday() + 7 - week_start) % 7);
    let last_week = week - 7;
    let month = t - i64::from(today.day) + 1;
    move |activity| {
        let d = day_of(activity).days();
        if d >= t {
            DateSection::Today
        } else if d == t - 1 {
            DateSection::Yesterday
        } else if d >= week {
            DateSection::Week
        } else if d >= last_week {
            DateSection::LastWeek
        } else if d >= month {
            DateSection::Month
        } else {
            DateSection::Older
        }
    }
}

pub(crate) type LocalDay = (i32, u32, u32);

struct DayCache {
    now_min: i64,
    days: FxHashMap<i64, LocalDay>,
}

const DAY_CACHE_CAP: usize = 1024;

/// Local calendar date `(year, month, day)` for `ms`, cached per UTC minute `ms.div_euclid(60_000)`
/// and flushed whenever `now_ms` enters a different minute (or past `DAY_CACHE_CAP` entries).
///
/// Keying by each timestamp's own UTC minute preserves DST transitions across historical rows;
/// flushing on minute rollover picks up midnight and OS timezone changes within 60 s.
pub(crate) fn local_day_cached(ms: i64, now_ms: i64) -> LocalDay {
    thread_local! {
        static DAY_CACHE: RefCell<DayCache> = RefCell::new(DayCache {
            now_min: i64::MIN,
            days: FxHashMap::default(),
        });
    }
    let at_min = ms.div_euclid(60_000);
    let now_min = now_ms.div_euclid(60_000);
    DAY_CACHE.with_borrow_mut(|cache| {
        if cache.now_min != now_min || (cache.days.len() >= DAY_CACHE_CAP && !cache.days.contains_key(&at_min)) {
            cache.days.clear();
            cache.now_min = now_min;
        }
        *cache.days.entry(at_min).or_insert_with(|| {
            let t = rune::LocalTime::at(ms);
            (t.year, t.month, t.day)
        })
    })
}
