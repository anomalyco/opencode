//! Explicit state machine for keyed shell timer and activity-clock wakes (`shells::poll`).

use std::cell::Cell;

use rune::{Tx, WakeKey};

use super::Due;
use crate::SubagentsHost;

/// Even static wake keys (`cold_pack.rs` reserves odd keys via `hash | 1`).
pub(super) const SHELL_TIMER_WAKE_KEY: WakeKey = WakeKey::new(0x7368_6c5f_7469_6d72);
pub(super) const SHELL_CLOCK_WAKE_KEY: WakeKey = WakeKey::new(0x7368_6c5f_636c_6f62);

/// Explicit state of one keyed wake slot on [`super::Shells`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum WakeState {
    #[default]
    Idle,
    Armed {
        due_ms: i64,
        at_clock: f64,
    },
}

/// Pure effect emitted by [`step_wake`] for [`sync_wake`] to apply on [`Tx`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WakeEffect {
    Keep,
    Arm(f64),
    Cancel,
}

/// True when `state` already covers `due_ms` on `now_clock` without excessive wall-clock drift.
pub(super) fn wake_covers(state: WakeState, due_ms: i64, now_ms: i64, now_clock: f64) -> bool {
    let wait_s = (due_ms - now_ms).max(0) as f64 / 1000.0;
    matches!(
        state,
        WakeState::Armed { due_ms: ms, at_clock: clk }
            if ms == due_ms && clk > now_clock + 1e-6 && clk - now_clock <= wait_s + 0.5
    )
}

/// Pure transition for one keyed wake slot.
pub(super) fn step_wake(
    state: &mut WakeState,
    due_ms: Option<i64>,
    now_ms: i64,
    now_clock: f64,
) -> WakeEffect {
    match (*state, due_ms) {
        (WakeState::Idle, None) => WakeEffect::Keep,
        (WakeState::Armed { .. }, None) => {
            *state = WakeState::Idle;
            WakeEffect::Cancel
        }
        (cur, Some(due_ms)) if wake_covers(cur, due_ms, now_ms, now_clock) => WakeEffect::Keep,
        (_, Some(due_ms)) => {
            let at = now_clock + (due_ms - now_ms).max(0) as f64 / 1000.0;
            *state = WakeState::Armed {
                due_ms,
                at_clock: at,
            };
            WakeEffect::Arm(at)
        }
    }
}

/// Applies [`step_wake`] to `cell` and dispatches the resulting keyed wake/cancel onto `tx`.
pub(super) fn sync_wake(
    cell: &Cell<WakeState>,
    key: WakeKey,
    due_ms: Option<i64>,
    now_ms: i64,
    now_clock: f64,
    tx: &mut Tx,
) {
    let mut state = cell.get();
    let effect = step_wake(&mut state, due_ms, now_ms, now_clock);
    cell.set(state);
    match effect {
        WakeEffect::Keep => {}
        WakeEffect::Arm(at) => tx.wake_at_key(key, at),
        WakeEffect::Cancel => tx.cancel_wake(key),
    }
}

/// True when no shell timer or active 1 Hz activity clock is due and both wakes are synced.
pub(super) fn is_quiet(
    timer_wake: WakeState,
    clock_wake: WakeState,
    next_timer: Option<i64>,
    clock_active: bool,
    now_ms: i64,
    now_clock: f64,
) -> bool {
    let timer_ok = match next_timer {
        None => matches!(timer_wake, WakeState::Idle),
        Some(next) => next > now_ms && wake_covers(timer_wake, next, now_ms, now_clock),
    };
    if !timer_ok {
        return false;
    }
    if clock_active {
        wake_covers(
            clock_wake,
            (now_ms.div_euclid(1000) + 1) * 1000,
            now_ms,
            now_clock,
        )
    } else {
        matches!(clock_wake, WakeState::Idle)
    }
}

/// Whether `due` should wake and fire under window visibility `visible`. Visual shell-output polls
/// pause while hidden; non-visual stop/end timeouts (`Due::Machine`) keep running.
fn timer_active(due: &Due, visible: bool) -> bool {
    match due {
        Due::Machine { .. } => true,
        Due::TailWait { .. } | Due::FollowWait { .. } => visible,
    }
}

/// Earliest deadline (ms) among `timers` active under `visible`.
fn next_timer_due(timers: &[(i64, Due)], visible: bool) -> Option<i64> {
    timers
        .iter()
        .filter(|entry| timer_active(&entry.1, visible))
        .map(|(at, _)| *at)
        .min()
}

/// True when any entry in `timers` is active under `visible`.
pub(super) fn has_active_timer(timers: &[(i64, Due)], visible: bool) -> bool {
    timers.iter().any(|(_, due)| timer_active(due, visible))
}

/// True when any entry in `timers` is active under `visible` and due at or before `now_ms`.
pub(super) fn has_due_timer(timers: &[(i64, Due)], now_ms: i64, visible: bool) -> bool {
    timers
        .iter()
        .any(|(at, due)| *at <= now_ms && timer_active(due, visible))
}

/// Drains entries from `timers` that are active under `visible` and due at or before `now_ms`,
/// retaining future timers and hidden-deferred visual timers in place so uncovering drains them.
pub(super) fn take_due_timers(
    timers: &mut Vec<(i64, Due)>,
    now_ms: i64,
    visible: bool,
) -> Vec<(i64, Due)> {
    let (due, later): (Vec<_>, Vec<_>) = std::mem::take(timers)
        .into_iter()
        .partition(|(at, d)| *at <= now_ms && timer_active(d, visible));
    *timers = later;
    due
}

/// Syncs the keyed timer and 1 Hz activity-clock wakes for `host`, seeding and ticking the
/// host's dedicated activity-clock slot while the window is visible and the panel is open over
/// running work (`ours.md` §3.2). While hidden, visual shell-output timers and the 1 Hz clock are
/// cancelled/disarmed; `Shells::timers_quiet` stays visibility-free so uncovering immediately
/// re-enters `shells::poll` to drain deferred tail waits and refresh the clock.
/// Returns `true` iff the activity clock slot was updated.
pub(super) fn sync_poll_wakes(host: &mut dyn SubagentsHost, now_ms: Option<i64>, tx: &mut Tx) -> bool {
    let visible = tx.window_visible();
    let (next_timer, clock_active, wakes_idle) = {
        let sh = host.shells();
        (
            next_timer_due(&sh.timers, visible),
            visible && sh.activity.is_open() && sh.has_running_work(),
            matches!(sh.timer_wake.get(), WakeState::Idle)
                && matches!(sh.clock_wake.get(), WakeState::Idle),
        )
    };
    if next_timer.is_none() && !clock_active && wakes_idle {
        return false;
    }
    let now_ms = now_ms.unwrap_or_else(|| host.now_ms());
    let now_clock = host.clock();
    sync_wake(
        &host.shells().timer_wake,
        SHELL_TIMER_WAKE_KEY,
        next_timer,
        now_ms,
        now_clock,
        tx,
    );
    if clock_active {
        let second = now_ms.div_euclid(1000);
        sync_wake(
            &host.shells().clock_wake,
            SHELL_CLOCK_WAKE_KEY,
            Some((second + 1) * 1000),
            now_ms,
            now_clock,
            tx,
        );
        if host.stored_activity_clock_sec() != Some(second) {
            host.set_activity_clock_sec(second);
            return true;
        }
    } else {
        sync_wake(
            &host.shells().clock_wake,
            SHELL_CLOCK_WAKE_KEY,
            None,
            now_ms,
            now_clock,
            tx,
        );
    }
    false
}
