//! Check VM and host work before skipping a poll or settling back to sleep.

#![forbid(unsafe_code)]

use rune::Tx;

use super::super::dormant::core::{readiness, sync_idle_wake};
use super::super::dormant::host::{
    HostClock, HostQuery, HostU64, PairQuery, PluginDormancyHost, QuiescentCleanKey, TimerQuery,
    ZeroVmStamp,
};
use super::{
    DormantReadiness, PluginPollSlot, PluginPollState, PollEffect, PollEvent, PollSnap,
    QuiescentProbe, step, sync_timer_wake,
};

#[inline]
fn zero_vm_queues_clean(host: &dyn PluginDormancyHost, tx: &Tx) -> bool {
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    host.query(HostQuery::AllowQuiesce)
        && host.scalar(HostU64::RunningVmCount) == 0
        && !host.query(HostQuery::AppHalfHasRunning)
        && !host.query(HostQuery::SidecarHasPendingWork)
        && host.query(HostQuery::CertQueuesClean { focused_pill })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CertTranscriptScope {
    None,
    Raw((u64, u64)),
    SessionSignal((u64, u64)),
    Both { raw: (u64, u64), signal: (u64, u64) },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CertScope {
    ZeroVm(ZeroVmStamp),
    RunningVm { watched_stamp: u64, transcript: CertTranscriptScope, cells: [(u64, u64); 10] },
}

/// Window-owned O(1) clean certificate stored directly on [`PluginPollSlot`] (scoped to watched
/// fast-key + raw/signal transcript versions so streaming token deltas never bust `clean_cert`).
#[derive(Clone, Copy)]
pub(super) struct QuiescentCleanEntry {
    armed_at_bits: u64,
    pub(super) next_due_clock: f64,
    active_render_anchor: u64,
    has_dormant_due: bool,
    key: QuiescentCleanKey,
    scope: CertScope,
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn publish_quiescent_clean(
    host: &dyn PluginDormancyHost,
    slot: &PluginPollSlot,
    pre_key: QuiescentCleanKey,
    armed_at: f64,
    next_due_clock: f64,
    active_render_anchor: u64,
    has_dormant_due: bool,
    scope: CertScope,
) {
    if host.scalar(HostU64::WakeSeq) == pre_key.wake_seq
        && host.scalar(HostU64::MediaWakeSeq) == pre_key.media_wake_seq
        && host.scalar(HostU64::Epoch) == pre_key.epochs[0]
        && host.scalar(HostU64::StoreGen) == pre_key.epochs[3]
        && host.scalar(HostU64::GoalEpoch) == pre_key.epochs[4]
    {
        slot.clean_cert.set(Some(QuiescentCleanEntry {
            armed_at_bits: armed_at.to_bits(),
            next_due_clock,
            active_render_anchor,
            has_dormant_due,
            key: pre_key,
            scope,
        }));
    }
}

fn try_quiescent_clean_hit(
    host: &dyn PluginDormancyHost,
    slot: &PluginPollSlot,
    now: f64,
    tx: &Tx,
    armed_at: f64,
) -> bool {
    let Some(entry) = slot.clean_cert.get() else { return false };
    if entry.armed_at_bits != armed_at.to_bits()
        || now < armed_at
        || now + 1e-6 >= entry.next_due_clock
        || host.query(HostQuery::AppHalfHasRunning)
    {
        return false;
    }
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    if host.query(HostQuery::SidecarHasPendingWork)
        || !host.query(HostQuery::CertQueuesClean { focused_pill })
        || host.capture_quiescent_clean_key(tx, entry.has_dormant_due) != entry.key
    {
        return false;
    }
    match entry.scope {
        CertScope::ZeroVm(stamp) => {
            host.scalar(HostU64::RunningVmCount) == 0
                && host.capture_zero_vm_stamp(tx, entry.has_dormant_due) == stamp
        }
        CertScope::RunningVm { watched_stamp, transcript, cells } => {
            if host.capture_running_vm_cells() != cells
                || !host.query(HostQuery::WatchedStampMatches(watched_stamp))
                || host.render_anchor_state() != (entry.active_render_anchor, true)
            {
                return false;
            }
            match transcript {
                CertTranscriptScope::None => true,
                CertTranscriptScope::Raw(raw) => host.pair(PairQuery::TranscriptCellTv) == raw,
                CertTranscriptScope::SessionSignal(sig) => {
                    let cur = host.pair(PairQuery::TranscriptCellTv);
                    host.pair(PairQuery::SessionSignalVersion(cur.0, cur.1)) == sig
                }
                CertTranscriptScope::Both { raw, signal } => {
                    let cur = host.pair(PairQuery::TranscriptCellTv);
                    cur == raw && host.pair(PairQuery::SessionSignalVersion(cur.0, cur.1)) == signal
                }
            }
        }
    }
}

/// Earliest clock deadline (`f64`, or `f64::INFINITY` if none) for this window's quiescent plugin certificate.
#[inline]
pub(crate) fn plugin_quiescent_clean_due(host: &dyn PluginDormancyHost) -> Option<f64> {
    if host.query(HostQuery::AppHalfHasRunning) {
        return None;
    }
    host.poll_slot_untracked()?.clean_cert.get().map(|e| e.next_due_clock)
}

fn arm_zero_vm_quiescent(
    host: &dyn PluginDormancyHost,
    now: f64,
    tx: &Tx,
    next_dormant_at: Option<f64>,
) {
    let Some(slot) = host.poll_slot_untracked() else { return };
    let can_arm = host.query(HostQuery::AllowQuiesce) && !host.query(HostQuery::MetricsFlagEnabled);
    let stamp = host.capture_zero_vm_stamp(tx, next_dormant_at.is_some());
    let mut state = slot.state.get();
    let _ = step(&mut state, PollEvent::SettledZeroVm { now, next_dormant_at, stamp, can_arm });
    slot.state.set(state);
    slot.clean_cert.set(None);
}

/// Steps [`PluginPollState::ZeroVmQuiescent`] at the top of `lifecycle::poll`, skipping
/// `servers::poll_actions`, `dormant::readiness`, `host_queues_clean`, `app_half::probe_idle`,
/// and `tooltip::poll` when zero VMs are running and every watermark/queue is still clean.
pub(crate) fn check_zero_vm_quiescent(host: &dyn PluginDormancyHost, now: f64, tx: &Tx) -> bool {
    let Some(slot) = host.poll_slot_untracked() else { return false };
    let mut state = slot.state.get();
    let PluginPollState::ZeroVmQuiescent { due, .. } = state else { return false };
    let queues_clean = zero_vm_queues_clean(host, tx);
    let stamp = if queues_clean {
        host.capture_zero_vm_stamp(tx, due.is_finite())
    } else {
        // State transitions to `Dirty` immediately when `queues_clean == false`; avoid stamp work.
        let _ = step(&mut state, PollEvent::MarkDirty);
        slot.state.set(state);
        slot.clean_cert.set(None);
        return false;
    };
    let effect = step(&mut state, PollEvent::CheckZeroVm { now, stamp, queues_clean });
    slot.state.set(state);
    if effect != PollEffect::SkipQuiescent {
        slot.clean_cert.set(None);
    }
    effect == PollEffect::SkipQuiescent
}

/// Read-only probe for `tick_cadence::quiet_extra_skip_mask` (`SKIP_PLUGINS_QUIET`): returns
/// `true` when either [`PluginPollState::ZeroVmQuiescent`] or [`PluginPollState::Quiescent`]
/// remains clean (no due timers/sleep checks, unchanged watermarks, clean host/VM/app-half queues).
pub(crate) fn is_plugins_quiescent(host: &dyn PluginDormancyHost, now: f64, tx: &Tx) -> bool {
    let Some(slot) = host.poll_slot_untracked() else { return false };
    if !host.query(HostQuery::AllowQuiesce) || !now.is_finite() {
        return false;
    }
    match slot.state.get() {
        PluginPollState::Dirty => false,
        PluginPollState::ZeroVmQuiescent { armed_at, due, stamp } => {
            if try_quiescent_clean_hit(host, slot, now, tx, armed_at) {
                return true;
            }
            let has_dormant_due = due.is_finite();
            let pre_key = host.capture_quiescent_clean_key(tx, has_dormant_due);
            let ok = now >= armed_at
                && now + 1e-6 < due
                && zero_vm_queues_clean(host, tx)
                && host.capture_zero_vm_stamp(tx, has_dormant_due) == stamp;
            if ok {
                publish_quiescent_clean(
                    host,
                    slot,
                    pre_key,
                    armed_at,
                    due,
                    0,
                    has_dormant_due,
                    CertScope::ZeroVm(stamp),
                );
            }
            ok
        }
        PluginPollState::Quiescent {
            armed_at,
            next_vm_timer_at,
            next_dormant_at,
            next_sleep_check_at,
            watched_stamp,
            transcript_stamp,
            session_signal_seq,
            active_render_anchor,
            epoch: cached_epoch,
            store_gen,
            wake_seq,
            vm_fingerprint,
        } => {
            if try_quiescent_clean_hit(host, slot, now, tx, armed_at) {
                return true;
            }
            let pre_key = host.capture_quiescent_clean_key(tx, next_dormant_at.is_some());
            if now < armed_at
                || now + 1e-6 >= next_sleep_check_at
                || next_vm_timer_at.is_some_and(|t| now + 1e-6 >= t)
                || next_dormant_at.is_some_and(|t| now + 1e-6 >= t)
                || host.scalar(HostU64::Epoch) != cached_epoch
                || host.scalar(HostU64::StoreGen) != store_gen
                || !host.query(HostQuery::WatchedStampMatches(watched_stamp))
            {
                return false;
            }
            let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
            if host.scalar(HostU64::WakeSeq) != wake_seq
                || host.query(HostQuery::HostAskedUntracked)
                || !host.query(HostQuery::TitlebarFocusMatches(focused_pill))
            {
                return false;
            }
            let scan = host.scan_running_vms();
            if !scan.queues_clean || scan.fingerprint != vm_fingerprint {
                return false;
            }
            let cur_transcript = host.pair(PairQuery::TranscriptCellTv);
            if scan.any_watches_raw_transcript && cur_transcript != transcript_stamp {
                return false;
            }
            if scan.any_watches_session_transcript
                && host.pair(PairQuery::SessionSignalVersion(cur_transcript.0, cur_transcript.1))
                    != session_signal_seq
            {
                return false;
            }
            let (cur_anchor, anchor_synced) = host.render_anchor_state();
            if cur_anchor != active_render_anchor || !anchor_synced {
                return false;
            }
            let dormant_state = readiness(host, tx.input_waiting());
            if matches!(dormant_state, DormantReadiness::ReadyNow) {
                return false;
            }
            let dormant_live_due = match dormant_state {
                DormantReadiness::DueAfter(rem) => {
                    let due = now + rem.max(0.0);
                    if next_dormant_at.is_none_or(|c| due + 1e-2 < c) || now + 1e-6 >= due {
                        return false;
                    }
                    Some(due)
                }
                _ => None,
            };
            if !host.query(HostQuery::HostQueuesClean {
                entry_epoch: cached_epoch,
                entry_store_gen: store_gen,
                dormant_ready: false,
                timeline_anchor_synced: anchor_synced,
            }) {
                return false;
            }
            let app_now = host.clock_secs(HostClock::AppHalfNow(now));
            let (app_clean, app_next) = host.app_half_probe_idle(app_now, cached_epoch, store_gen);
            if !app_clean {
                return false;
            }
            let translated_app = app_next.map(|due| translate_app_deadline(slot, now, app_now, due));
            let live_next_timer_at = merge_deadline(scan.earliest_deadline, translated_app);
            let timer_armed_earlier = match (next_vm_timer_at, live_next_timer_at) {
                (None, Some(_)) => true,
                (Some(c), Some(l)) => l < c,
                _ => false,
            };
            let ok = !timer_armed_earlier && live_next_timer_at.is_none_or(|t| now + 1e-6 < t);
            if ok && !host.query(HostQuery::AppHalfHasRunning) {
                let mut next_due = next_sleep_check_at;
                for due in [next_vm_timer_at, next_dormant_at, live_next_timer_at, dormant_live_due]
                    .into_iter()
                    .flatten()
                {
                    next_due = next_due.min(due);
                }
                let has_dormant_due = next_dormant_at.is_some() || dormant_live_due.is_some();
                if has_dormant_due == next_dormant_at.is_some() {
                    let transcript = match (
                        scan.any_watches_raw_transcript,
                        scan.any_watches_session_transcript,
                    ) {
                        (false, false) => CertTranscriptScope::None,
                        (true, false) => CertTranscriptScope::Raw(transcript_stamp),
                        (false, true) => CertTranscriptScope::SessionSignal(session_signal_seq),
                        (true, true) => CertTranscriptScope::Both {
                            raw: transcript_stamp,
                            signal: session_signal_seq,
                        },
                    };
                    let scope = CertScope::RunningVm {
                        watched_stamp,
                        transcript,
                        cells: host.capture_running_vm_cells(),
                    };
                    publish_quiescent_clean(
                        host,
                        slot,
                        pre_key,
                        armed_at,
                        next_due,
                        cur_anchor,
                        has_dormant_due,
                        scope,
                    );
                }
            }
            ok
        }
    }
}

/// Maximum tolerated per-frame sample jitter (seconds) before re-anchoring a window's cached
/// `window_now - app_now` clock offset.
const APP_CLOCK_OFFSET_DRIFT_SECS: f64 = 0.01;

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

/// Checks whether `lifecycle::poll` can take the quiescent fast exit on this tick.
///
/// Handles both zero-VM windows (immediate skip only when neither window VMs nor app halves are
/// running) and awake-VM / awake-app-half windows governed by [`PluginPollState`].
pub(crate) fn check_quiescent(host: &dyn PluginDormancyHost, snap: PollSnap, tx: &mut Tx) -> bool {
    if !host.query(HostQuery::AllowQuiesce) {
        return false;
    }
    let has_app_half = host.query(HostQuery::AppHalfHasRunning);
    let scan = host.scan_running_vms();
    let dormant_state = readiness(host, tx.input_waiting());
    let dormant_ready = matches!(dormant_state, DormantReadiness::ReadyNow);
    let (active_render_anchor, timeline_anchor_synced) = host.render_anchor_state();
    let host_idle_clean = scan.queues_clean
        && host.query(HostQuery::HostQueuesClean {
            entry_epoch: snap.entry_epoch,
            entry_store_gen: snap.entry_store_gen,
            dormant_ready,
            timeline_anchor_synced,
        });
    let (app_half_clean, app_now, app_next_timer) = if host_idle_clean {
        let app_now = host.clock_secs(HostClock::AppHalfNow(snap.now));
        let (clean, next) = host.app_half_probe_idle(app_now, snap.entry_epoch, snap.entry_store_gen);
        (clean, app_now, next)
    } else {
        (false, snap.now, None)
    };

    // Truly zero VMs (neither window halves nor process-wide app halves): skip immediately and
    // arm O(1) zero-VM quiescence with the synced dormant wake deadline.
    // When any app half is running, keep the 1 s `PluginPollState` cadence for periodic sweeps.
    if !scan.has_running_vm && !has_app_half {
        if let Some(slot) = host.poll_slot_untracked() {
            sync_timer_wake(slot, snap.now, None, tx);
        }
        if host_idle_clean && app_half_clean {
            let next_dormant_at = sync_idle_wake(host, dormant_state, tx);
            arm_zero_vm_quiescent(host, snap.now, tx, next_dormant_at);
            return true;
        }
        return false;
    }

    let Some(slot) = host.poll_slot_untracked() else { return false };
    let live_dormant_at =
        if host_idle_clean { sync_idle_wake(host, dormant_state, tx) } else { None };
    let translated_app_timer =
        app_next_timer.map(|due| translate_app_deadline(slot, snap.now, app_now, due));
    let live_next_timer_at = merge_deadline(scan.earliest_deadline, translated_app_timer);
    let session_signal_seq = host.pair(PairQuery::SessionSignalVersion(
        snap.transcript_stamp.0,
        snap.transcript_stamp.1,
    ));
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
    slot.clean_cert.set(None);
    if effect == PollEffect::SkipQuiescent {
        sync_timer_wake(slot, snap.now, live_next_timer_at, tx);
        true
    } else {
        false
    }
}

/// Records the post-poll state into `PLUGIN_POLL_STATE`, transitioning to
/// [`PluginPollState::Quiescent`] only when the full poll settled cleanly with zero concurrent
/// waker, epoch, or store races, and syncs the keyed timer wake to the earliest deadline.
pub(crate) fn settle(
    host: &dyn PluginDormancyHost,
    snap: PollSnap,
    changed: bool,
    asked: bool,
    dormant_serviced: bool,
    tx: &mut Tx,
) {
    let Some(slot) = host.poll_slot_untracked() else { return };
    let dormant_state = readiness(host, tx.input_waiting());
    // If `dormant::poll` was skipped this turn and work became ready mid-poll, arm an immediate
    // next-frame wake instead of cancelling the key so the ready dormant plugin wakes next tick.
    let wake_readiness = match dormant_state {
        DormantReadiness::ReadyNow if !dormant_serviced => DormantReadiness::DueAfter(0.0),
        other => other,
    };
    let next_dormant_at = sync_idle_wake(host, wake_readiness, tx);
    if !host.query(HostQuery::AllowQuiesce) || changed || asked {
        let window_timer = host.timer_deadline(TimerQuery::EarliestWindow);
        let app_timer = host.timer_deadline(TimerQuery::AppHalfNext).map(|due| {
            translate_app_deadline(
                slot,
                snap.now,
                host.clock_secs(HostClock::AppHalfNow(snap.now)),
                due,
            )
        });
        sync_timer_wake(slot, snap.now, merge_deadline(window_timer, app_timer), tx);
        let mut st = slot.state.get();
        let _ = step(&mut st, PollEvent::MarkDirty);
        slot.state.set(st);
        slot.clean_cert.set(None);
        return;
    }
    let exit_epoch = host.scalar(HostU64::Epoch);
    let exit_store_gen = host.scalar(HostU64::StoreGen);
    let exit_wake_seq = host.scalar(HostU64::WakeSeq);
    let exit_transcript = host.pair(PairQuery::TranscriptCellTv);
    let session_signal_seq =
        host.pair(PairQuery::SessionSignalVersion(exit_transcript.0, exit_transcript.1));
    let no_concurrent_wake = exit_epoch == snap.entry_epoch
        && exit_store_gen == snap.entry_store_gen
        && exit_wake_seq == snap.entry_wake_seq
        && exit_transcript == snap.transcript_stamp;
    let has_app_half = host.query(HostQuery::AppHalfHasRunning);
    let scan = host.scan_running_vms();
    let any_live_vm = scan.has_running_vm || has_app_half;
    let dormant_ready = matches!(dormant_state, DormantReadiness::ReadyNow);
    let (active_render_anchor, timeline_anchor_synced) = host.render_anchor_state();
    let queues_ok = no_concurrent_wake
        && scan.queues_clean
        && host.query(HostQuery::HostQueuesClean {
            entry_epoch: exit_epoch,
            entry_store_gen: exit_store_gen,
            dormant_ready,
            timeline_anchor_synced,
        });
    let host_idle_clean = queues_ok && any_live_vm;
    let app_now = host.clock_secs(HostClock::AppHalfNow(snap.now));
    let (app_half_clean, app_next_timer) = if queues_ok {
        host.app_half_probe_idle(app_now, exit_epoch, exit_store_gen)
    } else {
        (false, host.timer_deadline(TimerQuery::AppHalfNext))
    };
    if !any_live_vm {
        sync_timer_wake(slot, snap.now, None, tx);
        if queues_ok && app_half_clean {
            arm_zero_vm_quiescent(host, snap.now, tx, next_dormant_at);
        } else {
            let mut st = slot.state.get();
            let _ = step(&mut st, PollEvent::MarkDirty);
            slot.state.set(st);
            slot.clean_cert.set(None);
        }
        return;
    }
    let translated_app_timer =
        app_next_timer.map(|due| translate_app_deadline(slot, snap.now, app_now, due));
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
    slot.clean_cert.set(None);
}
