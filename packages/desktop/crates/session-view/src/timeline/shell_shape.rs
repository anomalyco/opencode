//! Resolves how a shell event disclosure's parent row is currently rendered in a session's active
//! projection so stale `:solo:sh:` or `:item-{k}:sh:` keys stop streaming after a row changes
//! shape (e.g. a single-shell tile grows into a multi-shell group, or `Timeline icon tiles` /
//! `Timeline detail` is toggled).

use opencode_kit::model::{self, Message, Transcript};

use super::{RowContent, TurnRowKind, group_hash, row_build, rows};
use crate::TimelineHost;
use crate::activity::events::{Event, Kind, Verb};
use crate::turns::{self, Block, Step};

/// How a shell event's parent row is currently rendered in the session's active projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellEventRowShape {
    Absent,
    Solo,
    List,
}

fn is_solo_shell(e: &Event) -> bool {
    e.kind == Kind::Shell && e.title.is_some() && e.verb != Verb::Updated
}

/// Whether `steps` renders via `activity::event_row::single_tile` when `Timeline icon tiles` is
/// enabled (matching `event_row::view_tiles`).
pub(crate) fn steps_render_solo(steps: &[Step<'_>], work_group: bool) -> bool {
    if work_group {
        let evs = crate::activity::label::work_events(steps);
        return matches!(evs.as_slice(), [e] if is_solo_shell(e));
    }
    let mut single = false;
    for st in steps {
        if let Some(e) = crate::activity::label::step_event(st) {
            if single || !is_solo_shell(&e) {
                return false;
            }
            single = true;
        }
    }
    single
}

fn shell_events_shape(
    events: &[Event],
    tiles: bool,
    shell_id: &str,
    item_index: Option<usize>,
) -> ShellEventRowShape {
    if let [e] = events
        && is_solo_shell(e)
    {
        if e.shell.as_deref() != Some(shell_id) {
            return ShellEventRowShape::Absent;
        }
        return if tiles {
            ShellEventRowShape::Solo
        } else if item_index.is_none_or(|i| i == 0) {
            ShellEventRowShape::List
        } else {
            ShellEventRowShape::Absent
        };
    }
    let mut titled = events.iter().filter(|e| e.kind == Kind::Shell && e.title.is_some());
    let found = match item_index {
        Some(i) => titled.nth(i).is_some_and(|e| e.shell.as_deref() == Some(shell_id)),
        None => titled.any(|e| e.shell.as_deref() == Some(shell_id)),
    };
    if found { ShellEventRowShape::List } else { ShellEventRowShape::Absent }
}

fn notice_shell_shape(
    n: &model::Notice,
    tiles: bool,
    shell_id: &str,
    item_index: Option<usize>,
) -> ShellEventRowShape {
    let evs: Vec<_> = crate::activity::events::notice_event(n).into_iter().collect();
    shell_events_shape(&evs, tiles, shell_id, item_index)
}

fn range_steps<'a>(
    t: &'a Transcript,
    start: usize,
    end: usize,
    locs: &[turns::Loc],
    script_diffs: bool,
) -> Option<Vec<Step<'a>>> {
    let hi = end.min(t.messages.len());
    group_hash::steps_from_locs(locs, t.messages.get(start..hi)?, script_diffs)
}

fn nested_work_matches(
    steps: &[Step<'_>],
    nid: &str,
    shell_id: &str,
    item_index: Option<usize>,
) -> ShellEventRowShape {
    let has = steps
        .iter()
        .skip_while(|st| !matches!(st, Step::Notice(n) if n.id == nid))
        .take_while(|st| {
            matches!(st, Step::Notice(n) if crate::activity::events::notice_event(n).is_some())
        })
        .filter_map(crate::activity::label::step_event)
        .filter(|e| e.kind == Kind::Shell && e.title.is_some())
        .nth(item_index.unwrap_or(0))
        .is_some_and(|e| e.shell.as_deref() == Some(shell_id));
    if has { ShellEventRowShape::List } else { ShellEventRowShape::Absent }
}

fn with_fallback_group_steps<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    start: usize,
    end: usize,
    live: bool,
    group_key: &str,
    f: impl FnOnce(&[Step<'_>]) -> ShellEventRowShape,
) -> ShellEventRowShape {
    let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
    let hi = end.min(visible.len());
    if start > hi {
        return ShellEventRowShape::Absent;
    }
    let blocks = row_build::fold_span(s, t, visible, start..hi, live);
    let Some(Block::Group { steps, .. }) =
        blocks.iter().find(|b| matches!(b, Block::Group { key, .. } if key == group_key))
    else {
        return ShellEventRowShape::Absent;
    };
    f(steps)
}

/// Validates that `parent` exists in `session`'s current timeline projection and returns whether
/// it currently renders as a single-shell tile (`Solo`) or a collapsible item list (`List`).
pub(crate) fn shell_event_row_shape<S: TimelineHost>(
    s: &S,
    session: &str,
    parent: &str,
    nested: bool,
    shell_id: &str,
    item_index: Option<usize>,
) -> ShellEventRowShape {
    let tiles = s.timeline_tiles();
    let script_diffs = s.full_codemode(session);
    s.with_transcript(session, |t| {
        let proj = rows(s, t);
        if nested {
            let Some((outer, work_tail)) = parent.split_once(":events:") else {
                return ShellEventRowShape::Absent;
            };
            let nid = work_tail.strip_prefix("work-").unwrap_or("");
            let Some(row) = proj.rfind_key(outer) else {
                return ShellEventRowShape::Absent;
            };
            let RowContent::Turn { start, end, detail, .. } = &row.content else {
                return ShellEventRowShape::Absent;
            };
            return match &detail.kind {
                TurnRowKind::Group { group, fold: None, .. } => {
                    range_steps(t, *start, *end, group, script_diffs).map_or(
                        ShellEventRowShape::Absent,
                        |steps| nested_work_matches(&steps, nid, shell_id, item_index),
                    )
                }
                TurnRowKind::Fallback { fold: None } => {
                    with_fallback_group_steps(s, t, *start, *end, detail.live, outer, |steps| {
                        nested_work_matches(steps, nid, shell_id, item_index)
                    })
                }
                _ => ShellEventRowShape::Absent,
            };
        }
        if let Some(nid) = parent.strip_prefix("ev-") {
            if let Some(row) = proj.rfind_key(&format!("n-{nid}"))
                && let RowContent::Notice { message, .. } = &row.content
                && let Some(Message::Notice(n)) = t.messages.get(*message as usize)
            {
                return notice_shell_shape(n, tiles, shell_id, item_index);
            }
            if let Some(row) = proj.rfind_key(&format!("c-ev-{nid}"))
                && let RowContent::PendingNotice(id, _, _) = &row.content
                && &**id == nid
                && let Some(n) =
                    s.inbox_for(session).and_then(|ib| ib.waiting_notices().find(|n| n.id == nid))
            {
                return notice_shell_shape(n, tiles, shell_id, item_index);
            }
            return ShellEventRowShape::Absent;
        }
        if let Some((group_key, _)) = parent.split_once(":events:") {
            let Some(row) = proj.rfind_key(group_key) else {
                return ShellEventRowShape::Absent;
            };
            let RowContent::Turn { start, end, detail, .. } = &row.content else {
                return ShellEventRowShape::Absent;
            };
            return match &detail.kind {
                TurnRowKind::Group { group, fold: Some(f), .. } if &**f == parent => {
                    let Some(steps) = range_steps(t, *start, *end, group, script_diffs) else {
                        return ShellEventRowShape::Absent;
                    };
                    let evs = crate::activity::label::work_events(&steps);
                    shell_events_shape(&evs, tiles, shell_id, item_index)
                }
                TurnRowKind::Fallback { fold: Some(f) } if &**f == parent => {
                    with_fallback_group_steps(s, t, *start, *end, detail.live, group_key, |steps| {
                        let evs = crate::activity::label::work_events(steps);
                        shell_events_shape(&evs, tiles, shell_id, item_index)
                    })
                }
                _ => ShellEventRowShape::Absent,
            };
        }
        let Some(row) = proj.rfind_key(parent) else {
            return ShellEventRowShape::Absent;
        };
        let RowContent::Turn { start, end, detail, .. } = &row.content else {
            return ShellEventRowShape::Absent;
        };
        let TurnRowKind::Events { group } = &detail.kind else {
            return ShellEventRowShape::Absent;
        };
        let Some(steps) = range_steps(t, *start, *end, group, script_diffs) else {
            return ShellEventRowShape::Absent;
        };
        let evs: Vec<_> = steps.iter().filter_map(crate::activity::label::step_event).collect();
        shell_events_shape(&evs, tiles, shell_id, item_index)
    })
    .unwrap_or(ShellEventRowShape::Absent)
}
