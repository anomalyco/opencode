//! Apply a section's collapse state and time window to its rows.

use std::rc::Rc;

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::dates::DateWindow;
use super::{
    DateSection, FamilyRequest, HiddenMark, NavSession, Row, Section, SectionHeading, SectionKind, SessionEntry,
    Spec, SpecEntries, Status, SubagentView, ViewInput,
};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The windows Show more widens through, in days (`SHOW_STEPS`, `view.ts`, `opencode#69404`).
const SHOW_STEPS: [Option<i64>; 4] = [Some(1), Some(7), Some(30), None];

pub fn show_window_days(settings: &NavigationSettings) -> Option<i64> {
    settings.show_window_days()
}

/// Where a section's time window starts, or `None` when it shows everything (`sectionSince`,
/// `view.ts`, `opencode#69404`). Each Show more click widens to the next step that adds a row.
fn section_since(
    section_id: &str,
    entries: &[SessionEntry],
    input: &ViewInput,
    settings: &NavigationSettings,
    is_forced: &dyn Fn(usize, &NavSession) -> bool,
) -> Option<i64> {
    let base = show_window_days(settings)?;
    let inside = |days: Option<i64>| -> usize {
        entries
            .iter()
            .filter(|e| {
                let s = &input.sessions[e.idx];
                is_forced(e.idx, s)
                    || days.is_none_or(|d| s.activity >= input.now.saturating_sub(d.saturating_mul(DAY_MS)))
            })
            .count()
    };
    let mut reveals: Vec<Option<i64>> = Vec::with_capacity(SHOW_STEPS.len());
    for step in SHOW_STEPS {
        let wider = step.is_none_or(|d| d > base);
        if wider {
            let prev = reveals.last().copied().unwrap_or(Some(base));
            if inside(step) > inside(prev) {
                reveals.push(step);
            }
        }
    }
    let clicks = input.expanded.get(section_id).copied().unwrap_or(0).min(reveals.len());
    let days = if clicks == 0 { Some(base) } else { reveals[clicks - 1] };
    days.map(|d| input.now.saturating_sub(d.saturating_mul(DAY_MS)))
}

pub(super) fn finish(
    item: Spec,
    input: &ViewInput,
    settings: &NavigationSettings,
    date: Option<DateWindow>,
    requests: &FxHashMap<usize, FamilyRequest>,
    status_of: &dyn Fn(usize, &NavSession) -> Status,
    make_session_row: &dyn Fn(SessionEntry) -> Row,
) -> (Section, bool) {
    // Today can't collapse: at midnight its sessions would slide into a collapsed Yesterday.
    let collapsible = item.heading.is_some() && !matches!(item.heading, Some(SectionHeading::Date(DateSection::Today)));
    let collapsed = collapsible && input.collapsed.contains(&item.id);
    let selected_key = input.selected.as_deref();
    let vhdr_key = format!("nav-vhdr-{}", item.id);
    let vmore_key = format!("nav-vmore-{}", item.id);
    let (more, rows, hidden_mark, hidden_sessions, unread, read, running, in_window) = match item.entries {
        SpecEntries::Drafts(drafts) => {
            let in_window = !drafts.is_empty();
            let rows = drafts.into_iter().filter(|d| !collapsed || d.selected).map(Row::Draft).collect();
            let empty_keys: Rc<[(ServerKey, SharedStr)]> = Rc::from([]);
            (0, rows, None, Rc::clone(&empty_keys), Rc::clone(&empty_keys), empty_keys, 0, in_window)
        }
        SpecEntries::Sessions(entries) => {
            let total = entries.len();
            let mut unread: Vec<(ServerKey, SharedStr)> = Vec::new();
            let mut read: Vec<(ServerKey, SharedStr)> = Vec::new();
            let mut running = 0usize;
            for e in &entries {
                let s = &input.sessions[e.idx];
                match status_of(e.idx, s) {
                    Status::Unread | Status::Failed => unread.push((s.server.clone(), s.id.clone())),
                    Status::Idle => read.push((s.server.clone(), s.id.clone())),
                    Status::Working => running += 1,
                    Status::Approval | Status::Question => {}
                }
            }
            let is_forced = |idx: usize, s: &NavSession| {
                selected_key == Some(s.key.as_ref()) || requests.contains_key(&idx) || status_of(idx, s) == Status::Working
            };
            let window_since = match date {
                // An open date section lists all of it; a closed one only what must show.
                Some(window) => (!window.open).then_some(i64::MAX),
                None if matches!(item.kind, SectionKind::Group | SectionKind::Main) => {
                    section_since(&item.id, &entries, input, settings, &is_forced)
                }
                None => None,
            };
            let mut keep = vec![false; total];
            if collapsed {
                for (pos, e) in entries.iter().enumerate() {
                    keep[pos] = selected_key == Some(input.sessions[e.idx].key.as_ref());
                }
            } else if let Some(since) = window_since {
                for (pos, e) in entries.iter().enumerate() {
                    let s = &input.sessions[e.idx];
                    if s.activity >= since || is_forced(e.idx, s) {
                        let mut cur = Some(pos);
                        while let Some(p) = cur {
                            if keep[p] {
                                break;
                            }
                            keep[p] = true;
                            cur = entries[p].parent_pos;
                        }
                    }
                }
                if !input.subagents.is_empty() {
                    for (pos, e) in entries.iter().enumerate() {
                        if !keep[pos]
                            && let Some(ppos) = e.parent_pos
                            && keep[ppos]
                            && entries[ppos].subagents == Some(SubagentView::All)
                        {
                            keep[pos] = true;
                        }
                    }
                }
            } else {
                keep.fill(true);
            }

            let mut kept_count = 0usize;
            let mut hidden_mark = None;
            let mut hidden_sessions: Vec<(ServerKey, SharedStr)> = Vec::new();
            for (pos, e) in entries.iter().enumerate() {
                if keep[pos] {
                    kept_count += 1;
                } else if collapsed {
                    let ses = &input.sessions[e.idx];
                    hidden_sessions.push((ses.server.clone(), ses.id.clone()));
                    let st = status_of(e.idx, ses);
                    if requests.contains_key(&e.idx) {
                        hidden_mark = Some(HiddenMark::Attention);
                    } else if matches!(st, Status::Unread | Status::Failed) && hidden_mark != Some(HiddenMark::Attention) {
                        hidden_mark = Some(HiddenMark::Unread);
                    } else if st == Status::Working && hidden_mark.is_none() {
                        hidden_mark = Some(HiddenMark::Working);
                    }
                }
            }
            let in_window = if !collapsed {
                kept_count > 0
            } else if let Some(since) = window_since {
                entries.iter().any(|e| {
                    let s = &input.sessions[e.idx];
                    s.activity >= since || is_forced(e.idx, s)
                })
            } else {
                !entries.is_empty()
            };
            let mut rows = Vec::with_capacity(kept_count);
            for (pos, mut e) in entries.into_iter().enumerate() {
                if keep[pos] {
                    if collapsed {
                        e.subagents = None;
                        e.more.clear();
                    }
                    rows.push(make_session_row(e));
                }
            }
            let more = if collapsed { 0 } else { date.map_or(total - kept_count, |window| window.more) };
            (
                more,
                rows,
                hidden_mark,
                Rc::from(hidden_sessions),
                Rc::from(unread),
                Rc::from(read),
                running,
                in_window,
            )
        }
    };
    (
        Section {
            id: item.id,
            vhdr_key,
            vmore_key,
            kind: item.kind,
            heading: item.heading,
            collapsible,
            collapsed,
            rows,
            more,
            hidden_mark,
            hidden_sessions,
            unread,
            read,
            running,
        },
        in_window,
    )
}
