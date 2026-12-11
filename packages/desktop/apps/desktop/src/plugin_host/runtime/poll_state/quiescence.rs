//! Check VM and host work before skipping a poll or settling back to sleep.

use std::sync::atomic::Ordering;

use rune::Tx;

use super::{
    DormantReadiness, PLUGIN_POLL_STATE, PluginPollSlot, PollEffect, PollEvent, PollSnap,
    QuiescentProbe, step, sync_timer_wake,
};
use crate::App;
use crate::plugin_host::runtime::{app_half, dormant, hot};
use crate::plugin_host::{Overlay, PluginHost, epoch, project_request, services};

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
            #[cfg(not(target_arch = "wasm32"))]
            let procs_clean = !half.procs.has_pending();
            #[cfg(target_arch = "wasm32")]
            let procs_clean = true;
            queues_clean &= procs_clean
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
    #[cfg(not(target_arch = "wasm32"))]
    let embeds_clean = slots
        .try_untracked(&crate::plugin_host::native::embeds::machine::EMBEDS)
        .is_none_or(|e| e.entries.is_empty() && e.pending_cdp.is_empty() && e.inbound_messages.is_empty());
    #[cfg(target_arch = "wasm32")]
    let embeds_clean = true;
    embeds_clean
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

/// Checks whether `lifecycle::poll` can take the quiescent fast exit on this tick.
///
/// Handles both zero-VM windows (immediate skip only when neither window VMs nor app halves are
/// running) and awake-VM / awake-app-half windows governed by [`PluginPollState`](super::PluginPollState).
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
/// [`PluginPollState::Quiescent`](super::PluginPollState::Quiescent) only when the full poll settled cleanly with zero concurrent
/// waker, epoch, or store races, and syncs [`PLUGIN_TIMER_WAKE_KEY`](super::PLUGIN_TIMER_WAKE_KEY) to the exact earliest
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
