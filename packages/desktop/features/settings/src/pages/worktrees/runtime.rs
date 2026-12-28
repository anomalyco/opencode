//! Runs the worktree deletes' machine: its effects, timers and the inventory sync.

use std::cell::Cell;

use opencode_i18n::t;
use opencode_kit::path;
use rune::{Tx, WakeKey};

use super::COLLAPSE;
use super::delete::{self, Effect, Event, Skip, Target};
use super::inspect::messages;
use super::list::sessions_in;
use crate::WORKTREE_DELETE_OVERLAY_ID;
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

/// Keyed wake for worktree inspect/delete/collapse timers (`0x0700_0D00_...`, even, disjoint).
const WORKTREE_TIMER_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0D00_0000_0000);

/// Arms `WORKTREE_TIMER_WAKE_KEY` for `earliest` (ms on `s.now_ms()`, offset onto `tx.clock()` so
/// fixture clocks stay compatible) only when the target changed or Rune already consumed the prior
/// wake, and cancels it once no timer remains.
fn sync_timer_wake(armed: &Cell<Option<(i64, f64)>>, now: i64, earliest: Option<i64>, tx: &mut Tx) {
    if let Some(target_ms) = earliest {
        let clock = tx.clock();
        if clock.is_finite() {
            if armed.get().is_some_and(|(armed_target, due_clock)| {
                armed_target == target_ms && due_clock > clock && target_ms > now
            }) {
                return;
            }
            let due_clock = clock + (target_ms.saturating_sub(now).max(0) as f64 / 1000.0);
            if due_clock.is_finite() {
                armed.set(Some((target_ms, due_clock)));
                tx.wake_at_key(WORKTREE_TIMER_WAKE_KEY, due_clock);
                return;
            }
        }
    }
    if armed.take().is_some() {
        tx.cancel_wake(WORKTREE_TIMER_WAKE_KEY);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Due {
    Inspect(u64),
    Delete(u64),
    Collapse(u64),
}

/// Tells the deletes' machine `event` and runs what it asks for.
pub fn dispatch(s: &mut dyn SettingsHost, event: Event) {
    let was_confirming = s.settings_pages().worktrees.delete.confirming();
    let state = std::mem::take(&mut s.settings_pages_mut().worktrees.delete);
    let (next, effects) = delete::step(state, event);
    let is_confirming = next.confirming();
    s.settings_pages_mut().worktrees.delete = next;
    if !was_confirming && is_confirming {
        s.on_overlay_opened(WORKTREE_DELETE_OVERLAY_ID, None);
    } else if was_confirming && !is_confirming {
        s.on_overlay_closed(WORKTREE_DELETE_OVERLAY_ID);
    }
    for e in effects {
        run(s, e);
    }
}

/// Fires the machine's due timers; true when one fired.
pub fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    if !s.settings_pages().worktrees.delete.removed.is_empty() {
        let server = s.active_server_key();
        if s.settings_pages().worktrees.delete.removed.iter().any(|(srv, _)| *srv == server) {
            let keys: Vec<String> = s
                .projects()
                .iter()
                .flat_map(|p| s.project_worktrees(&p.id, &p.directory))
                .map(|d| path::trim(&d).to_owned())
                .collect();
            if s.settings_pages().worktrees.delete.removed.iter().any(|(srv, k)| *srv == server && !keys.contains(k)) {
                dispatch(s, Event::InventorySynced { server, keys });
            }
        }
    }
    let now = s.now_ms();
    let Some(earliest) = s.settings_pages().worktrees.timers.iter().map(|(at, _)| *at).min() else {
        sync_timer_wake(&s.settings_pages().worktrees.armed_wake, now, None, tx);
        return false;
    };
    if earliest > now {
        sync_timer_wake(&s.settings_pages().worktrees.armed_wake, now, Some(earliest), tx);
        return false;
    }
    let st = &mut s.settings_pages_mut().worktrees;
    let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut st.timers).into_iter().partition(|(at, _)| *at <= now);
    st.timers = later;
    for (_, d) in &due {
        let event = match *d {
            Due::Inspect(attempt) => Event::InspectTimedOut { attempt },
            Due::Delete(attempt) => Event::DeleteTimedOut { attempt },
            Due::Collapse(attempt) => {
                // Animate the empty-state wrapper opening when the last collapsed row leaves.
                tx.motion_curve(COLLAPSE);
                Event::CollapseCompleted { attempt }
            }
        };
        dispatch(s, event);
    }
    let next = s.settings_pages().worktrees.timers.iter().map(|(at, _)| *at).min();
    sync_timer_wake(&s.settings_pages().worktrees.armed_wake, now, next, tx);
    !due.is_empty()
}

fn timer(s: &mut dyn SettingsHost, ms: i64, due: Due) {
    let at = s.now_ms() + ms;
    s.settings_pages_mut().worktrees.timers.push((at, due));
}

fn stop(s: &mut dyn SettingsHost, due: Due) {
    s.settings_pages_mut().worktrees.timers.retain(|(_, d)| *d != due);
}

fn is_linked(s: &dyn SettingsHost, target: &Target) -> bool {
    if s.active_server_key() == target.server { !sessions_in(s, &target.directory).is_empty() } else { target.linked }
}

fn run(s: &mut dyn SettingsHost, effect: Effect) {
    match effect {
        Effect::InspectRun { attempt, target, active } => {
            timer(s, delete::INSPECT_TIMEOUT_MS, Due::Inspect(attempt));
            let linked = is_linked(s, &target);
            s.spawn_job(SettingsJob::ForServer {
                server: target.server,
                request: SettingsRequest::InspectWorktree {
                    attempt,
                    directory: target.directory,
                    project_worktree: target.project_worktree,
                    active,
                    linked,
                },
            });
        }
        Effect::InspectStop { attempt } => stop(s, Due::Inspect(attempt)),
        Effect::DeleteRun { attempt, target, force, active } => {
            timer(s, delete::DELETE_TIMEOUT_MS, Due::Delete(attempt));
            let linked = is_linked(s, &target);
            let server = target.server.clone();
            s.spawn_job(SettingsJob::ForServer {
                server,
                request: SettingsRequest::DeleteWorktree {
                    attempt,
                    target,
                    force,
                    active,
                    linked,
                },
            });
        }
        Effect::DeleteTimerStop { attempt } => stop(s, Due::Delete(attempt)),
        Effect::CollapseStart { attempt } => timer(s, delete::COLLAPSE_MS, Due::Collapse(attempt)),
        Effect::Finalize { target } => {
            if s.active_server_key() == target.server {
                s.list_worktrees(&target.project);
            }
        }
        Effect::ToastSkipped { reason } => {
            let why = match reason {
                Skip::Blocked(i) if i.active => t!("settings.workspaces.delete.blocked.active").to_owned(),
                Skip::Blocked(i) => messages(i).into_iter().next().unwrap_or_default(),
                Skip::Failed(Some(m)) => m,
                Skip::Failed(None) | Skip::TimedOut => t!("common.requestFailed").to_owned(),
            };
            s.toast_say(t!("workspace.delete.failed.title").into(), why);
        }
    }
}
