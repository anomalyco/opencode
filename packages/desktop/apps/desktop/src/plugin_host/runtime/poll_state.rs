//! Explicit per-window quiescent poll gate (`PluginPollState`) for awake plugin VMs.
//!
//! When all running window and app-half VMs are clean—no pending events, requests, media/embed/
//! timeline/watcher/process/socket/dormant work, no changed watched/transcript/active_render_anchor
//! stamps, no waker or script-version bumps, no newly armed earlier `Script::next_deadline()` or
//! `next_dormant_at`, and `now` strictly before `next_vm_timer_at`, `next_dormant_at`, and
//! `next_sleep_check_at`—`lifecycle::poll` skips `script.poll` FFI, media polls, and sleep sweeps.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Tx, WakeKey};

use super::{app_half, dormant, hot};
use crate::App;
use crate::plugin_host::{Overlay, PluginHost, epoch, project_request, services};

/// Active-sleep check cadence (seconds) while awake plugin VMs stay quiescent:
/// `dormant_sweep::ACTIVE_SWEEP_SECS` is 20 s, so a 1 s wake cadence keeps dormancy responsive
/// without running `lifecycle::poll` at 165 Hz.
pub(crate) const QUIESCENT_SLEEP_CHECK_SECS: f64 = 1.0;

/// Keyed Rune frame wake ensuring `lifecycle::poll` wakes at the earliest pending JS timer or
/// live deferred-task deadline (`Script::next_deadline()`), including timers armed outside
/// `Script::poll` (for example via `spawn_fn_with(..., None)` or `eval_fn`).
const PLUGIN_TIMER_WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_746d_7231);

/// Explicit readiness of dormant plugin wake work on a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DormantReadiness {
    Idle,
    DueAfter(f64),
    ReadyNow,
}

/// Monotonic even `WakeKey` allocator (`+2`, disjoint from odd hashed keys like `cold_pack`)
/// so multiple `App` / `Dormant` instances (e.g. Storybook) never collide on dormant idle wakes.
static NEXT_DORMANT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x646f_726d_616e_0000);

/// Explicit state machine tracking a window's keyed wake for deferred dormant `Wait::Idle`
/// plugins (`quiet < idle::AFTER`) or launch-trace holds, stored in `tx.clock()` coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum DormantWakeState {
    #[default]
    Disarmed,
    Armed {
        due_clock: f64,
    },
}

#[derive(Clone, Copy, Debug)]
enum DormantWakeEvent {
    Sync { now: f64, due_clock: Option<f64> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DormantWakeEffect {
    None,
    Arm(f64),
    Cancel,
}

fn step_dormant_wake(state: &mut DormantWakeState, event: DormantWakeEvent) -> DormantWakeEffect {
    let DormantWakeEvent::Sync { now, due_clock } = event;
    match (*state, due_clock) {
        (DormantWakeState::Disarmed, None) => DormantWakeEffect::None,
        (DormantWakeState::Armed { .. }, None) => {
            *state = DormantWakeState::Disarmed;
            DormantWakeEffect::Cancel
        }
        (_, Some(due)) if !due.is_finite() => {
            if matches!(*state, DormantWakeState::Armed { .. }) {
                *state = DormantWakeState::Disarmed;
                DormantWakeEffect::Cancel
            } else {
                DormantWakeEffect::None
            }
        }
        // Keep the armed wake untouched while strictly in the future and no meaningfully earlier
        // deadline arrived: prevents per-frame `TxCold` churn from `quiet_for()` jitter or active
        // input sliding `now + (AFTER - quiet)` forward.
        (DormantWakeState::Armed { due_clock: armed }, Some(due))
            if due > now && armed > now + 1e-6 && due + 1e-2 >= armed =>
        {
            DormantWakeEffect::None
        }
        (_, Some(due)) => {
            *state = DormantWakeState::Armed { due_clock: due };
            DormantWakeEffect::Arm(due)
        }
    }
}

/// Per-`Dormant` interior-mutable keyed wake handle with a unique even `WakeKey`.
pub(super) struct DormantWake {
    state: Cell<DormantWakeState>,
    key: WakeKey,
}

impl Default for DormantWake {
    fn default() -> Self {
        Self {
            state: Cell::new(DormantWakeState::Disarmed),
            key: WakeKey::new(NEXT_DORMANT_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
        }
    }
}

impl DormantWake {
    /// Syncs this instance's keyed wake against `readiness` on `tx` and returns the armed
    /// `tx.clock()` deadline, if any.
    pub(super) fn sync(&self, readiness: DormantReadiness, tx: &mut Tx) -> Option<f64> {
        let now = tx.clock();
        let due_clock = match readiness {
            DormantReadiness::DueAfter(rem) if rem.is_finite() => Some(now + rem.max(0.0)),
            _ => None,
        };
        let mut state = self.state.get();
        let effect = step_dormant_wake(&mut state, DormantWakeEvent::Sync { now, due_clock });
        self.state.set(state);
        match effect {
            DormantWakeEffect::None => {}
            DormantWakeEffect::Arm(due) => tx.wake_at_key(self.key, due),
            DormantWakeEffect::Cancel => tx.cancel_wake(self.key),
        }
        match state {
            DormantWakeState::Disarmed => None,
            DormantWakeState::Armed { due_clock } => Some(due_clock),
        }
    }
}

/// Maximum tolerated per-frame sample jitter (seconds) before re-anchoring a window's cached
/// `window_now - app_now` clock offset.
const APP_CLOCK_OFFSET_DRIFT_SECS: f64 = 0.01;

/// Explicit state machine tracking whether [`PLUGIN_TIMER_WAKE_KEY`] is armed on this window's
/// `Tx`, avoiding redundant `TxCold` allocations when no JS timer is pending or unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TimerWakeState {
    #[default]
    Idle,
    Armed {
        due: f64,
    },
}

/// Input event driving [`TimerWakeState`].
#[derive(Clone, Copy, Debug)]
enum TimerWakeEvent {
    Sync { now: f64, next: Option<f64> },
}

/// Effect returned by [`step_timer_wake`] for the caller to apply to `Tx`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TimerWakeEffect {
    None,
    Arm(f64),
    Cancel,
}

/// Pure transition function for [`TimerWakeState`].
fn step_timer_wake(state: &mut TimerWakeState, event: TimerWakeEvent) -> TimerWakeEffect {
    let TimerWakeEvent::Sync { now, next } = event;
    match (*state, next) {
        (TimerWakeState::Idle, None) => TimerWakeEffect::None,
        (TimerWakeState::Armed { .. }, None) => {
            *state = TimerWakeState::Idle;
            // Required even when a timer just fired on `now`: within a same-clock multi-poll
            // turn (`drain_turn`), a previously armed future key may still sit in `pending`.
            TimerWakeEffect::Cancel
        }
        (TimerWakeState::Armed { due: armed }, Some(due))
            if due > now && armed.to_bits() == due.to_bits() =>
        {
            TimerWakeEffect::None
        }
        (_, Some(due)) => {
            *state = TimerWakeState::Armed { due };
            TimerWakeEffect::Arm(due)
        }
    }
}

#[inline]
fn sync_timer_wake(slot: &PluginPollSlot, now: f64, next: Option<f64>, tx: &mut Tx) {
    let mut wake_state = slot.timer_wake.get();
    let effect = step_timer_wake(&mut wake_state, TimerWakeEvent::Sync { now, next });
    slot.timer_wake.set(wake_state);
    match effect {
        TimerWakeEffect::None => {}
        TimerWakeEffect::Arm(due) => tx.wake_at_key(PLUGIN_TIMER_WAKE_KEY, due),
        TimerWakeEffect::Cancel => tx.cancel_wake(PLUGIN_TIMER_WAKE_KEY),
    }
}

/// Translates an `AppHalf` deadline (`app_due` on `app_half::clock_now`) into this window's
/// clock domain (`window_now`) using a cached per-window offset so identical `app_due` values
/// map to bit-identical window deadlines across frames without `TxCold` wake churn.
fn translate_app_deadline(
    slot: &PluginPollSlot,
    window_now: f64,
    app_now: f64,
    app_due: f64,
) -> f64 {
    if !window_now.is_finite() || !app_now.is_finite() {
        return app_due;
    }
    if app_due <= app_now {
        return window_now;
    }
    let sample = window_now - app_now;
    let offset = match slot.app_clock_offset.get() {
        Some(cached) if (sample - cached).abs() <= APP_CLOCK_OFFSET_DRIFT_SECS => cached,
        _ => {
            slot.app_clock_offset.set(Some(sample));
            sample
        }
    };
    let due = app_due + offset;
    // If a slow-frame cached offset makes a still-future app deadline appear already due,
    // re-anchor once to the tighter current offset so the window sleeps until the true deadline.
    if due <= window_now + 1e-6 {
        slot.app_clock_offset.set(Some(sample));
        app_due + sample
    } else {
        due
    }
}

#[inline]
fn merge_deadline(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Explicit per-window quiescent poll state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PluginPollState {
    /// At least one input, timer, waker, or host signal may have work; run a full `lifecycle::poll`.
    #[default]
    Dirty,
    /// All running window and app-half VMs were clean at `armed_at`; skip `script.poll` FFI,
    /// media polls, and sleep sweeps until any watermark moves or a deadline arrives.
    Quiescent {
        armed_at: f64,
        next_vm_timer_at: Option<f64>,
        next_dormant_at: Option<f64>,
        next_sleep_check_at: f64,
        watched_stamp: u64,
        transcript_stamp: (u64, u64),
        session_signal_seq: (u64, u64),
        active_render_anchor: u64,
        epoch: u64,
        store_gen: u64,
        wake_seq: u64,
        vm_fingerprint: u64,
    },
}

/// Current-frame probe passed to [`step`] via [`PollEvent::Check`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuiescentProbe {
    pub(crate) now: f64,
    pub(crate) live_next_timer_at: Option<f64>,
    pub(crate) live_dormant_at: Option<f64>,
    pub(crate) watched_stamp: u64,
    pub(crate) transcript_stamp: (u64, u64),
    pub(crate) session_signal_seq: (u64, u64),
    pub(crate) active_render_anchor: u64,
    pub(crate) any_running_watches_raw_transcript: bool,
    pub(crate) any_running_watches_session_transcript: bool,
    pub(crate) epoch: u64,
    pub(crate) store_gen: u64,
    pub(crate) wake_seq: u64,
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
        next_dormant_at: Option<f64>,
        watched_stamp: u64,
        transcript_stamp: (u64, u64),
        session_signal_seq: (u64, u64),
        active_render_anchor: u64,
        epoch: u64,
        store_gen: u64,
        wake_seq: u64,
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
                next_dormant_at,
                next_sleep_check_at,
                watched_stamp,
                transcript_stamp,
                session_signal_seq,
                active_render_anchor,
                epoch,
                store_gen,
                wake_seq,
                vm_fingerprint,
            },
            PollEvent::Check(p),
        ) => {
            // A timer or dormant idle deadline newly armed (or moved earlier) while quiescent
            // breaks quiescence so `lifecycle::poll` runs and syncs keyed wakes cleanly.
            let timer_armed_earlier = match (next_vm_timer_at, p.live_next_timer_at) {
                (None, Some(_)) => true,
                (Some(cached), Some(live)) => live < cached,
                _ => false,
            };
            let dormant_armed_earlier = match (next_dormant_at, p.live_dormant_at) {
                (None, Some(_)) => true,
                (Some(cached), Some(live)) => live < cached,
                _ => false,
            };
            let effective_timer = p.live_next_timer_at;
            let effective_dormant = p.live_dormant_at;
            let clock_ok = p.now.is_finite()
                && p.now >= armed_at
                && p.now + 1e-6 < next_sleep_check_at
                && !timer_armed_earlier
                && !dormant_armed_earlier
                && effective_timer.is_none_or(|t| p.now + 1e-6 < t)
                && effective_dormant.is_none_or(|t| p.now + 1e-6 < t);
            let raw_transcript_ok =
                !p.any_running_watches_raw_transcript || p.transcript_stamp == transcript_stamp;
            let session_transcript_ok =
                !p.any_running_watches_session_transcript || p.session_signal_seq == session_signal_seq;
            if clock_ok
                && p.host_idle_clean
                && p.app_half_clean
                && p.watched_stamp == watched_stamp
                && raw_transcript_ok
                && session_transcript_ok
                && p.active_render_anchor == active_render_anchor
                && p.epoch == epoch
                && p.store_gen == store_gen
                && p.wake_seq == wake_seq
                && p.vm_fingerprint == vm_fingerprint
            {
                if p.transcript_stamp != transcript_stamp
                    || p.session_signal_seq != session_signal_seq
                    || effective_timer.map(f64::to_bits) != next_vm_timer_at.map(f64::to_bits)
                    || effective_dormant.map(f64::to_bits) != next_dormant_at.map(f64::to_bits)
                {
                    *state = PluginPollState::Quiescent {
                        armed_at,
                        next_vm_timer_at: effective_timer,
                        next_dormant_at: effective_dormant,
                        next_sleep_check_at,
                        watched_stamp,
                        transcript_stamp: p.transcript_stamp,
                        session_signal_seq: p.session_signal_seq,
                        active_render_anchor,
                        epoch,
                        store_gen,
                        wake_seq,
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
                next_dormant_at,
                watched_stamp,
                transcript_stamp,
                session_signal_seq,
                active_render_anchor,
                epoch,
                store_gen,
                wake_seq,
                vm_fingerprint,
                host_idle_clean,
                app_half_clean,
            },
        ) => {
            if host_idle_clean
                && app_half_clean
                && now.is_finite()
                && next_vm_timer_at.is_none_or(|t| now + 1e-6 < t)
                && next_dormant_at.is_none_or(|t| now + 1e-6 < t)
            {
                *state = PluginPollState::Quiescent {
                    armed_at: now,
                    next_vm_timer_at,
                    next_dormant_at,
                    next_sleep_check_at: now + QUIESCENT_SLEEP_CHECK_SECS,
                    watched_stamp,
                    transcript_stamp,
                    session_signal_seq,
                    active_render_anchor,
                    epoch,
                    store_gen,
                    wake_seq,
                    vm_fingerprint,
                };
            } else {
                *state = PluginPollState::Dirty;
            }
            PollEffect::RunFullPoll
        }
    }
}

/// Interior-mutable kernel slot wrapper so reading/stepping [`PluginPollState`],
/// [`TimerWakeState`], and the per-window `AppHalf` clock offset never dirties any `Tracked` cell.
#[derive(Default)]
pub(crate) struct PluginPollSlot {
    state: Cell<PluginPollState>,
    timer_wake: Cell<TimerWakeState>,
    app_clock_offset: Cell<Option<f64>>,
}

/// Registered in `PluginHostFeature::register`.
pub(crate) static PLUGIN_POLL_STATE: opencode_kernel::Slot<PluginPollSlot> = opencode_kernel::Slot::new();

/// Polls `images`, `videos`, and `audio` only when `media_wake_seq` advanced or a store has
/// pending work, skipping 3 `RefCell::borrow_mut()` polls on idle frames.
pub(super) fn poll_media(
    plugins: &PluginHost,
) -> (bool, bool, Vec<opencode_plugin_runtime::audio::CaptureLevel>, Vec<(String, u32)>) {
    let seq = plugins.media_wake_seq.load(Ordering::Acquire);
    let woke = plugins.last_media_wake_seq.replace(seq) != seq;
    let img_due = woke || plugins.shared.images.borrow().has_pending();
    let img_c = img_due && plugins.shared.images.borrow_mut().poll();
    let vid_due = woke || plugins.shared.videos.borrow().has_pending();
    let (vid_c, video_c) = if vid_due {
        let mut v = plugins.shared.videos.borrow_mut();
        (v.poll(), v.take_changed())
    } else { (false, Vec::new()) };
    let aud_due = woke || plugins.shared.audio.borrow().has_pending();
    let (aud_c, audio_lv) = if aud_due {
        let mut a = plugins.shared.audio.borrow_mut();
        (a.poll(), a.take_level_updates())
    } else { (false, Vec::new()) };
    (img_c, vid_c | aud_c, audio_lv, video_c)
}

/// Forces this window's [`PluginPollState`] to [`PluginPollState::Dirty`] immediately.
#[inline]
pub(crate) fn mark_dirty(app: &App) {
    if let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) {
        let mut st = slot.state.get();
        let _ = step(&mut st, PollEvent::MarkDirty);
        slot.state.set(st);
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
    any_watches_raw_transcript: bool,
    any_watches_session_transcript: bool,
    queues_clean: bool,
    earliest_deadline: Option<f64>,
    fingerprint: u64,
}

#[inline]
fn mix(acc: u64, v: u64) -> u64 {
    acc.rotate_left(13) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn scan_vms(plugins: &PluginHost, cur_closed_seq: u64, cur_removed_seq: u64) -> VmScan {
    let mut has_running_vm = false;
    let mut any_watches_raw_transcript = false;
    let mut any_watches_session_transcript = false;
    let mut queues_clean = true;
    let mut earliest_deadline = None;
    let mut fingerprint = plugins.list.len() as u64;
    for p in &plugins.list {
        let half = &p.half;
        if let Some(script) = p.script()
            && (half.adopted_vm.get().is_some() || script.vm_id().is_some())
        {
            has_running_vm = true;
            any_watches_raw_transcript |= half.watches_raw_transcript();
            any_watches_session_transcript |= half.watches_session_transcript();
            queues_clean &= !half.procs.has_pending()
                && !half.watchers.has_pending()
                && !half.sockets.has_pending()
                && half.host_window_closed_seq.get() == cur_closed_seq
                && half.workspace_removed_seq.get() == cur_removed_seq;
            earliest_deadline = merge_deadline(earliest_deadline, script.next_deadline());
            fingerprint = mix(fingerprint, half.adopted_vm.get().unwrap_or(0));
            fingerprint = mix(fingerprint, script.version());
            fingerprint = mix(fingerprint, half.epoch.get());
            fingerprint = mix(fingerprint, u64::from(half.signal_mask.get()));
        } else {
            fingerprint = mix(fingerprint, u64::from(p.life.listed()));
        }
    }
    VmScan {
        has_running_vm,
        any_watches_raw_transcript,
        any_watches_session_transcript,
        queues_clean,
        earliest_deadline,
        fingerprint,
    }
}

/// True when every non-VM host queue/subsystem polled by `lifecycle::poll` is completely idle.
fn host_queues_clean(
    app: &App,
    plugins: &PluginHost,
    entry_epoch: u64,
    entry_store_gen: u64,
    dormant_ready: bool,
    timeline_anchor_synced: bool,
) -> bool {
    if entry_epoch != epoch()
        || plugins.last_store_gen.get() != entry_store_gen
        || dormant_ready
        || !timeline_anchor_synced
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
        && slots
            .try_untracked(&services::timeline::TIMELINE_NAV)
            .is_none_or(|t| matches!(t.state, services::timeline::TimelineNavState::Idle))
}

/// Earliest armed JS timer or live deferred-task deadline across all running window halves.
fn earliest_window_timer_at(plugins: &PluginHost) -> Option<f64> {
    let mut earliest = None;
    for p in &plugins.list {
        if let Some(script) = p.script()
            && (p.half.adopted_vm.get().is_some() || script.vm_id().is_some())
        {
            earliest = merge_deadline(earliest, script.next_deadline());
        }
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
}

/// Checks whether `lifecycle::poll` can take the quiescent fast exit on this tick.
///
/// Handles both zero-VM windows (immediate skip only when neither window VMs nor app halves are
/// running) and awake-VM / awake-app-half windows governed by [`PluginPollState`].
pub(crate) fn check_quiescent(app: &App, snap: PollSnap, tx: &mut Tx) -> bool {
    if !allow_quiesce() {
        return false;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    let scan = scan_vms(plugins, cur_closed_seq, cur_removed_seq);
    let dormant_state = dormant::readiness(app, tx.input_waiting());
    let dormant_ready = matches!(dormant_state, dormant::DormantReadiness::ReadyNow);
    let (active_render_anchor, timeline_anchor_synced) = services::timeline::render_anchor_state(app);
    let host_idle_clean = scan.queues_clean
        && host_queues_clean(
            app,
            plugins,
            snap.entry_epoch,
            snap.entry_store_gen,
            dormant_ready,
            timeline_anchor_synced,
        );
    let (app_half_clean, app_now, app_next_timer) = if host_idle_clean {
        let app_now = app_half::clock_now(snap.now);
        let (clean, next) = app_half::probe_idle(app, app_now, snap.entry_epoch, snap.entry_store_gen);
        (clean, app_now, next)
    } else {
        (false, snap.now, None)
    };

    // Truly zero VMs (neither window halves nor process-wide app halves): skip immediately.
    // When any app half is running, keep the 1 s `PluginPollState` cadence for periodic sweeps.
    if !scan.has_running_vm && !app_half::has_running() {
        if let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) {
            sync_timer_wake(slot, snap.now, None, tx);
        }
        if host_idle_clean && app_half_clean {
            let _ = dormant::sync_idle_wake(app, dormant_state, tx);
            return true;
        }
        return false;
    }

    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return false;
    };
    let live_dormant_at = if host_idle_clean {
        dormant::sync_idle_wake(app, dormant_state, tx)
    } else {
        None
    };
    let translated_app_timer = app_next_timer
        .map(|due| translate_app_deadline(slot, snap.now, app_now, due));
    let live_next_timer_at = merge_deadline(scan.earliest_deadline, translated_app_timer);
    let session_signal_seq =
        app.transcript_edits.session_signal_version(snap.transcript_stamp.0, snap.transcript_stamp.1);
    let mut state = slot.state.get();
    let effect = step(
        &mut state,
        PollEvent::Check(QuiescentProbe {
            now: snap.now,
            live_next_timer_at,
            live_dormant_at,
            watched_stamp: snap.watched_stamp,
            transcript_stamp: snap.transcript_stamp,
            session_signal_seq,
            active_render_anchor,
            any_running_watches_raw_transcript: scan.any_watches_raw_transcript,
            any_running_watches_session_transcript: scan.any_watches_session_transcript,
            epoch: snap.entry_epoch,
            store_gen: snap.entry_store_gen,
            wake_seq: snap.entry_wake_seq,
            vm_fingerprint: scan.fingerprint,
            host_idle_clean,
            app_half_clean,
        }),
    );
    slot.state.set(state);
    if effect == PollEffect::SkipQuiescent {
        sync_timer_wake(slot, snap.now, live_next_timer_at, tx);
        true
    } else {
        false
    }
}

/// Records the post-poll state into [`PLUGIN_POLL_STATE`], transitioning to
/// [`PluginPollState::Quiescent`] only when the full poll settled cleanly with zero concurrent
/// waker, epoch, or store races, and syncs [`PLUGIN_TIMER_WAKE_KEY`] to the exact earliest
/// `Script::next_deadline()` (with process-wide `AppHalf` deadlines translated onto this window's
/// clock domain).
pub(crate) fn settle(app: &App, snap: PollSnap, changed: bool, asked: bool, dormant_serviced: bool, tx: &mut Tx) {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else { return; };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let dormant_state = dormant::readiness(app, tx.input_waiting());
    // If `dormant::poll` was skipped this turn and work became ready mid-poll, arm an immediate
    // next-frame wake instead of cancelling the key so the ready dormant plugin wakes next tick.
    let wake_readiness = match dormant_state {
        DormantReadiness::ReadyNow if !dormant_serviced => DormantReadiness::DueAfter(0.0),
        other => other,
    };
    let next_dormant_at = dormant::sync_idle_wake(app, wake_readiness, tx);
    if !allow_quiesce() || changed || asked {
        let window_timer = earliest_window_timer_at(plugins);
        let app_timer = app_half::next_timer_at().map(|due| {
            translate_app_deadline(slot, snap.now, app_half::clock_now(snap.now), due)
        });
        sync_timer_wake(slot, snap.now, merge_deadline(window_timer, app_timer), tx);
        let mut st = slot.state.get();
        let _ = step(&mut st, PollEvent::MarkDirty);
        slot.state.set(st);
        return;
    }
    let exit_epoch = epoch();
    let exit_store_gen = services::store::generation();
    let exit_wake_seq = plugins.wake_seq.load(Ordering::Acquire);
    let exit_transcript = (rune::Tracked::id(&app.transcripts), rune::Tracked::version(&app.transcripts));
    let session_signal_seq =
        app.transcript_edits.session_signal_version(exit_transcript.0, exit_transcript.1);
    let no_concurrent_wake = exit_epoch == snap.entry_epoch
        && exit_store_gen == snap.entry_store_gen
        && exit_wake_seq == snap.entry_wake_seq
        && exit_transcript == snap.transcript_stamp;
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    let scan = scan_vms(plugins, cur_closed_seq, cur_removed_seq);
    let any_live_vm = scan.has_running_vm || app_half::has_running();
    let dormant_ready = matches!(dormant_state, dormant::DormantReadiness::ReadyNow);
    let (active_render_anchor, timeline_anchor_synced) = services::timeline::render_anchor_state(app);
    let host_idle_clean = no_concurrent_wake
        && any_live_vm
        && scan.queues_clean
        && host_queues_clean(
            app,
            plugins,
            exit_epoch,
            exit_store_gen,
            dormant_ready,
            timeline_anchor_synced,
        );
    let app_now = app_half::clock_now(snap.now);
    let (app_half_clean, app_next_timer) = if host_idle_clean {
        app_half::probe_idle(app, app_now, exit_epoch, exit_store_gen)
    } else {
        (false, app_half::next_timer_at())
    };
    let translated_app_timer = app_next_timer
        .map(|due| translate_app_deadline(slot, snap.now, app_now, due));
    let next_vm_timer_at = merge_deadline(scan.earliest_deadline, translated_app_timer);
    sync_timer_wake(slot, snap.now, next_vm_timer_at, tx);
    let mut state = slot.state.get();
    let _ = step(
        &mut state,
        PollEvent::Settled {
            now: snap.now,
            next_vm_timer_at,
            next_dormant_at,
            watched_stamp: snap.watched_stamp,
            transcript_stamp: snap.transcript_stamp,
            session_signal_seq,
            active_render_anchor,
            epoch: exit_epoch,
            store_gen: exit_store_gen,
            wake_seq: exit_wake_seq,
            vm_fingerprint: scan.fingerprint,
            host_idle_clean,
            app_half_clean,
        },
    );
    slot.state.set(state);
}
