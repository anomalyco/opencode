//! Group by Date: which day section a session's last activity falls in (`dateSectioner`,
//! `localeWeekStart`, `view.ts`, `opencode#69418`).

use opencode_i18n::date::Moment;

use super::DateSection;
use crate::view::sidebar::recent_view::local_day_cached;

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
