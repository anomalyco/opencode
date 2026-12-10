//! Explicit per-window quiescent poll gate (`PluginPollState`) for awake plugin VMs.
//!
//! When all running window and app-half VMs are clean—no pending events, requests, media/embed/
//! timeline/watcher/process/socket/dormant work, no changed watched/transcript stamps, no waker
//! or timer-epoch bumps, no script-version bumps, no `TimerQuery::Unknown` half, and `now`
//! strictly before both `next_vm_timer_at` and `next_sleep_check_at`—`lifecycle::poll` skips
//! `script.poll` FFI calls, media polls, and active-sleep sweeps in O(1).

use std::cell::Cell;
use std::sync::atomic::Ordering;

use rune_psychoscript::Script;

use super::plugin::{Kind, TimerQuery};
use super::{app_half, dormant, hot};
use crate::App;
use crate::plugin_host::{Overlay, PluginHost, epoch, project_request, services};

/// Active-sleep check cadence (seconds) while awake plugin VMs stay quiescent:
/// `dormant_sweep::ACTIVE_SWEEP_SECS` is 20 s, so a 1 s wake cadence keeps dormancy responsive
/// without running `lifecycle::poll` at 165 Hz.
pub(crate) const QUIESCENT_SLEEP_CHECK_SECS: f64 = 1.0;

thread_local! {
    /// Bumped whenever any window-half VM arms a JS timer (`setTimeout`/`setInterval`/
    /// `task.delay`/`task.wait`/`task.defer`/`AbortSignal.timeout`) so a quiescent window
    /// immediately re-evaluates `next_vm_timer_at` on the next poll.
    static WINDOW_TIMER_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// Returns the current UI-thread window-half timer registration epoch.
#[inline]
pub(crate) fn window_timer_epoch() -> u64 {
    WINDOW_TIMER_EPOCH.get()
}

/// Notes that a plugin VM of `kind` armed a JS timer so the next poll refreshes `next_vm_timer_at`.
#[inline]
pub(crate) fn note_timer_armed(kind: Kind) {
    match kind {
        Kind::Window => WINDOW_TIMER_EPOCH.set(WINDOW_TIMER_EPOCH.get().wrapping_add(1)),
        Kind::App => app_half::bump_wake_seq(),
    }
}

/// Real elapsed clock matching `rune_psychoscript::task::Sched::now()` (`clock + elapsed`), so
/// timers armed during quiescent spans compute deadlines in the same frame as `Sched::delay`.
#[inline]
pub(crate) fn real_clock_now(app: &App) -> f64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    match plugins.clock_anchor.get() {
        Some((clock, at)) => clock + at.elapsed().as_secs_f64(),
        None => *app.clock,
    }
}

/// Explicit per-window quiescent poll state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PluginPollState {
    /// At least one input, timer, waker, or host signal may have work; run a full `lifecycle::poll`.
    #[default]
    Dirty,
    /// All running window and app-half VMs were clean at `armed_at`; skip `script.poll` FFI,
    /// media polls, and sleep sweeps in O(1) until any watermark moves or a deadline arrives.
    Quiescent {
        armed_at: f64,
        next_vm_timer_at: Option<f64>,
        next_sleep_check_at: f64,
        watched_stamp: u64,
        transcript_stamp: (u64, u64),
        epoch: u64,
        store_gen: u64,
        wake_seq: u64,
        timer_epoch: u64,
        vm_fingerprint: u64,
    },
}

/// Current-frame O(1) probe passed to [`step`] via [`PollEvent::Check`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuiescentProbe {
    pub(crate) now: f64,
    pub(crate) watched_stamp: u64,
    pub(crate) transcript_stamp: (u64, u64),
    pub(crate) any_running_watches_transcript: bool,
    pub(crate) epoch: u64,
    pub(crate) store_gen: u64,
    pub(crate) wake_seq: u64,
    pub(crate) timer_epoch: u64,
    pub(crate) vm_fingerprint: u64,
    pub(crate) host_idle_clean: bool,
    pub(crate) app_half_clean: bool,
}

/// Input events driving [`PluginPollState`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum PollEvent {
    Check(QuiescentProbe),
    MarkDirty,
    Settled {
        now: f64,
        next_vm_timer_at: Option<f64>,
        watched_stamp: u64,
        transcript_stamp: (u64, u64),
        epoch: u64,
        store_gen: u64,
        wake_seq: u64,
        timer_epoch: u64,
        vm_fingerprint: u64,
        host_idle_clean: bool,
        app_half_clean: bool,
    },
}

/// Decision returned by [`step`] for the caller (`lifecycle::poll`) to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PollEffect {
    SkipQuiescent,
    RunFullPoll,
}

/// Pure transition function for [`PluginPollState`].
pub(crate) fn step(state: &mut PluginPollState, event: PollEvent) -> PollEffect {
    match (*state, event) {
        (_, PollEvent::MarkDirty) => {
            *state = PluginPollState::Dirty;
            PollEffect::RunFullPoll
        }
        (
            PluginPollState::Quiescent {
                armed_at,
                next_vm_timer_at,
                next_sleep_check_at,
                watched_stamp,
                transcript_stamp,
                epoch,
                store_gen,
                wake_seq,
                timer_epoch,
                vm_fingerprint,
            },
            PollEvent::Check(p),
        ) => {
            let clock_ok = p.now.is_finite()
                && p.now >= armed_at
                && p.now + 1e-6 < next_sleep_check_at
                && next_vm_timer_at.is_none_or(|t| p.now + 1e-6 < t);
            let transcript_ok = !p.any_running_watches_transcript || p.transcript_stamp == transcript_stamp;
            if clock_ok
                && p.host_idle_clean
                && p.app_half_clean
                && p.watched_stamp == watched_stamp
                && transcript_ok
                && p.epoch == epoch
                && p.store_gen == store_gen
                && p.wake_seq == wake_seq
                && p.timer_epoch == timer_epoch
                && p.vm_fingerprint == vm_fingerprint
            {
                if p.transcript_stamp != transcript_stamp {
                    *state = PluginPollState::Quiescent {
                        armed_at,
                        next_vm_timer_at,
                        next_sleep_check_at,
                        watched_stamp,
                        transcript_stamp: p.transcript_stamp,
                        epoch,
                        store_gen,
                        wake_seq,
                        timer_epoch,
                        vm_fingerprint,
                    };
                }
                PollEffect::SkipQuiescent
            } else {
                *state = PluginPollState::Dirty;
                PollEffect::RunFullPoll
            }
        }
        (PluginPollState::Dirty, PollEvent::Check(_)) => PollEffect::RunFullPoll,
        (
            _,
            PollEvent::Settled {
                now,
                next_vm_timer_at,
                watched_stamp,
                transcript_stamp,
                epoch,
                store_gen,
                wake_seq,
                timer_epoch,
                vm_fingerprint,
                host_idle_clean,
                app_half_clean,
            },
        ) => {
            if host_idle_clean
                && app_half_clean
                && now.is_finite()
                && next_vm_timer_at.is_none_or(|t| now + 1e-6 < t)
            {
                *state = PluginPollState::Quiescent {
                    armed_at: now,
                    next_vm_timer_at,
                    next_sleep_check_at: now + QUIESCENT_SLEEP_CHECK_SECS,
                    watched_stamp,
                    transcript_stamp,
                    epoch,
                    store_gen,
                    wake_seq,
                    timer_epoch,
                    vm_fingerprint,
                };
            } else {
                *state = PluginPollState::Dirty;
            }
            PollEffect::RunFullPoll
        }
    }
}

/// Interior-mutable kernel slot wrapper so reading/stepping [`PluginPollState`] never dirties
/// any `Tracked` cell.
#[derive(Default)]
pub(crate) struct PluginPollSlot(Cell<PluginPollState>);

/// Registered in `PluginHostFeature::register`.
pub(crate) static PLUGIN_POLL_STATE: opencode_kernel::Slot<PluginPollSlot> = opencode_kernel::Slot::new();

/// Forces this window's [`PluginPollState`] to [`PluginPollState::Dirty`] immediately.
#[inline]
pub(crate) fn mark_dirty(app: &App) {
    if let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) {
        let mut st = slot.0.get();
        let _ = step(&mut st, PollEvent::MarkDirty);
        slot.0.set(st);
    }
}

#[cfg(feature = "alloc-sites")]
#[inline]
fn allow_quiesce() -> bool {
    false
}

#[cfg(not(feature = "alloc-sites"))]
#[inline]
fn allow_quiesce() -> bool {
    // Keep non-realtime virtual-clock headless scripts running every poll pass unconditionally.
    !crate::headless() || crate::realtime()
}

/// Single-pass, zero-borrow summary of all window-half VMs in `plugins.list`.
struct VmScan {
    has_running_vm: bool,
    any_watches_transcript: bool,
    queues_clean: bool,
    fingerprint: u64,
}

#[inline]
fn mix(acc: u64, v: u64) -> u64 {
    acc.rotate_left(13) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn scan_vms(plugins: &PluginHost, cur_closed_seq: u64, cur_removed_seq: u64) -> VmScan {
    let mut has_running_vm = false;
    let mut any_watches_transcript = false;
    let mut queues_clean = true;
    let mut fingerprint = plugins.list.len() as u64;
    for p in &plugins.list {
        let half = &p.half;
        if let Some(script) = p.script()
            && (half.adopted_vm.get().is_some() || script.vm_id().is_some())
        {
            has_running_vm = true;
            any_watches_transcript |= half.watches_transcript();
            queues_clean &= !half.procs.has_pending()
                && !half.watchers.has_pending()
                && !half.sockets.has_pending()
                && half.host_window_closed_seq.get() == cur_closed_seq
                && half.workspace_removed_seq.get() == cur_removed_seq;
            fingerprint = mix(fingerprint, half.adopted_vm.get().unwrap_or(0));
            fingerprint = mix(fingerprint, script.version());
            fingerprint = mix(fingerprint, half.epoch.get());
        } else {
            fingerprint = mix(fingerprint, u64::from(p.life.listed()));
        }
    }
    VmScan { has_running_vm, any_watches_transcript, queues_clean, fingerprint }
}

/// True when every non-VM host queue/subsystem polled by `lifecycle::poll` is completely idle.
fn host_queues_clean(app: &App, plugins: &PluginHost, entry_epoch: u64, entry_store_gen: u64) -> bool {
    if entry_epoch != epoch()
        || plugins.last_store_gen.get() != entry_store_gen
        || dormant::has_work(app)
        || !plugins.restarts.due.is_empty()
        || plugins.dormant.records.is_dirty()
        || !plugins.dormant.catch_up.is_empty()
        || matches!(plugins.project, project_request::State::Waiting { .. })
        || matches!(&plugins.overlay, Overlay::Popover { flyout, .. } if flyout.due().is_some())
        || plugins.watcher.as_ref().is_some_and(hot::Watcher::has_ready)
        || !plugins.events.borrow().is_empty()
        || !plugins.pending_requests.borrow().is_empty()
        || plugins.shared.images.borrow().has_pending()
        || plugins.shared.videos.borrow().has_pending()
        || plugins.shared.audio.borrow().has_pending()
        || crate::plugin_host::aux_windows::has_open(app)
        || (plugins.boot.is_started() && plugins.synced.get() != crate::plugin_host::contrib::epoch())
    {
        return false;
    }
    let slots = &app.kernel.slots;
    slots
        .try_untracked(&crate::plugin_host::native::embeds::machine::EMBEDS)
        .is_none_or(|e| e.entries.is_empty() && e.pending_cdp.is_empty() && e.inbound_messages.is_empty())
        && !services::timeline::has_render_reader(app)
        && slots
            .try_untracked(&services::timeline::TIMELINE_NAV)
            .is_none_or(|t| matches!(t.state, services::timeline::TimelineNavState::Idle))
}

/// Earliest armed VM timer wake time across all running window halves and app halves.
fn earliest_vm_timer_at(plugins: &PluginHost) -> TimerQuery {
    let mut earliest = app_half::next_timer_at();
    for p in &plugins.list {
        let Some(vm) = p.half.adopted_vm.get().or_else(|| p.script().and_then(Script::vm_id)) else {
            continue;
        };
        earliest = earliest.merge(p.half.timers.borrow().next_wake_at(vm));
    }
    earliest
}

/// Watermarks captured at the start of `lifecycle::poll` so concurrent wakes mid-poll
/// prevent premature quiescence.
#[derive(Clone, Copy)]
pub(crate) struct PollSnap {
    pub(crate) now: f64,
    pub(crate) watched_stamp: u64,
    pub(crate) transcript_stamp: (u64, u64),
    pub(crate) entry_epoch: u64,
    pub(crate) entry_store_gen: u64,
    pub(crate) entry_wake_seq: u64,
    pub(crate) entry_timer_epoch: u64,
}

/// Checks whether `lifecycle::poll` can take the O(1) quiescent fast exit on this tick.
///
/// Handles both zero-VM windows (immediate skip only when neither window VMs nor app halves are
/// running) and awake-VM / awake-app-half windows governed by [`PluginPollState`].
pub(crate) fn check_quiescent(app: &App, snap: PollSnap) -> bool {
    if !allow_quiesce() {
        return false;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    let scan = scan_vms(plugins, cur_closed_seq, cur_removed_seq);
    let host_idle_clean = scan.queues_clean && host_queues_clean(app, plugins, snap.entry_epoch, snap.entry_store_gen);
    let app_half_clean = host_idle_clean && app_half::is_idle_clean(app, snap.now, snap.entry_epoch, snap.entry_store_gen);

    // Truly zero VMs (neither window halves nor process-wide app halves): skip immediately.
    // When any app half is running, keep the 1 s `PluginPollState` cadence for periodic sweeps.
    if !scan.has_running_vm && !app_half::has_running() {
        return host_idle_clean && app_half_clean;
    }

    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return false;
    };
    let mut state = slot.0.get();
    let effect = step(
        &mut state,
        PollEvent::Check(QuiescentProbe {
            now: snap.now,
            watched_stamp: snap.watched_stamp,
            transcript_stamp: snap.transcript_stamp,
            any_running_watches_transcript: scan.any_watches_transcript,
            epoch: snap.entry_epoch,
            store_gen: snap.entry_store_gen,
            wake_seq: snap.entry_wake_seq,
            timer_epoch: snap.entry_timer_epoch,
            vm_fingerprint: scan.fingerprint,
            host_idle_clean,
            app_half_clean,
        }),
    );
    slot.0.set(state);
    effect == PollEffect::SkipQuiescent
}

/// Records the post-poll state into [`PLUGIN_POLL_STATE`], transitioning to
/// [`PluginPollState::Quiescent`] only when the full poll settled cleanly with zero concurrent
/// waker, epoch, store, or timer-registration races and exact timer tracking.
pub(crate) fn settle(app: &App, snap: PollSnap, changed: bool, asked: bool) {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return;
    };
    if !allow_quiesce() || changed || asked {
        let mut st = slot.0.get();
        let _ = step(&mut st, PollEvent::MarkDirty);
        slot.0.set(st);
        return;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let exit_epoch = epoch();
    let exit_store_gen = services::store::generation();
    let exit_wake_seq = plugins.wake_seq.load(Ordering::Acquire);
    let exit_timer_epoch = window_timer_epoch();
    let no_concurrent_wake = exit_epoch == snap.entry_epoch
        && exit_store_gen == snap.entry_store_gen
        && exit_wake_seq == snap.entry_wake_seq
        && exit_timer_epoch == snap.entry_timer_epoch;
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    let scan = scan_vms(plugins, cur_closed_seq, cur_removed_seq);
    let any_live_vm = scan.has_running_vm || app_half::has_running();
    let mut host_idle_clean = no_concurrent_wake
        && any_live_vm
        && scan.queues_clean
        && host_queues_clean(app, plugins, exit_epoch, exit_store_gen);
    let app_half_clean = host_idle_clean && app_half::is_idle_clean(app, snap.now, exit_epoch, exit_store_gen);
    let next_vm_timer_at = if host_idle_clean && app_half_clean {
        match earliest_vm_timer_at(plugins) {
            TimerQuery::None => None,
            TimerQuery::DueAt(t) => Some(t),
            TimerQuery::Unknown => {
                host_idle_clean = false;
                None
            }
        }
    } else {
        None
    };
    let mut state = slot.0.get();
    let _ = step(
        &mut state,
        PollEvent::Settled {
            now: snap.now,
            next_vm_timer_at,
            watched_stamp: snap.watched_stamp,
            transcript_stamp: snap.transcript_stamp,
            epoch: exit_epoch,
            store_gen: exit_store_gen,
            wake_seq: exit_wake_seq,
            timer_epoch: exit_timer_epoch,
            vm_fingerprint: scan.fingerprint,
            host_idle_clean,
            app_half_clean,
        },
    );
    slot.0.set(state);
}
