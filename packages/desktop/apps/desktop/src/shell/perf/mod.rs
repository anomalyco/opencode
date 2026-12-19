//! Per-window native performance monitor adapter over [`rune_perf_monitor::ui::PerfPanel`].
//!
//! Replaces the retired bundled JS plugin (`plugins/perf/`) and duplicated chart/ring/state code
//! with upstream `rune-perf-monitor`'s native GPU vector panel across all four docked layouts
//! (`BottomTape`, `BottomFull`, `RightTape`, `RightFull`).
//!
//! - Stored per-window in [`PERF`] (`opencode_kernel::StateSlots`), adding zero fields to `App`.
//! - Zero idle overhead invariant: every window starts closed with zero `SamplingLease`s, a
//!   disabled `FrameGate`, zero timers, zero wakes, zero mutex locks, and zero allocations.
//! - Retains app-specific [`spans`] (16 `HOST_SPAN_NAMES`), export-only `breakdown` (`app.*`
//!   keys), conditional Linux `mimalloc` arena gauges via `PerfAttribution`, `rune.perf.v1` JSON
//!   trace export, and `ui.perfChart` / `Diagnostics.Perf*` compatibility for third-party plugins.

// Keep unsafe denied across `shell::perf`; only `process::mimalloc_stats::sample` opts in on
// Linux builds with `#[allow(unsafe_code)]` for version- and size-checked `mi_stats_get`.
#![deny(unsafe_code)]

#[cfg(feature = "perf-monitor")]
mod breakdown;
#[cfg(not(feature = "perf-monitor"))]
mod disabled;
#[cfg(feature = "perf-monitor")]
pub mod export;
#[cfg(feature = "perf-monitor")]
mod fast_paths;
#[cfg(feature = "perf-monitor")]
mod lifecycle;
#[cfg(feature = "perf-monitor")]
mod panel;
#[cfg(feature = "perf-monitor")]
mod pose;
#[cfg(feature = "perf-monitor")]
pub mod process;
#[cfg(feature = "perf-monitor")]
mod residency;
#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
pub mod scenes;
#[cfg(feature = "perf-monitor")]
pub mod snapshot;
#[cfg(feature = "perf-monitor")]
pub mod spans;
#[cfg(feature = "perf-monitor")]
mod timeline_veto;

#[cfg(feature = "perf-monitor")]
use std::cell::{Cell, RefCell};
#[cfg(feature = "perf-monitor")]
use std::rc::Rc;

#[cfg(feature = "perf-monitor")]
use opencode_kernel::Slot;
#[cfg(feature = "perf-monitor")]
use rune::render::residency::ResidencySample;
#[cfg(feature = "perf-monitor")]
use rune::time::Instant;
#[cfg(feature = "perf-monitor")]
use rune::{FrameGate, FrameObservation, FrameOutcome, RetainedRegion, Tx, Waker};
#[cfg(feature = "perf-monitor")]
use rune_perf_monitor::ui::{
    PERF_WAKE_KEY, PanelPollOutcome, PerfObserverHandle, PerfPanelState, launch_origin,
};
#[cfg(feature = "perf-monitor")]
use rune_perf_monitor::{CacheCounts, HostSpanHandle, MonitorConfig};

#[cfg(not(feature = "perf-monitor"))]
pub(crate) use self::disabled::{
    PERF, active_edge, active_span_handle, can_fast_exit, dep_version, on_close, on_rest,
    on_visibility,
    outer_extent, poll, process, pub_version, render_edge, seed_view_data, snapshot,
    snapshot_for_window, spans, start_export,
};
#[cfg(all(not(feature = "perf-monitor"), not(target_arch = "wasm32")))]
pub(crate) use self::disabled::{WindowHandle, install};
#[cfg(all(not(feature = "perf-monitor"), not(target_arch = "wasm32")))]
pub(crate) use self::disabled::on_frame_drawn;
#[cfg(not(feature = "perf-monitor"))]
pub(crate) use self::disabled::{
    record_timeline_cache, take_needs_root_rebuild, try_mounted_region,
};
#[cfg(feature = "perf-monitor")]
pub use self::export::start_export;
#[cfg(feature = "perf-monitor")]
pub(crate) use self::lifecycle::can_fast_exit;
#[cfg(feature = "perf-monitor")]
pub use self::lifecycle::{apply_control, on_close, on_rest, on_visibility, poll, toggle};
#[cfg(feature = "perf-monitor")]
pub(crate) use self::panel::{PluginLiveChart, live_chart_source};
#[cfg(feature = "perf-monitor")]
pub use self::panel::{dep_version, outer_extent, perf_theme, pub_version, render_edge, snapshot_for_export, snapshot_for_window};
#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
pub(crate) use self::pose::on_frame_drawn;
#[cfg(feature = "perf-monitor")]
use self::process::AllocatorStats;
#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
pub(crate) use self::scenes::seed_view_data;
#[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
pub(crate) fn seed_view_data(_app: &App) -> crate::plugin_host::services::Data {
    crate::plugin_host::services::Data::Nil
}
#[cfg(feature = "perf-monitor")]
pub use rune_perf_monitor::Control;
#[cfg(feature = "perf-monitor")]
use crate::App;
#[cfg(feature = "perf-monitor")]
use crate::shell::tick_cadence::{
    PERF_POLL_WAKE_KEY, PerfPollClock, PerfPollEffect, PerfPollEvent, WakeEffect, apply_wake,
    step_perf_poll_clock,
};

/// Which global window edge hosts the native [`rune_perf_monitor::ui::PerfPanel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlotEdge { Bottom, Right }

/// Explicit per-window user display mode (isolated per window; never persisted as open).
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PanelMode {
    /// Closed by user or at launch: zero leases, disabled gate, zero wakes.
    #[default]
    Closed,
    /// Toggled open by the user; survives OS window minimize/hide while capture stays paused.
    Open,
    /// Deterministic headless `--snap` fixture scene (`scenes.rs`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Seeded,
}

/// Point-in-time cumulative counters for timeline TLS caches (slot 0) and plugin surfaces (slot 1).
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AppCacheSample {
    timeline_hits: u64,
    timeline_misses: u64,
    plugin_hits: u64,
    plugin_misses: u64,
}

/// Explicit baseline tracker feeding timeline TLS and plugin surface hit/miss deltas into app cache slots.
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CacheBaseline {
    #[default]
    Unset,
    Synced(AppCacheSample),
}

/// Deferred `tx.cancel_wake(PERF_WAKE_KEY)` for lifecycle hooks without `&mut Tx`.
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WakeSlot { #[default] Synced, CancelPending }

/// Explicit filter preventing a panel-only redraw (`!app_changed && perf_changed`) from
/// self-arming `PERF_POLL_WAKE_KEY` on the following idle tick.
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SelfDrawFilter { #[default] Normal, IgnoreNextUnprompted }

/// Explicit per-window capture state for `lastMaintenanceReclaim`: `Frozen` latches both `None`
/// (when frozen before any maintenance pass) and `Some(r)` alongside the freeze-time `origin` so
/// later live sampling on other windows never overwrites a frozen capture.
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CapturedMaintenance {
    #[default]
    Live,
    Frozen {
        reclaim: Option<process::MaintenanceReclaim>,
        origin: Option<Instant>,
    },
}

/// Per-window slot holding this window's isolated native performance monitor state.
/// Uses a split tracked cell so steady-state live polls mutate without bumping reactive epochs.
#[cfg(feature = "perf-monitor")]
pub static PERF: Slot<WindowPerf> = Slot::new_untracked_mut();

#[cfg(feature = "perf-monitor")]
fn new_panel_state() -> PerfPanelState {
    let config = MonitorConfig::default();
    let origin = launch_origin();
    match PerfPanelState::new(config) {
        Ok(state) => state.with_host_span_table(spans::table()).with_origin(origin),
        Err(err) => {
            #[allow(clippy::unreachable)]
            {
                unreachable!("MonitorConfig::default() must always be valid: {err:?}");
            }
        }
    }
}

/// Shared UI-thread handle connecting a window's `.on_frame_observation_when` callback directly
/// to that window's [`WindowPerf`] slot.
#[cfg(feature = "perf-monitor")]
#[derive(Clone)]
pub struct WindowHandle {
    observer: PerfObserverHandle,
    pending_state: Rc<RefCell<Option<PerfPanelState>>>,
    drawn_seq: Rc<Cell<u64>>,
    activity_seq: Rc<Cell<u64>>,
    self_draw_filter: Rc<Cell<SelfDrawFilter>>,
    monitor_epoch: Rc<Cell<Option<Instant>>>,
    frozen_at: Rc<Cell<Option<Instant>>>,
}

#[cfg(feature = "perf-monitor")]
impl WindowHandle {
    pub fn new() -> Self {
        let state = new_panel_state();
        let observer = state.observer();
        Self {
            observer,
            pending_state: Rc::new(RefCell::new(Some(state))),
            drawn_seq: Rc::new(Cell::new(0)),
            activity_seq: Rc::new(Cell::new(0)),
            self_draw_filter: Rc::new(Cell::new(SelfDrawFilter::Normal)),
            monitor_epoch: Rc::new(Cell::new(None)),
            frozen_at: Rc::new(Cell::new(None)),
        }
    }

    pub fn gate(&self) -> FrameGate {
        self.observer.gate()
    }

    /// Invoked from Rune's `.on_frame_observation_when` callback on the UI thread.
    /// Zero allocations and skipped completely while hidden (`FrameGate` disabled).
    pub fn observe(&self, event: FrameObservation<'_>) {
        if let FrameObservation::Encoded(enc) = &event {
            let at = enc.at();
            let was_frozen = self
                .observer
                .window_snapshot(at)
                .is_none_or(|s| s.snapshot().capture() == rune_perf_monitor::Capture::Frozen);
            if !was_frozen && self.monitor_epoch.get().is_none() {
                self.monitor_epoch.set(Some(at));
            }
            if enc.outcome() == FrameOutcome::Drawn {
                self.drawn_seq.set(self.drawn_seq.get().wrapping_add(1));
                let suppressed = self.self_draw_filter.replace(SelfDrawFilter::Normal)
                    == SelfDrawFilter::IgnoreNextUnprompted
                    && enc.input_to_frame().is_none();
                if !suppressed {
                    self.activity_seq.set(self.activity_seq.get().wrapping_add(1));
                }
            }
            self.observer.observe(event);
            if !was_frozen
                && self.frozen_at.get().is_none()
                && self
                    .observer
                    .window_snapshot(at)
                    .is_some_and(|s| s.snapshot().capture() == rune_perf_monitor::Capture::Frozen)
            {
                self.frozen_at.set(Some(at));
            }
            return;
        }
        self.observer.observe(event);
    }
}

#[cfg(feature = "perf-monitor")]
impl Default for WindowHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-window performance monitor state kept inside [`PERF`] (`opencode_kernel::StateSlots`).
#[cfg(feature = "perf-monitor")]
pub struct WindowPerf {
    state: PerfPanelState,
    spans: HostSpanHandle,
    drawn_seq: Rc<Cell<u64>>,
    activity_seq: Rc<Cell<u64>>,
    self_draw_filter: Rc<Cell<SelfDrawFilter>>,
    monitor_epoch: Rc<Cell<Option<Instant>>>,
    frozen_at: Rc<Cell<Option<Instant>>>,
    mode: PanelMode,
    cache_baseline: CacheBaseline,
    /// Retained allocator reading captured at freeze time so frozen panels stay accurate after
    /// the last live lease drops and clears shared history.
    frozen_allocator: Option<AllocatorStats>,
    /// Explicit live vs frozen state for `lastMaintenanceReclaim` + monitor/sample export epoch.
    captured_maintenance: CapturedMaintenance,
    /// Freeze-time residency pair (owner totals + optional `LayerSurfaces` breakdown from one
    /// walk), kept as one unit and boxed because it is cold.
    frozen_residency: Option<Box<ResidencySample>>,
    /// Upstream `ResidencyDetail::LayerPools` opt-in, held only while this panel has a lease.
    detail: residency::DetailLease,
    pose_telemetry: pose::WindowPoseTelemetry,
    /// Opt-in timeline fast-scroll veto-blocker counters (`diagnostics.timelineVeto`).
    timeline_veto: timeline_veto::WindowTimelineVeto,
    /// Deferred `tx.cancel_wake(PERF_WAKE_KEY)` for hooks executed without `&mut Tx`.
    wake_slot: Cell<WakeSlot>,
    /// Last measured logical window viewport in points (used strictly for `ExportMeta`).
    viewport: Cell<[u32; 2]>,
    /// Explicit per-window in-flight export job gate (`Idle | Saving`).
    export_gate: export::ExportGate,
    /// Async completion slot for native `PerfAction::ExportTrace` writes.
    native_export: export::NativeExportSlot,
    /// Lazy mirror for third-party `ui.perfChart` callers (`None` when unused).
    plugin_live: RefCell<Option<Rc<PluginLiveChart>>>,
    /// Dedicated per-edge retained region handles preserving `CommitKind::Retained` root skips.
    bottom_region: RetainedRegion,
    right_region: RetainedRegion,
    /// Forces one full root rebuild on the next tick when a root-overlay toast was pushed.
    needs_root_rebuild: Cell<bool>,
    /// Per-window accessibility state latched in root `view::app()` for multi-window retained
    /// palette sync without calling `cx.a11y_active()` inside `RetainedRegion` builders.
    pub(crate) a11y_active: Cell<bool>,
    /// Live per-window residency snapshot cached per `proc_rev` (`1 Hz`, or `pub_rev` during warmup/freeze).
    cached_residency: RefCell<residency::ResidencyCache>,
    /// Live per-window allocator stats cached per shared process-feed revision `(feed_rev, stats)`.
    cached_allocator: Cell<Option<(u64, Option<AllocatorStats>)>>,
    timeline_hits: Cell<u64>,
    timeline_misses: Cell<u64>,
    poll_clock: Cell<PerfPollClock>,
    budget_ms: f32,
}

#[cfg(feature = "perf-monitor")]
impl Drop for WindowPerf {
    fn drop(&mut self) {
        if let Some(effect) = residency::step_detail(&mut self.detail, residency::DetailEvent::Released) {
            effect.run();
        }
        if self.state.has_active_lease() {
            process::with_feed(|shared| {
                self.state.close();
                shared.sync_lease_state();
            });
        }
    }
}

#[cfg(feature = "perf-monitor")]
impl Default for WindowPerf {
    fn default() -> Self {
        let state = new_panel_state();
        let spans = state.host_spans();
        let budget_ms = (MonitorConfig::default().work_budget.as_secs_f64() * 1_000.0) as f32;
        Self {
            state,
            spans,
            drawn_seq: Rc::new(Cell::new(0)),
            activity_seq: Rc::new(Cell::new(0)),
            self_draw_filter: Rc::new(Cell::new(SelfDrawFilter::Normal)),
            monitor_epoch: Rc::new(Cell::new(None)),
            frozen_at: Rc::new(Cell::new(None)),
            mode: PanelMode::Closed,
            cache_baseline: CacheBaseline::Unset,
            frozen_allocator: None,
            captured_maintenance: CapturedMaintenance::Live,
            frozen_residency: None,
            detail: residency::DetailLease::Owners,
            pose_telemetry: pose::WindowPoseTelemetry::default(),
            timeline_veto: timeline_veto::WindowTimelineVeto::default(),
            wake_slot: Cell::new(WakeSlot::Synced),
            viewport: Cell::new([0, 0]),
            export_gate: export::ExportGate::default(),
            native_export: export::NativeExportSlot::default(),
            plugin_live: RefCell::new(None),
            bottom_region: RetainedRegion::default(),
            right_region: RetainedRegion::default(),
            needs_root_rebuild: Cell::new(false),
            a11y_active: Cell::new(false),
            cached_residency: RefCell::new(residency::ResidencyCache::default()),
            cached_allocator: Cell::new(None),
            timeline_hits: Cell::new(0),
            timeline_misses: Cell::new(0),
            poll_clock: Cell::new(PerfPollClock::Unpolled),
            budget_ms,
        }
    }
}

#[cfg(feature = "perf-monitor")]
impl WindowPerf {
    fn apply_outcome(&self, outcome: PanelPollOutcome, tx: &mut Tx) -> bool {
        if self.wake_slot.replace(WakeSlot::Synced) == WakeSlot::CancelPending {
            tx.cancel_wake(PERF_POLL_WAKE_KEY);
            if outcome.wake_at.is_none() && !outcome.cancel_wake {
                tx.cancel_wake(PERF_WAKE_KEY);
            }
        }
        outcome.apply_tx(tx)
    }

    fn reset_poll_clock(&self, tx: Option<&mut Tx>) {
        let mut clock = self.poll_clock.get();
        let effect = step_perf_poll_clock(&mut clock, PerfPollEvent::Reset);
        self.poll_clock.set(clock);
        if let PerfPollEffect::Done(wake) = effect {
            match tx {
                Some(tx) => apply_wake(tx, PERF_POLL_WAKE_KEY, wake),
                None if matches!(wake, WakeEffect::Cancel) => {
                    self.wake_slot.set(WakeSlot::CancelPending);
                }
                None => {}
            }
        }
    }

    fn flush_cache_delta(&mut self, cur: AppCacheSample) {
        if self.state.is_frozen() {
            return;
        }
        match self.cache_baseline {
            CacheBaseline::Unset => self.cache_baseline = CacheBaseline::Synced(cur),
            CacheBaseline::Synced(prev) => {
                let (th, tm) = (
                    cur.timeline_hits.saturating_sub(prev.timeline_hits),
                    cur.timeline_misses.saturating_sub(prev.timeline_misses),
                );
                let (ph, pm) = (
                    cur.plugin_hits.saturating_sub(prev.plugin_hits),
                    cur.plugin_misses.saturating_sub(prev.plugin_misses),
                );
                self.cache_baseline = CacheBaseline::Synced(cur);
                if th > 0 || tm > 0 {
                    self.state.record_cache(0, CacheCounts::new(th, tm));
                }
                if ph > 0 || pm > 0 {
                    self.state.record_cache(1, CacheCounts::new(ph, pm));
                }
            }
        }
    }

    fn cancel_wake_now(&self, tx: Option<&mut Tx>) {
        match tx {
            Some(tx) => {
                self.wake_slot.set(WakeSlot::Synced);
                tx.cancel_wake(PERF_WAKE_KEY);
                tx.cancel_wake(PERF_POLL_WAKE_KEY);
            }
            None => self.wake_slot.set(WakeSlot::CancelPending),
        }
    }

    fn flush_pending_cancel(&self, tx: &mut Tx) {
        if self.wake_slot.replace(WakeSlot::Synced) == WakeSlot::CancelPending {
            tx.cancel_wake(PERF_WAKE_KEY);
            tx.cancel_wake(PERF_POLL_WAKE_KEY);
        }
    }

    fn clear_frozen(&mut self) {
        self.frozen_at.set(None);
        self.frozen_allocator = None;
        self.captured_maintenance = CapturedMaintenance::Live;
        self.frozen_residency = None;
        if self.state.is_visible() {
            self.pose_telemetry.reset_live();
        } else {
            self.pose_telemetry.stop_capture();
        }
        self.timeline_veto.clear_frozen();
    }

    fn freeze_maintenance_if_live(&mut self, shared: &process::SharedFeed) {
        if matches!(self.captured_maintenance, CapturedMaintenance::Live) {
            let limit = self.frozen_at.get();
            let origin = self.monitor_epoch.get().or_else(|| {
                shared
                    .feed
                    .history()
                    .export_samples()
                    .find(|s| limit.is_none_or(|at| s.at <= at))
                    .map(|s| s.at)
            });
            let reclaim = shared
                .latest_maintenance_reclaim()
                .filter(|r| limit.is_none_or(|at| r.at <= at));
            self.captured_maintenance = CapturedMaintenance::Frozen { reclaim, origin };
        }
    }

    fn fill_frozen(&mut self, shared: &process::SharedFeed, residency_snap: Option<ResidencySample>) {
        if self.frozen_allocator.is_none() {
            self.frozen_allocator = shared.latest_allocator_for_history();
        }
        self.freeze_maintenance_if_live(shared);
        // The pair is taken whole or not at all: never add pool detail to a frozen owner snapshot.
        if self.frozen_residency.is_none() { self.frozen_residency = residency_snap.map(Box::new); }
        self.pose_telemetry.freeze_if_unset();
        self.timeline_veto.freeze_if_unset();
    }

    fn reset_live_caches(&mut self) {
        self.cache_baseline = CacheBaseline::Unset;
        self.self_draw_filter.set(SelfDrawFilter::Normal);
        self.cached_residency.borrow_mut().clear();
        self.cached_allocator.set(None);
    }

    fn sync_plugin_live(&self, force: bool) {
        if let Ok(slot) = self.plugin_live.try_borrow()
            && let Some(live) = slot.as_ref()
        {
            live.sync(&self.state, self.drawn_seq.get(), force);
        }
    }

    fn current_allocator(&self) -> Option<AllocatorStats> {
        match self.mode {
            PanelMode::Seeded => None,
            PanelMode::Closed | PanelMode::Open => {
                if self.state.is_frozen() {
                    self.frozen_allocator
                } else {
                    process::latest_allocator()
                }
            }
        }
    }

    fn open_capture(
        &mut self,
        waker: Option<Waker>,
        now: Instant,
        clock: f64,
        caches: AppCacheSample,
        tx: &mut Tx,
    ) -> bool {
        self.state.observer().set_waker(waker);
        self.state.set_export_recording(true);
        self.cache_baseline = CacheBaseline::Synced(caches);
        self.reset_poll_clock(Some(tx));
        process::ingest_outside_lock();
        let outcome = process::with_feed(|shared| {
            let out = self.state.show(&mut shared.feed, now, clock);
            shared.sync_lease_state();
            out
        });
        if !self.state.is_frozen() {
            self.pose_telemetry.begin_capture();
        }
        let changed = self.apply_outcome(outcome, tx);
        self.sync_plugin_live(true);
        changed
    }

    fn pause_capture(
        &mut self,
        now: Instant,
        clock: f64,
        residency_snap: Option<ResidencySample>,
        tx: &mut Tx,
    ) {
        if self.mode == PanelMode::Seeded || !self.state.is_visible() { return; }
        process::ingest_outside_lock();
        let outcome = process::with_feed(|shared| {
            // If an armed trigger auto-froze before `poll()`, retain frozen process history,
            // allocator stats, and residency before `set_visible(false)` drops the final lease.
            if self.state.is_frozen() {
                self.fill_frozen(shared, residency_snap);
                if self.state.poll_with_clock(&mut shared.feed, now, clock, false).cancel_wake {
                    self.wake_slot.set(WakeSlot::CancelPending);
                }
            }
            let out = self.state.set_visible(false, &mut shared.feed, now, clock);
            // Preserves the rolling export ring while `Capture::Frozen`, drops it otherwise.
            self.state.set_export_recording(false);
            shared.sync_lease_state();
            out
        });
        if !self.state.is_frozen() { self.clear_frozen(); }
        self.reset_live_caches();
        self.reset_poll_clock(Some(tx));
        let _ = self.apply_outcome(outcome, tx);
        self.cancel_wake_now(Some(tx));
    }

    /// Hides the panel on user close / toggle while preserving any frozen capture ring,
    /// retained process history, and freeze-time allocator/residency readings for reopen or export.
    fn hide_capture(
        &mut self,
        now: Instant,
        clock: f64,
        residency_snap: Option<ResidencySample>,
        tx: &mut Tx,
    ) {
        if self.mode == PanelMode::Seeded { return; }
        self.mode = PanelMode::Closed;
        self.pause_capture(now, clock, residency_snap, tx);
        self.state.observer().set_waker(None);
        if !self.state.is_frozen() { self.clear_frozen(); }
        self.cancel_wake_now(Some(tx));
    }

    /// Unconditionally releases leases, retained history, export ring, and span scratch on
    /// OS window teardown.
    fn close_capture(&mut self, tx: Option<&mut Tx>) {
        if self.mode == PanelMode::Seeded { return; }
        self.mode = PanelMode::Closed;
        self.reset_poll_clock(None);
        self.clear_frozen();
        self.pose_telemetry.stop_capture();
        self.state.observer().set_waker(None);
        process::with_feed(|shared| {
            self.state.close();
            self.state.set_export_recording(false);
            self.state.release_export_ring();
            shared.sync_lease_state();
        });
        *self.plugin_live.borrow_mut() = None;
        self.reset_live_caches();
        self.cancel_wake_now(tx);
    }

    fn is_idle_closed(&self) -> bool {
        self.mode == PanelMode::Closed
            && !self.state.is_visible()
            && !self.state.is_frozen()
            && self.state.snapshot().is_none()
            && self.frozen_allocator.is_none()
            && matches!(self.captured_maintenance, CapturedMaintenance::Live)
            && self.frozen_residency.is_none()
            && !self.detail.is_held()
            && !self.pose_telemetry.has_frozen()
            && !self.timeline_veto.has_frozen()
            && self.plugin_live.try_borrow().is_ok_and(|p| p.is_none())
    }
}

/// Installs `handle`'s [`PerfPanelState`] into `app`'s [`PERF`] slot during window initialization.
#[cfg(feature = "perf-monitor")]
pub fn install(app: &mut App, handle: WindowHandle) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    if let Some(state) = handle.pending_state.borrow_mut().take() {
        slot.spans = state.host_spans();
        slot.state = state;
        slot.drawn_seq = handle.drawn_seq;
        slot.activity_seq = handle.activity_seq;
        slot.self_draw_filter = handle.self_draw_filter;
        slot.monitor_epoch = handle.monitor_epoch;
        slot.frozen_at = handle.frozen_at;
    }
}

/// Returns `app`'s window-scoped `MaintenanceReclaim` for `Export Logs` (`perf_v1.rs`): preserves
/// `Frozen { reclaim: None, .. }` when frozen prior to any maintenance pass so later live sampling
/// on another window never overwrites a frozen capture.
#[cfg(feature = "perf-monitor")]
pub fn maintenance_reclaim_for_window(app: &App) -> Option<process::MaintenanceReclaim> {
    let Some(slot) = perf_slot(app) else {
        return process::latest_maintenance_reclaim();
    };
    if slot.mode == PanelMode::Seeded {
        return None;
    }
    match slot.captured_maintenance {
        CapturedMaintenance::Frozen { reclaim, .. } => reclaim,
        CapturedMaintenance::Live if slot.state.is_frozen() => {
            let limit = slot.frozen_at.get();
            process::latest_maintenance_reclaim().filter(|r| limit.is_none_or(|at| r.at <= at))
        }
        CapturedMaintenance::Live => process::latest_maintenance_reclaim(),
    }
}

#[cfg(feature = "perf-monitor")]
#[inline]
fn perf_slot(app: &App) -> Option<&WindowPerf> { app.kernel.slots.try_untracked(&PERF) }

#[cfg(feature = "perf-monitor")]
#[inline]
fn plugin_cache_counts(app: &App) -> (u64, u64) { (app.plugins.hits.get(), app.plugins.renders.get()) }

#[cfg(feature = "perf-monitor")]
#[inline]
pub(crate) fn record_timeline_cache(app: &App, hit: bool) {
    if let Some(slot) = perf_slot(app) {
        let cell = if hit { &slot.timeline_hits } else { &slot.timeline_misses };
        cell.set(cell.get().wrapping_add(1));
    }
}

#[cfg(feature = "perf-monitor")]
#[inline]
fn sample_app_caches(app: &App) -> AppCacheSample {
    let (timeline_hits, timeline_misses) = perf_slot(app)
        .map_or((0, 0), |slot| (slot.timeline_hits.get(), slot.timeline_misses.get()));
    let (plugin_hits, plugin_misses) = plugin_cache_counts(app);
    AppCacheSample { timeline_hits, timeline_misses, plugin_hits, plugin_misses }
}

/// Returns a cloned [`HostSpanHandle`] strictly when this window's `FrameGate` is enabled.
///
/// Closed fast path: `try_untracked` + 1 relaxed atomic load, zero borrows, zero clock reads,
/// zero allocations, and zero `Tracked` touches.
#[cfg(feature = "perf-monitor")]
#[inline]
pub fn active_span_handle(app: &App) -> Option<HostSpanHandle> {
    let slot = perf_slot(app)?;
    slot.spans.is_enabled().then(|| slot.spans.clone())
}

/// Returns the edge currently displaying the native panel, or `None` while closed / on a fixture stage.
#[cfg(feature = "perf-monitor")]
#[inline]
pub fn active_edge(app: &App) -> Option<SlotEdge> {
    if app.fixture_run.stage.is_some() { return None; }
    let slot = perf_slot(app).filter(|s| s.state.is_visible())?;
    Some(if slot.state.layout().is_bottom() { SlotEdge::Bottom } else { SlotEdge::Right })
}

/// Returns the native panel's mounted [`RetainedRegion`] for `edge` when an isolated
/// `CommitKind::Retained` splice can serve this tick (returns `None` if a root-overlay toast
/// was pushed or the region is not yet mounted).
#[cfg(feature = "perf-monitor")]
pub(crate) fn try_mounted_region(app: &App, edge: SlotEdge) -> Option<&RetainedRegion> {
    let slot = perf_slot(app)?;
    if slot.needs_root_rebuild.replace(false) { return None; }
    let region = match edge { SlotEdge::Bottom => &slot.bottom_region, SlotEdge::Right => &slot.right_region };
    region.is_mounted().then_some(region)
}

/// Clears and returns whether a prior poll queued a root-overlay toast while closed.
#[cfg(feature = "perf-monitor")]
pub(crate) fn take_needs_root_rebuild(app: &App) -> bool {
    perf_slot(app).is_some_and(|s| s.needs_root_rebuild.replace(false))
}

/// Samples the window's residency handle only when already frozen without a captured snapshot.
#[cfg(feature = "perf-monitor")]
fn pending_frozen_residency(app: &App) -> Option<ResidencySample> {
    perf_slot(app)
        .is_some_and(|s| s.state.is_frozen() && s.frozen_residency.is_none())
        .then(|| residency::window_snapshot(app))
        .flatten()
}

/// Hides the native panel for `app`'s window while preserving any frozen capture trace.
#[cfg(feature = "perf-monitor")]
fn hide_panel(app: &mut App, tx: &mut Tx) {
    let needs_hide = perf_slot(app).is_some_and(|s| {
        s.mode != PanelMode::Seeded && (s.mode != PanelMode::Closed || s.state.is_visible())
    });
    if !needs_hide { return; }
    let (now, clock, res_snap) = (rune::time::now(), *app.clock, pending_frozen_residency(app));
    if let Some(slot) = app.kernel.slots.try_get_mut(&PERF) {
        slot.hide_capture(now, clock, res_snap, tx);
    }
    residency::sync_detail(app);
    tx.instant();
}

/// Borrows this window's raw `WindowSnapshot` and shared launch origin on live (non-seeded)
/// windows so `Diagnostics.Perf()` projects raw `exclusiveMs`, `uiAllocRequests`, and breach stages.
#[cfg(feature = "perf-monitor")]
fn with_live_snapshot<R>(
    app: &App,
    f: impl FnOnce(&rune_perf_monitor::WindowSnapshot<'_>, Instant) -> R,
) -> Option<R> {
    let slot = perf_slot(app).filter(|s| s.mode != PanelMode::Seeded)?;
    slot.state.with_window_snapshot(rune::time::now(), f)
}
