//! Group by Date: which day section a session's last activity falls in, and which sections Show's
//! window opens (`dateSectioner`, `dateWindow`, `localeWeekStart`, `view.ts`, `opencode#69418`).

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_i18n::date::Moment;
use rustc_hash::FxHashMap;

use super::sections::show_window_days;
use super::{DateSection, NavSession, SectionHeading, Spec, SpecEntries, ViewInput};
use crate::view::sidebar::recent_view::local_day_cached;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What Show's window does to one date section: `open` lists all of it, a closed one lists only
/// what must show; `more` is the Show more count, on the last open section only.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DateWindow {
    pub open: bool,
    pub more: usize,
}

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

/// Group by Date shows whole sections: every one with a session inside Show's window lists all of
/// it, or the newest one when none has. Each Show more, under the last open section, opens the
/// next. The others list only what must show.
pub(super) fn date_windows(
    specs: &[Spec],
    input: &ViewInput,
    settings: &NavigationSettings,
    is_forced: &dyn Fn(usize, &NavSession) -> bool,
) -> FxHashMap<String, DateWindow> {
    let dates: Vec<(&str, Vec<usize>)> = specs
        .iter()
        .filter(|spec| matches!(spec.heading, Some(SectionHeading::Date(_))))
        .map(|spec| {
            let optional = match &spec.entries {
                SpecEntries::Sessions(entries) => {
                    entries.iter().map(|e| e.idx).filter(|&idx| !is_forced(idx, &input.sessions[idx])).collect()
                }
                SpecEntries::Drafts(_) => Vec::new(),
            };
            (spec.id.as_str(), optional)
        })
        .collect();
    if dates.is_empty() {
        return FxHashMap::default();
    }
    let since = show_window_days(settings).map(|days| input.now.saturating_sub(days.saturating_mul(DAY_MS)));
    let held: Vec<&(&str, Vec<usize>)> = dates.iter().filter(|(_, optional)| !optional.is_empty()).collect();
    let reached = held
        .iter()
        .filter(|(_, optional)| optional.iter().any(|&idx| since.is_none_or(|since| input.sessions[idx].activity >= since)))
        .count();
    let extra: usize = dates.iter().map(|(id, _)| input.expanded.get(*id).copied().unwrap_or(0)).sum();
    let count = held.len().min(reached.max(held.len().min(1)).saturating_add(extra));
    let later: usize = held[count..].iter().map(|(_, optional)| optional.len()).sum();
    let last_open = count.checked_sub(1).map(|i| held[i].0);
    dates
        .iter()
        .map(|&(id, _)| {
            let open = held[..count].iter().any(|(held_id, _)| *held_id == id);
            let more = if last_open == Some(id) { later } else { 0 };
            (id.to_owned(), DateWindow { open, more })
        })
        .collect()
}
