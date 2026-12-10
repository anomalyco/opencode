//! Per-window native performance monitor adapter over [`rune_perf_monitor::ui::PerfPanel`].
//!
//! Replaces the retired bundled JS plugin (`plugins/perf/`) and duplicated chart/ring/state code
//! with upstream `rune-perf-monitor`'s native GPU vector panel across all four docked layouts
//! (`BottomTape`, `BottomFull`, `RightTape`, `RightFull`).
//!
//! - Stored per-window in [`PERF`] (`opencode_kernel::StateSlots`), adding zero fields to `App`.
//! - Zero idle overhead invariant: every window starts closed with zero `SamplingLease`s, a
//!   disabled `FrameGate`, zero timers, zero wakes, zero mutex locks, and zero allocations.
//! - Retains app-specific [`spans`] (15 `HOST_SPAN_NAMES`), export-only `breakdown` (21 `app.*`
//!   keys), conditional Linux `mimalloc` arena gauges via `PerfAttribution`, `rune.perf.v1` JSON
//!   trace export, and `ui.perfChart` / `Diagnostics.Perf*` compatibility for third-party plugins.

// Keep unsafe denied across `shell::perf`; only `process::mimalloc_stats::sample` opts in on
// Linux builds with `#[allow(unsafe_code)]` for version- and size-checked `mi_stats_get`.
#![deny(unsafe_code)]

mod breakdown;
pub mod export;
mod fast_paths;
mod panel;
mod pose;
pub mod process;
mod residency;
pub mod scenes;
pub mod snapshot;
pub mod spans;
mod timeline_veto;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kernel::Slot;
use rune::render::residency::ResidencySample;
use rune::time::Instant;
use rune::{FrameGate, FrameObservation, FrameOutcome, RetainedRegion, Tx, Waker};
use rune_perf_monitor::ui::{
    PERF_WAKE_KEY, PanelPollOutcome, PerfObserverHandle, PerfPanelState, launch_origin,
};
use rune_perf_monitor::{CacheCounts, Control, HostSpanHandle, MonitorConfig};

pub use self::export::start_export;
pub(crate) use self::panel::{PluginLiveChart, live_chart_source};
pub use self::panel::{dep_version, perf_theme, pub_version, render_edge, snapshot_for_window};
pub(crate) use self::pose::on_frame_drawn;
use self::process::AllocatorStats;
pub use self::scenes::seed_view_data;
use crate::App;
use crate::shell::tick_cadence::{
    PERF_POLL_WAKE_KEY, PerfPollClock, PerfPollEffect, PerfPollEvent, WakeEffect, apply_wake,
    step_perf_poll_clock,
};

/// Which global window edge hosts the native [`rune_perf_monitor::ui::PerfPanel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlotEdge { Bottom, Right }

/// Explicit per-window user display mode (isolated per window; never persisted as open).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PanelMode {
    /// Closed by user or at launch: zero leases, disabled gate, zero wakes.
    #[default]
    Closed,
    /// Toggled open by the user; survives OS window minimize/hide while capture stays paused.
    Open,
    /// Deterministic headless `--snap` fixture scene (`scenes.rs`).
    Seeded,
}

/// Explicit baseline tracker feeding plugin surface memo hit/miss deltas into app cache slot 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CacheBaseline {
    #[default]
    Unset,
    Synced { hits: u64, renders: u64 },
}

/// Deferred `tx.cancel_wake(PERF_WAKE_KEY)` for lifecycle hooks without `&mut Tx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WakeSlot { #[default] Synced, CancelPending }

/// Explicit filter preventing a panel-only redraw (`!app_changed && perf_changed`) from
/// self-arming `PERF_POLL_WAKE_KEY` on the following idle tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SelfDrawFilter { #[default] Normal, IgnoreNextUnprompted }

/// Per-window slot holding this window's isolated native performance monitor state.
pub static PERF: Slot<WindowPerf> = Slot::new();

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
#[derive(Clone)]
pub struct WindowHandle {
    observer: PerfObserverHandle,
    pending_state: Rc<RefCell<Option<PerfPanelState>>>,
    drawn_seq: Rc<Cell<u64>>,
    activity_seq: Rc<Cell<u64>>,
    self_draw_filter: Rc<Cell<SelfDrawFilter>>,
}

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
        }
    }

    pub fn gate(&self) -> FrameGate {
        self.observer.gate()
    }

    /// Invoked from Rune's `.on_frame_observation_when` callback on the UI thread.
    /// Zero allocations and skipped completely while hidden (`FrameGate` disabled).
    pub fn observe(&self, event: FrameObservation<'_>) {
        if let FrameObservation::Encoded(enc) = &event
            && enc.outcome() == FrameOutcome::Drawn
        {
            self.drawn_seq.set(self.drawn_seq.get().wrapping_add(1));
            let suppressed = self.self_draw_filter.replace(SelfDrawFilter::Normal)
                == SelfDrawFilter::IgnoreNextUnprompted
                && enc.input_to_frame().is_none();
            if !suppressed {
                self.activity_seq.set(self.activity_seq.get().wrapping_add(1));
            }
        }
        self.observer.observe(event);
    }
}

impl Default for WindowHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-window performance monitor state kept inside [`PERF`] (`opencode_kernel::StateSlots`).
pub struct WindowPerf {
    state: PerfPanelState,
    spans: HostSpanHandle,
    drawn_seq: Rc<Cell<u64>>,
    activity_seq: Rc<Cell<u64>>,
    self_draw_filter: Rc<Cell<SelfDrawFilter>>,
    mode: PanelMode,
    cache_baseline: CacheBaseline,
    /// Retained allocator reading captured at freeze time so frozen panels stay accurate after
    /// the last live lease drops and clears shared history.
    frozen_allocator: Option<AllocatorStats>,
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
    /// Live host sub-spans cached per `win_rev` (or `pub_rev` when frozen) for `RightFull`.
    cached_spans: RefCell<panel::SpanCache>,
    /// Live per-window residency snapshot cached per `proc_rev` (`1 Hz`, or `pub_rev` during warmup/freeze).
    cached_residency: RefCell<residency::ResidencyCache>,
    /// Live per-window allocator stats cached per shared process-feed revision `(feed_rev, stats)`.
    cached_allocator: Cell<Option<(u64, Option<AllocatorStats>)>>,
    poll_clock: Cell<PerfPollClock>,
    budget_ms: f32,
}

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
            mode: PanelMode::Closed,
            cache_baseline: CacheBaseline::Unset,
            frozen_allocator: None,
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
            cached_spans: RefCell::new(panel::SpanCache::default()),
            cached_residency: RefCell::new(residency::ResidencyCache::default()),
            cached_allocator: Cell::new(None),
            poll_clock: Cell::new(PerfPollClock::Unpolled),
            budget_ms,
        }
    }
}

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

    fn flush_cache_delta(&mut self, hits: u64, renders: u64) {
        if self.state.is_frozen() {
            return;
        }
        match self.cache_baseline {
            CacheBaseline::Unset => self.cache_baseline = CacheBaseline::Synced { hits, renders },
            CacheBaseline::Synced { hits: prev_h, renders: prev_r } => {
                let (dh, dr) = (hits.saturating_sub(prev_h), renders.saturating_sub(prev_r));
                self.cache_baseline = CacheBaseline::Synced { hits, renders };
                if dh > 0 || dr > 0 {
                    self.state.record_cache(0, CacheCounts::new(dh, dr));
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

    pub(super) fn clear_frozen(&mut self) {
        self.frozen_allocator = None;
        self.frozen_residency = None;
        self.pose_telemetry.clear_frozen();
        self.timeline_veto.clear_frozen();
    }

    fn fill_frozen(
        &mut self,
        alloc: impl FnOnce() -> Option<AllocatorStats>,
        residency_snap: Option<ResidencySample>,
    ) {
        if self.frozen_allocator.is_none() { self.frozen_allocator = alloc(); }
        // The pair is taken whole or not at all: never add pool detail to a frozen owner snapshot.
        if self.frozen_residency.is_none() { self.frozen_residency = residency_snap.map(Box::new); }
        self.pose_telemetry.freeze_if_unset();
        self.timeline_veto.freeze_if_unset();
    }

    pub(super) fn reset_live_caches(&mut self, clear_spans: bool) {
        self.cache_baseline = CacheBaseline::Unset;
        self.self_draw_filter.set(SelfDrawFilter::Normal);
        self.cached_residency.borrow_mut().clear();
        self.cached_allocator.set(None);
        if clear_spans { self.cached_spans.borrow_mut().clear(); }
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
        hits: u64,
        renders: u64,
        tx: &mut Tx,
    ) -> bool {
        self.state.observer().set_waker(waker);
        self.state.set_export_recording(true);
        self.cache_baseline = CacheBaseline::Synced { hits, renders };
        self.reset_poll_clock(Some(tx));
        process::ingest_outside_lock();
        let outcome = process::with_feed(|shared| {
            let out = self.state.show(&mut shared.feed, now, clock);
            shared.sync_lease_state();
            out
        });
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
                self.fill_frozen(|| shared.latest_allocator_for_history(), residency_snap);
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
        self.reset_live_caches(false);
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
        self.state.observer().set_waker(None);
        process::with_feed(|shared| {
            self.state.close();
            self.state.set_export_recording(false);
            self.state.release_export_ring();
            shared.sync_lease_state();
        });
        *self.plugin_live.borrow_mut() = None;
        self.reset_live_caches(true);
        self.cancel_wake_now(tx);
    }

    fn is_idle_closed(&self) -> bool {
        self.mode == PanelMode::Closed
            && !self.state.is_visible()
            && !self.state.is_frozen()
            && self.state.snapshot().is_none()
            && self.frozen_allocator.is_none()
            && self.frozen_residency.is_none()
            && !self.detail.is_held()
            && !self.pose_telemetry.has_frozen()
            && !self.timeline_veto.has_frozen()
            && self.plugin_live.try_borrow().is_ok_and(|p| p.is_none())
    }
}

/// Installs `handle`'s [`PerfPanelState`] into `app`'s [`PERF`] slot during window initialization.
pub fn install(app: &mut App, handle: WindowHandle) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    if let Some(state) = handle.pending_state.borrow_mut().take() {
        slot.spans = state.host_spans();
        slot.state = state;
        slot.drawn_seq = handle.drawn_seq;
        slot.activity_seq = handle.activity_seq;
        slot.self_draw_filter = handle.self_draw_filter;
    }
}

#[inline]
fn perf_slot(app: &App) -> Option<&WindowPerf> { app.kernel.slots.try_untracked(&PERF) }

#[inline]
fn plugin_cache_counts(app: &App) -> (u64, u64) { (app.plugins.hits.get(), app.plugins.renders.get()) }

/// Returns a cloned [`HostSpanHandle`] strictly when this window's `FrameGate` is enabled.
///
/// Closed fast path: `try_untracked` + 1 relaxed atomic load, zero borrows, zero clock reads,
/// zero allocations, and zero `Tracked` touches.
#[inline]
pub fn active_span_handle(app: &App) -> Option<HostSpanHandle> {
    let slot = perf_slot(app)?;
    slot.spans.is_enabled().then(|| slot.spans.clone())
}

/// Returns the edge currently displaying the native panel, or `None` while closed / on a fixture stage.
#[inline]
pub fn active_edge(app: &App) -> Option<SlotEdge> {
    if app.fixture_run.stage.is_some() { return None; }
    let slot = perf_slot(app).filter(|s| s.state.is_visible())?;
    Some(if slot.state.layout().is_bottom() { SlotEdge::Bottom } else { SlotEdge::Right })
}

/// Returns the native panel's mounted [`RetainedRegion`] for `edge` when an isolated
/// `CommitKind::Retained` splice can serve this tick (returns `None` if a root-overlay toast
/// was pushed or the region is not yet mounted).
pub(crate) fn try_mounted_region(app: &App, edge: SlotEdge) -> Option<&RetainedRegion> {
    let slot = perf_slot(app)?;
    if slot.needs_root_rebuild.replace(false) { return None; }
    let region = match edge { SlotEdge::Bottom => &slot.bottom_region, SlotEdge::Right => &slot.right_region };
    region.is_mounted().then_some(region)
}

/// Clears and returns whether a prior poll queued a root-overlay toast while closed.
pub(crate) fn take_needs_root_rebuild(app: &App) -> bool {
    perf_slot(app).is_some_and(|s| s.needs_root_rebuild.replace(false))
}

/// Samples the window's residency handle only when already frozen without a captured snapshot.
fn pending_frozen_residency(app: &App) -> Option<ResidencySample> {
    perf_slot(app)
        .is_some_and(|s| s.state.is_frozen() && s.frozen_residency.is_none())
        .then(|| residency::window_snapshot(app))
        .flatten()
}

/// Hides the native panel for `app`'s window while preserving any frozen capture trace.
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

/// Built-in `perf.toggle` (`Ctrl/Cmd+Shift+F3`) command handler. Isolated to `app`'s window.
pub fn toggle(app: &mut App, tx: &mut Tx) {
    match perf_slot(app).map_or(PanelMode::Closed, |s| s.mode) {
        PanelMode::Seeded => return,
        PanelMode::Open => { hide_panel(app, tx); return; }
        PanelMode::Closed => {}
    }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let on_fixture = app.fixture_run.stage.is_some();
    let (hits, renders) = plugin_cache_counts(app);
    let layout = panel::load_saved_layout();
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.mode = PanelMode::Open;
    slot.state.set_layout(layout);
    if !on_fixture {
        let _ = slot.open_capture(waker, now, clock, hits, renders, tx);
    } else {
        slot.cache_baseline = CacheBaseline::Synced { hits, renders };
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
    let (hits, renders) = plugin_cache_counts(app);
    let res_snap = (!shown).then(|| pending_frozen_residency(app)).flatten();
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else { return };
    if !shown {
        slot.pause_capture(now, clock, res_snap, tx);
    } else {
        let _ = slot.open_capture(waker, now, clock, hits, renders, tx);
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
    let (hits, renders) = plugin_cache_counts(app);
    let res_snap = matches!(control, Control::Freeze).then(|| residency::window_snapshot(app)).flatten();
    let slot = app.kernel.slots.get_or_default(&PERF);
    let visible = slot.state.is_visible();
    if visible && matches!(control, Control::Arm) { slot.state.observer().set_waker(waker); }
    let was_frozen = slot.state.is_frozen();
    slot.self_draw_filter.set(SelfDrawFilter::Normal);
    slot.reset_poll_clock(Some(tx));
    if visible && !was_frozen && matches!(control, Control::Freeze) { slot.flush_cache_delta(hits, renders); }
    if visible { process::ingest_outside_lock(); }
    let unfreeze = matches!(control, Control::Clear | Control::Resume | Control::Arm);
    let outcome = process::with_feed(|shared| {
        if visible && !was_frozen && matches!(control, Control::Freeze) {
            slot.frozen_allocator = shared.latest_allocator_for_history();
            slot.frozen_residency = res_snap.map(Box::new);
            slot.pose_telemetry.freeze_if_unset();
            slot.timeline_veto.freeze_if_unset();
        } else if unfreeze {
            slot.clear_frozen();
        }
        slot.state.control(control, now, &shared.feed);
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
        slot.cache_baseline = CacheBaseline::Synced { hits, renders };
        slot.cached_residency.borrow_mut().clear();
        slot.cached_allocator.set(None);
    }
    if matches!(control, Control::Clear) {
        slot.cached_spans.borrow_mut().clear();
        slot.timeline_veto.reset_live();
        crate::plugin_host::ui::dep_stamps::reset();
    }
    let changed = slot.apply_outcome(outcome, tx);
    slot.sync_plugin_live(matches!(control, Control::Clear));
    residency::sync_detail(app);
    if changed { tx.instant(); }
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

    let (clock, (hits, renders)) = (*app.clock, plugin_cache_counts(app));
    let deferred_cache_dirty = (displayed && state_visible).then(|| {
        perf_slot(app).and_then(|slot| {
            panel::try_defer_live_poll(slot, clock, app_changed, tx).then(|| {
                !slot.state.is_frozen() && slot.cache_baseline != CacheBaseline::Synced { hits, renders }
            })
        })
    }).flatten();
    if let Some(cache_dirty) = deferred_cache_dirty {
        if cache_dirty && let Some(slot) = app.kernel.slots.try_get_mut(&PERF) {
            slot.flush_cache_delta(hits, renders);
        }
        return toast_changed;
    }
    let now = rune::time::now();
    let waker = (displayed && !state_visible).then(|| (*app.waker).clone()).flatten();
    // Skip TLS lookup + handle clone + mutex on live poll ticks; sample only if already frozen.
    let res_snap = pending_frozen_residency(app);
    let slot = app.kernel.slots.get_or_default(&PERF);
    if !displayed {
        slot.pause_capture(now, clock, res_snap, tx);
        residency::sync_detail(app);
        return true;
    }
    if !slot.state.is_visible() {
        let opened = slot.open_capture(waker, now, clock, hits, renders, tx);
        residency::sync_detail(app);
        return opened || toast_changed;
    }
    process::ingest_outside_lock();
    slot.flush_cache_delta(hits, renders);
    let outcome = process::with_feed(|shared| {
        if slot.state.is_frozen() { slot.fill_frozen(|| shared.latest_allocator_for_history(), res_snap); }
        let out = slot.state.poll_with_clock(&mut shared.feed, now, clock, app_changed);
        if slot.state.is_frozen() {
            if slot.frozen_allocator.is_none() { slot.frozen_allocator = shared.latest_allocator_for_history(); }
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
        app.kernel.slots.get_or_default(&PERF).frozen_residency = Some(Box::new(snap));
    }
    residency::sync_detail(app);
    changed || toast_changed
}

/// Borrows this window's raw `WindowSnapshot` and shared launch origin on live (non-seeded)
/// windows so `Diagnostics.Perf()` projects raw `exclusiveMs`, `uiAllocRequests`, and breach stages.
fn with_live_snapshot<R>(
    app: &App,
    f: impl FnOnce(&rune_perf_monitor::WindowSnapshot<'_>, Instant) -> R,
) -> Option<R> {
    let slot = perf_slot(app).filter(|s| s.mode != PanelMode::Seeded)?;
    slot.state.with_window_snapshot(rune::time::now(), f)
}
