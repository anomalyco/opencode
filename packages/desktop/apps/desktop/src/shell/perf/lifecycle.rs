//! Per-window lifecycle hooks for the native performance monitor: the `perf.toggle` command,
//! window visibility, teardown, lifecycle rest, `Diagnostics.PerfControl`, and the per-tick poll.

use rune::Tx;
use rune_perf_monitor::Control;
use rune_perf_monitor::ui::PanelPollOutcome;

use super::{
    CacheBaseline, PERF, PanelMode, SelfDrawFilter, export, hide_panel, panel, pending_frozen_residency, perf_slot,
    process, residency, sample_app_caches,
};
use crate::App;

/// Built-in `perf.toggle` (`Ctrl/Cmd+Shift+F3`) command handler. Isolated to `app`'s window.
pub fn toggle(app: &mut App, tx: &mut Tx) {
    match perf_slot(app).map_or(PanelMode::Closed, |s| s.mode) {
        PanelMode::Seeded => return,
        PanelMode::Open => { hide_panel(app, tx); return; }
        PanelMode::Closed => {}
    }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let on_fixture = app.fixture_run.stage.is_some();
    let caches = sample_app_caches(app);
    let layout = panel::load_saved_layout();
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.mode = PanelMode::Open;
    slot.state.set_layout(layout);
    if !on_fixture {
        let _ = slot.open_capture(waker, now, clock, caches, tx);
    } else {
        slot.cache_baseline = CacheBaseline::Synced(caches);
    }
    residency::sync_detail(app);
    tx.instant();
}

/// Pauses sampling immediately on minimize/hide without clearing `PanelMode::Open`, and resumes
/// automatically when the window becomes visible again. Zero `Tracked` touches while closed.
pub fn on_visibility(app: &mut App, shown: bool, tx: &mut Tx) {
    let on_fixture = app.fixture_run.stage.is_some();
    let action_needed = perf_slot(app).is_some_and(|slot| {
        slot.mode != PanelMode::Seeded
            && if !shown { slot.state.is_visible() } else { slot.mode == PanelMode::Open && !on_fixture && !slot.state.is_visible() }
    });
    if !action_needed { return; }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let caches = sample_app_caches(app);
    let res_snap = (!shown).then(|| pending_frozen_residency(app)).flatten();
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else { return };
    if !shown {
        slot.pause_capture(now, clock, res_snap, tx);
    } else {
        let _ = slot.open_capture(waker, now, clock, caches, tx);
        tx.instant();
    }
    residency::sync_detail(app);
}

/// Immediately closes the monitor, releases any `SamplingLease`, drops the export frame ring and
/// idle span scratch, and disables `FrameGate` on window teardown. Zero `Tracked` touches if idle.
pub fn on_close(app: &mut App) {
    if perf_slot(app).is_none_or(|s| s.mode == PanelMode::Seeded || s.is_idle_closed()) { return; }
    if let Some(slot) = app.kernel.slots.try_get_mut(&PERF) { slot.close_capture(None); }
    residency::sync_detail(app);
}

/// Forwards real lifecycle rest (`App::on_rest`) and brackets an asynchronous post-rest OS memory
/// read strictly when this window owns an active lease. Never requests a frame or touches `Tracked`
/// while closed.
pub fn on_rest(app: &mut App, tx: &mut Tx) {
    if perf_slot(app).is_none_or(|s| s.mode == PanelMode::Seeded || !s.state.is_visible()) {
        if let Some(slot) = perf_slot(app) {
            slot.reset_poll_clock(Some(tx));
            slot.flush_pending_cancel(tx);
        }
        return;
    }
    let now = rune::time::now();
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else { return };
    let has_lease = slot.state.has_active_lease();
    slot.state.on_rest(now, Some(tx));
    slot.self_draw_filter.set(SelfDrawFilter::Normal);
    slot.reset_poll_clock(Some(tx));
    slot.cancel_wake_now(Some(tx));
    process::note_rest(has_lease, now);
}

/// Applies a validated `Diagnostics.PerfControl` command (or native panel control action) to
/// `app`'s window monitor only, forwarding any `wake_at` / `cancel_wake` onto `tx`.
pub fn apply_control(app: &mut App, control: Control, tx: &mut Tx) {
    if perf_slot(app).is_some_and(|s| s.mode == PanelMode::Seeded) { return; }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let caches = sample_app_caches(app);
    let res_snap = matches!(control, Control::Freeze).then(|| residency::window_snapshot(app)).flatten();
    let slot = app.kernel.slots.get_or_default(&PERF);
    let visible = slot.state.is_visible();
    if visible && matches!(control, Control::Arm) { slot.state.observer().set_waker(waker); }
    let was_frozen = slot.state.is_frozen();
    slot.self_draw_filter.set(SelfDrawFilter::Normal);
    slot.reset_poll_clock(Some(tx));
    if visible && !was_frozen && matches!(control, Control::Freeze) { slot.flush_cache_delta(caches); }
    if visible { process::ingest_outside_lock(); }
    let unfreeze = matches!(control, Control::Clear | Control::Resume | Control::Arm);
    let outcome = process::with_feed(|shared| {
        if visible && !was_frozen && matches!(control, Control::Freeze) {
            slot.frozen_at.set(Some(now));
            slot.frozen_allocator = shared.latest_allocator_for_history();
            slot.freeze_maintenance_if_live(shared);
            slot.frozen_residency = res_snap.map(Box::new);
            slot.pose_telemetry.freeze_if_unset();
            slot.timeline_veto.freeze_if_unset();
        } else if unfreeze {
            slot.clear_frozen();
        }
        slot.state.control(control, now, &shared.feed);
        if matches!(control, Control::Clear) && slot.state.is_frozen() {
            slot.frozen_at.set(Some(now));
            slot.captured_maintenance = super::CapturedMaintenance::Frozen {
                reclaim: None,
                origin: None,
            };
            slot.pose_telemetry.freeze_empty();
        }
        let out = if visible {
            slot.state.poll_with_clock(&mut shared.feed, now, clock, true)
        } else {
            // Release a previously preserved frozen export ring when unfrozen while hidden.
            slot.state.set_export_recording(false);
            PanelPollOutcome::default()
        };
        shared.sync_lease_state();
        out
    });
    if unfreeze {
        slot.cache_baseline = CacheBaseline::Synced(caches);
        slot.cached_residency.borrow_mut().clear();
        slot.cached_allocator.set(None);
    }
    if matches!(control, Control::Clear) {
        slot.monitor_epoch.set(None);
        slot.timeline_veto.reset_live();
        crate::plugin_host::ui::dep_stamps::reset();
    }
    let changed = slot.apply_outcome(outcome, tx);
    slot.sync_plugin_live(matches!(control, Control::Clear));
    residency::sync_detail(app);
    if changed { tx.instant(); }
}

/// Read-only O(1) check that [`poll`] is a no-op with no wake mutation at `clock`.
#[inline]
pub(crate) fn can_fast_exit(app: &App, clock: f64) -> bool {
    let Some(slot) = perf_slot(app) else { return true };
    if slot.native_export.has_result() {
        return false;
    }
    let state_visible = slot.state.is_visible();
    if slot.mode == PanelMode::Closed && !state_visible {
        return slot.wake_slot.get() == super::WakeSlot::Synced;
    }
    if slot.mode == PanelMode::Seeded {
        return true;
    }
    let displayed = slot.mode == PanelMode::Open
        && app.fixture_run.stage.is_none()
        && crate::plugin_host::services::app_meta::window_visible(app);
    if !displayed && !state_visible {
        return slot.wake_slot.get() == super::WakeSlot::Synced;
    }
    displayed && state_visible && panel::can_fast_exit(slot, clock)
}

/// Per-window poll called from `tick::poll`.
///
/// Closed fast path: zero `SamplingLease`s, zero timers, zero wakes, zero mutex locks, zero clock
/// reads, zero allocations, and zero `Tracked` mutations.
pub fn poll(app: &mut App, app_changed: bool, tx: &mut Tx) -> bool {
    let (mode, state_visible, export_ready) = {
        let Some(slot) = perf_slot(app) else { return false };
        let export_ready = slot.native_export.has_result();
        if slot.mode == PanelMode::Closed && !slot.state.is_visible() && !export_ready {
            slot.flush_pending_cancel(tx);
            return false;
        }
        (slot.mode, slot.state.is_visible(), export_ready)
    };

    let mut toast_changed = false;
    if export_ready && let Some(res) = perf_slot(app).and_then(|s| s.native_export.take()) {
        export::show_export_toast(app, res);
        if let Some(slot) = perf_slot(app) { slot.needs_root_rebuild.set(true); }
        toast_changed = true;
    }
    if mode == PanelMode::Seeded { return toast_changed; }

    let displayed = mode == PanelMode::Open
        && app.fixture_run.stage.is_none()
        && crate::plugin_host::services::app_meta::window_visible(app);
    if !displayed && !state_visible {
        if let Some(slot) = perf_slot(app) { slot.flush_pending_cancel(tx); }
        return toast_changed;
    }

    let clock = *app.clock;
    if displayed && state_visible {
        let deferred = perf_slot(app).and_then(|slot| {
            panel::try_defer_live_poll(slot, clock, app_changed, tx).then(|| {
                if slot.state.is_frozen()
                    || (!app_changed && matches!(slot.cache_baseline, CacheBaseline::Synced(_)))
                {
                    return None;
                }
                let caches = sample_app_caches(app);
                (slot.cache_baseline != CacheBaseline::Synced(caches)).then_some(caches)
            })
        });
        if let Some(dirty_caches) = deferred {
            if let Some(caches) = dirty_caches
                && let Some(slot) = app.kernel.slots.try_get_mut_untracked(&PERF)
            {
                slot.flush_cache_delta(caches);
            }
            return toast_changed;
        }
    }
    let now = rune::time::now();
    let waker = (displayed && !state_visible).then(|| (*app.waker).clone()).flatten();
    // Skip TLS lookup + handle clone + mutex on live poll ticks; sample only if already frozen.
    let res_snap = pending_frozen_residency(app);
    if !displayed {
        let slot = app.kernel.slots.get_or_default(&PERF);
        slot.pause_capture(now, clock, res_snap, tx);
        residency::sync_detail(app);
        return true;
    }
    let caches = sample_app_caches(app);
    if !state_visible {
        let slot = app.kernel.slots.get_or_default(&PERF);
        let opened = slot.open_capture(waker, now, clock, caches, tx);
        residency::sync_detail(app);
        return opened || toast_changed;
    }
    // Steady-state live poll: mutate without bumping `PERF`'s Tracked cell so isolated
    // `CommitKind::Retained` splices never dirty reactive epochs or trigger root `view::app()`.
    let slot = app.kernel.slots.get_or_default_mut_untracked(&PERF);
    process::ingest_outside_lock();
    slot.flush_cache_delta(caches);
    let outcome = process::with_feed(|shared| {
        if slot.state.is_frozen() {
            slot.fill_frozen(shared, res_snap);
        }
        let out = slot.state.poll_with_clock(&mut shared.feed, now, clock, app_changed);
        if slot.state.is_frozen() {
            if slot.frozen_allocator.is_none() { slot.frozen_allocator = shared.latest_allocator_for_history(); }
            slot.freeze_maintenance_if_live(shared);
            slot.pose_telemetry.freeze_if_unset();
            slot.timeline_veto.freeze_if_unset();
        }
        shared.sync_lease_state();
        out
    });
    let need_res_after = slot.state.is_frozen() && slot.frozen_residency.is_none();
    panel::record_live_poll_clock(slot, clock, outcome.wake_at, tx);
    let changed = slot.apply_outcome(outcome, tx);
    slot.self_draw_filter.set(if !app_changed && changed && !slot.state.is_frozen() {
        SelfDrawFilter::IgnoreNextUnprompted
    } else {
        SelfDrawFilter::Normal
    });
    slot.sync_plugin_live(changed);
    // Late-freeze fill: take the whole pair before `sync_detail` drops the window's pool detail.
    if need_res_after && let Some(snap) = residency::window_snapshot(app) {
        app.kernel.slots.get_or_default_mut_untracked(&PERF).frozen_residency = Some(Box::new(snap));
    }
    residency::sync_detail(app);
    changed || toast_changed
}
