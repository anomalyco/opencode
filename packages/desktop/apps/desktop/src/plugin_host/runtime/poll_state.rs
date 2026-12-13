//! Explicit per-window quiescent poll gate (`PluginPollState`) for awake plugin VMs.
//!
//! When all running window and app-half VMs are clean—no pending events, requests, media/embed/
//! timeline/watcher/process/socket/dormant work, no changed watched/transcript/active_render_anchor
//! stamps, no waker or script-version bumps, no newly armed earlier `Script::next_deadline()` or
//! `next_dormant_at`, and `now` strictly before `next_vm_timer_at`, `next_dormant_at`, and
//! `next_sleep_check_at`—`lifecycle::poll` skips `script.poll` FFI, media polls, and sleep sweeps.

mod quiescence;

use quiescence::QuiescentCleanEntry;
pub(crate) use quiescence::{
    ZeroVmStamp, check_quiescent, check_zero_vm_quiescent, is_plugins_quiescent, settle,
};

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Tx, WakeKey};

use crate::App;
use crate::plugin_host::PluginHost;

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

/// Explicit per-window quiescent poll state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PluginPollState {
    /// At least one input, timer, waker, or host signal may have work; run a full `lifecycle::poll`.
    #[default]
    Dirty,
    /// Zero window-half VMs and zero app-half VMs were running and clean at `armed_at`; skip
    /// `servers::poll_actions`, `dormant::readiness`, `host_queues_clean`, `app_half::probe_idle`,
    /// and `tooltip::poll` until `stamp` moves, a queue fills, or `due` arrives.
    ZeroVmQuiescent {
        armed_at: f64,
        due: f64,
        stamp: ZeroVmStamp,
    },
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
    CheckZeroVm {
        now: f64,
        stamp: ZeroVmStamp,
        queues_clean: bool,
    },
    MarkDirty,
    SettledZeroVm {
        now: f64,
        next_dormant_at: Option<f64>,
        stamp: ZeroVmStamp,
        can_arm: bool,
    },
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
        (PluginPollState::Dirty | PluginPollState::ZeroVmQuiescent { .. }, PollEvent::Check(_)) => {
            *state = PluginPollState::Dirty;
            PollEffect::RunFullPoll
        }
        (
            PluginPollState::ZeroVmQuiescent { armed_at, due, stamp },
            PollEvent::CheckZeroVm { now, stamp: cur, queues_clean },
        ) => {
            if queues_clean
                && now.is_finite()
                && now >= armed_at
                && now + 1e-6 < due
                && cur == stamp
            {
                PollEffect::SkipQuiescent
            } else {
                *state = PluginPollState::Dirty;
                PollEffect::RunFullPoll
            }
        }
        (_, PollEvent::CheckZeroVm { .. }) => {
            *state = PluginPollState::Dirty;
            PollEffect::RunFullPoll
        }
        (_, PollEvent::SettledZeroVm { now, next_dormant_at, stamp, can_arm }) => {
            if can_arm && now.is_finite() && next_dormant_at.is_none_or(|d| now + 1e-6 < d) {
                *state = PluginPollState::ZeroVmQuiescent {
                    armed_at: now,
                    due: next_dormant_at.unwrap_or(f64::INFINITY),
                    stamp,
                };
            } else {
                *state = PluginPollState::Dirty;
            }
            PollEffect::RunFullPoll
        }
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
    clean_cert: Cell<Option<QuiescentCleanEntry>>,
    pub(super) last_polled_wake_seq: Cell<u64>,
    last_vm_ver: RefCell<Vec<(u64, u64)>>,
}

impl PluginPollSlot {
    #[inline]
    pub(super) fn last_vm_version(&self, vm: u64) -> Option<u64> {
        self.last_vm_ver
            .borrow()
            .iter()
            .find(|&&(id, _)| id == vm)
            .map(|&(_, v)| v)
    }

    #[inline]
    pub(super) fn set_vm_version(&self, vm: u64, ver: u64) {
        let mut list = self.last_vm_ver.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|(id, _)| *id == vm) {
            entry.1 = ver;
        } else {
            list.push((vm, ver));
        }
    }

    pub(super) fn retain_vms(&self, keep: impl Fn(u64) -> bool) {
        let mut list = self.last_vm_ver.borrow_mut();
        list.retain(|&(id, _)| keep(id));
        let target = list.len().max(8);
        if list.capacity() > target.saturating_mul(2) {
            list.shrink_to(target);
        }
    }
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
        slot.clean_cert.set(None);
    }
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
