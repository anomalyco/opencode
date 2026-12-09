//! Per-window native performance monitor adapter over [`rune_perf_monitor::ui::PerfPanel`].
//!
//! Replaces the retired bundled JS plugin (`plugins/perf/`) and duplicated chart/ring/state code
//! with upstream `rune-perf-monitor`'s native GPU vector panel across all four docked layouts
//! (`BottomTape`, `BottomFull`, `RightTape`, `RightFull`).
//!
//! - Stored per-window in [`PERF`] (`opencode_kernel::StateSlots`), adding zero fields to `App`.
//! - Zero idle overhead invariant: every window starts closed with zero `SamplingLease`s, a
//!   disabled `FrameGate`, zero timers, zero wakes, zero mutex locks, and zero allocations.
//! - Retains app-specific [`spans`] (14 `HOST_SPAN_NAMES`), export-only `breakdown` (21 `app.*`
//!   keys), conditional Linux `mimalloc` arena gauges via `PerfAttribution`, `rune.perf.v1` JSON
//!   trace export, and `ui.perfChart` / `Diagnostics.Perf*` compatibility for third-party plugins.

// Keep unsafe denied across `shell::perf`; only `process::mimalloc_stats::sample` opts in on
// Linux builds with `#[allow(unsafe_code)]` for version- and size-checked `mi_stats_get`.
#![deny(unsafe_code)]

pub mod export;
mod panel;
pub mod process;
mod residency;
pub mod scenes;
pub mod snapshot;
pub mod spans;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kernel::Slot;
use rune::render::WindowResidency;
use rune::time::Instant;
use rune::{FrameGate, FrameObservation, FrameOutcome, RetainedRegion, Tx, Waker};
use rune_perf_monitor::ui::{
    PERF_WAKE_KEY, PanelPollOutcome, PanelSnapshot, PerfChartKind, PerfLayout, PerfObserverHandle,
    PerfPanelState, StageMode, launch_origin,
};
use rune_perf_monitor::{CacheCounts, Control, HostSpanHandle, MonitorConfig};
use rune_psychoscript::Data;

pub use self::export::start_export;
pub(crate) use self::panel::PluginLiveChart;
pub use self::panel::{perf_theme, render_edge};
use self::process::AllocatorStats;
use self::snapshot::PerfSnapshot;
use crate::App;
use crate::shell::tick_cadence::PerfPollClock;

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
}

impl WindowHandle {
    pub fn new() -> Self {
        let state = new_panel_state();
        let observer = state.observer();
        Self {
            observer,
            pending_state: Rc::new(RefCell::new(Some(state))),
            drawn_seq: Rc::new(Cell::new(0)),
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
    mode: PanelMode,
    cache_baseline: CacheBaseline,
    /// Retained allocator reading captured at freeze time so frozen panels stay accurate after
    /// the last live lease drops and clears shared history.
    frozen_allocator: Option<AllocatorStats>,
    /// Retained CPU/GPU residency ledger snapshot captured at freeze time.
    frozen_residency: Option<WindowResidency>,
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
    /// Live host sub-spans sampled once per `pub_rev` for `RightFull` (zero per-frame busting).
    cached_spans: RefCell<panel::SpanCache>,
    /// Live per-window residency snapshot cached once per `pub_rev` (zero per-frame busting).
    cached_residency: RefCell<residency::ResidencyCache>,
    poll_clock: Cell<PerfPollClock>,
    budget_ms: f32,
}

impl Drop for WindowPerf {
    fn drop(&mut self) {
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
            mode: PanelMode::Closed,
            cache_baseline: CacheBaseline::Unset,
            frozen_allocator: None,
            frozen_residency: None,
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
            poll_clock: Cell::new(PerfPollClock::Unpolled),
            budget_ms,
        }
    }
}

impl WindowPerf {
    fn apply_outcome(&self, outcome: PanelPollOutcome, tx: &mut Tx) -> bool {
        if self.wake_slot.replace(WakeSlot::Synced) == WakeSlot::CancelPending
            && outcome.wake_at.is_none()
            && !outcome.cancel_wake
        {
            tx.cancel_wake(PERF_WAKE_KEY);
        }
        outcome.apply_tx(tx)
    }

    fn cancel_wake_now(&self, tx: Option<&mut Tx>) {
        match tx {
            Some(tx) => {
                self.wake_slot.set(WakeSlot::Synced);
                tx.cancel_wake(PERF_WAKE_KEY);
            }
            None => self.wake_slot.set(WakeSlot::CancelPending),
        }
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
        self.poll_clock.set(PerfPollClock::Unpolled);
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
        residency_snap: Option<WindowResidency>,
        tx: &mut Tx,
    ) {
        if self.mode == PanelMode::Seeded || !self.state.is_visible() {
            return;
        }
        process::ingest_outside_lock();
        let outcome = process::with_feed(|shared| {
            // If an armed trigger auto-froze before `poll()`, retain frozen process history,
            // allocator stats, and residency before `set_visible(false)` drops the final lease.
            if self.state.is_frozen() {
                if self.frozen_allocator.is_none() {
                    self.frozen_allocator = shared.latest_allocator_for_history();
                }
                if self.frozen_residency.is_none() {
                    self.frozen_residency = residency_snap;
                }
                let pre = self.state.poll_with_clock(&mut shared.feed, now, clock, false);
                if pre.cancel_wake {
                    self.wake_slot.set(WakeSlot::CancelPending);
                }
            }
            let out = self.state.set_visible(false, &mut shared.feed, now, clock);
            // Preserves the rolling export ring while `Capture::Frozen`, drops it otherwise.
            self.state.set_export_recording(false);
            shared.sync_lease_state();
            out
        });
        if !self.state.is_frozen() {
            self.frozen_allocator = None;
            self.frozen_residency = None;
        }
        self.cached_residency.borrow_mut().clear();
        self.cache_baseline = CacheBaseline::Unset;
        self.poll_clock.set(PerfPollClock::Unpolled);
        let _ = self.apply_outcome(outcome, tx);
        self.cancel_wake_now(Some(tx));
    }

    /// Hides the panel on user close / toggle while preserving any frozen capture ring,
    /// retained process history, and freeze-time allocator/residency readings for reopen or export.
    fn hide_capture(
        &mut self,
        now: Instant,
        clock: f64,
        residency_snap: Option<WindowResidency>,
        tx: &mut Tx,
    ) {
        if self.mode == PanelMode::Seeded {
            return;
        }
        self.mode = PanelMode::Closed;
        self.pause_capture(now, clock, residency_snap, tx);
        self.state.observer().set_waker(None);
        if !self.state.is_frozen() {
            self.frozen_allocator = None;
            self.frozen_residency = None;
        }
        self.cancel_wake_now(Some(tx));
    }

    /// Unconditionally releases leases, retained history, export ring, and span scratch on
    /// OS window teardown.
    fn close_capture(&mut self, tx: Option<&mut Tx>) {
        if self.mode == PanelMode::Seeded {
            return;
        }
        self.mode = PanelMode::Closed;
        self.cache_baseline = CacheBaseline::Unset;
        self.poll_clock.set(PerfPollClock::Unpolled);
        self.frozen_allocator = None;
        self.frozen_residency = None;
        self.state.observer().set_waker(None);
        process::with_feed(|shared| {
            self.state.close();
            self.state.set_export_recording(false);
            self.state.release_export_ring();
            shared.sync_lease_state();
        });
        *self.plugin_live.borrow_mut() = None;
        self.cached_spans.borrow_mut().clear();
        self.cached_residency.borrow_mut().clear();
        self.cancel_wake_now(tx);
    }

    fn is_idle_closed(&self) -> bool {
        self.mode == PanelMode::Closed
            && !self.state.is_visible()
            && !self.state.is_frozen()
            && self.state.snapshot().is_none()
            && self.frozen_allocator.is_none()
            && self.frozen_residency.is_none()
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
    }
}

/// Returns a cloned [`HostSpanHandle`] strictly when this window's `FrameGate` is enabled.
///
/// Closed fast path: `try_untracked` + 1 relaxed atomic load, zero borrows, zero clock reads,
/// zero allocations, and zero `Tracked` touches.
#[inline]
pub fn active_span_handle(app: &App) -> Option<HostSpanHandle> {
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    slot.spans.is_enabled().then(|| slot.spans.clone())
}

/// Returns the edge currently displaying the native panel, or `None` while closed / on a fixture stage.
#[inline]
pub fn active_edge(app: &App) -> Option<SlotEdge> {
    if app.fixture_run.stage.is_some() {
        return None;
    }
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if !slot.state.is_visible() {
        return None;
    }
    Some(if slot.state.layout().is_bottom() { SlotEdge::Bottom } else { SlotEdge::Right })
}

/// Returns the native panel's mounted [`RetainedRegion`] for `edge` when an isolated
/// `CommitKind::Retained` splice can serve this tick (returns `None` if a root-overlay toast
/// was pushed or the region is not yet mounted).
pub(crate) fn try_mounted_region(app: &App, edge: SlotEdge) -> Option<&RetainedRegion> {
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if slot.needs_root_rebuild.replace(false) {
        return None;
    }
    let region = match edge {
        SlotEdge::Bottom => &slot.bottom_region,
        SlotEdge::Right => &slot.right_region,
    };
    region.is_mounted().then_some(region)
}

/// Clears and returns whether a prior poll queued a root-overlay toast while closed.
pub(crate) fn take_needs_root_rebuild(app: &App) -> bool {
    app.kernel.slots.try_untracked(&PERF).is_some_and(|s| s.needs_root_rebuild.replace(false))
}

/// Samples the window's residency handle only when already frozen without a captured snapshot.
fn pending_frozen_residency(app: &App) -> Option<WindowResidency> {
    let need = app
        .kernel
        .slots
        .try_untracked(&PERF)
        .is_some_and(|s| s.state.is_frozen() && s.frozen_residency.is_none());
    need.then(|| residency::window_snapshot(app)).flatten()
}

/// Hides the native panel for `app`'s window while preserving any frozen capture trace.
fn hide_panel(app: &mut App, tx: &mut Tx) {
    let needs_hide = app.kernel.slots.try_untracked(&PERF).is_some_and(|s| {
        s.mode != PanelMode::Seeded && (s.mode != PanelMode::Closed || s.state.is_visible())
    });
    if !needs_hide {
        return;
    }
    let (now, clock, res_snap) = (rune::time::now(), *app.clock, pending_frozen_residency(app));
    if let Some(slot) = app.kernel.slots.try_get_mut(&PERF) {
        slot.hide_capture(now, clock, res_snap, tx);
    }
    tx.instant();
}

/// Built-in `perf.toggle` (`Ctrl/Cmd+Shift+F3`) command handler. Isolated to `app`'s window.
pub fn toggle(app: &mut App, tx: &mut Tx) {
    let mode = app.kernel.slots.try_untracked(&PERF).map_or(PanelMode::Closed, |s| s.mode);
    match mode {
        PanelMode::Seeded => return,
        PanelMode::Open => {
            hide_panel(app, tx);
            return;
        }
        PanelMode::Closed => {}
    }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let (on_fixture, hits, renders) =
        (app.fixture_run.stage.is_some(), app.plugins.hits.get(), app.plugins.renders.get());
    let layout = panel::load_saved_layout();
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.mode = PanelMode::Open;
    slot.state.set_layout(layout);
    if !on_fixture {
        let _ = slot.open_capture(waker, now, clock, hits, renders, tx);
    } else {
        slot.cache_baseline = CacheBaseline::Synced { hits, renders };
    }
    tx.instant();
}

/// Pauses sampling immediately on minimize/hide without clearing `PanelMode::Open`, and resumes
/// automatically when the window becomes visible again. Zero `Tracked` touches while closed.
pub fn on_visibility(app: &mut App, shown: bool, tx: &mut Tx) {
    let on_fixture = app.fixture_run.stage.is_some();
    let action_needed = app.kernel.slots.try_untracked(&PERF).is_some_and(|slot| {
        if slot.mode == PanelMode::Seeded {
            return false;
        }
        if !shown {
            slot.state.is_visible()
        } else {
            slot.mode == PanelMode::Open && !on_fixture && !slot.state.is_visible()
        }
    });
    if !action_needed {
        return;
    }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let (hits, renders) = (app.plugins.hits.get(), app.plugins.renders.get());
    let res_snap = (!shown).then(|| pending_frozen_residency(app)).flatten();
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    if !shown {
        slot.pause_capture(now, clock, res_snap, tx);
    } else {
        let _ = slot.open_capture(waker, now, clock, hits, renders, tx);
        tx.instant();
    }
}

/// Immediately closes the monitor, releases any `SamplingLease`, drops the export frame ring and
/// idle span scratch, and disables `FrameGate` on window teardown. Zero `Tracked` touches if idle.
pub fn on_close(app: &mut App) {
    let skip = app
        .kernel
        .slots
        .try_untracked(&PERF)
        .is_none_or(|s| s.mode == PanelMode::Seeded || s.is_idle_closed());
    if skip {
        return;
    }
    if let Some(slot) = app.kernel.slots.try_get_mut(&PERF) {
        slot.close_capture(None);
    }
}

/// Forwards real lifecycle rest (`App::on_rest`) and brackets an asynchronous post-rest OS memory
/// read strictly when this window owns an active lease. Never requests a frame or touches `Tracked`
/// while closed.
pub fn on_rest(app: &mut App) {
    let active = app
        .kernel
        .slots
        .try_untracked(&PERF)
        .is_some_and(|s| s.mode != PanelMode::Seeded && s.state.is_visible());
    if !active {
        return;
    }
    let now = rune::time::now();
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    let has_lease = slot.state.has_active_lease();
    slot.state.on_rest(now, None);
    slot.poll_clock.set(PerfPollClock::Unpolled);
    slot.wake_slot.set(WakeSlot::CancelPending);
    process::note_rest(has_lease, now);
}

/// Applies a validated `Diagnostics.PerfControl` command (or native panel control action) to
/// `app`'s window monitor only, forwarding any `wake_at` / `cancel_wake` onto `tx`.
pub fn apply_control(app: &mut App, control: Control, tx: &mut Tx) {
    if app.kernel.slots.try_untracked(&PERF).is_some_and(|s| s.mode == PanelMode::Seeded) {
        return;
    }
    let (now, clock, waker) = (rune::time::now(), *app.clock, (*app.waker).clone());
    let (hits, renders) = (app.plugins.hits.get(), app.plugins.renders.get());
    let res_snap = matches!(control, Control::Freeze)
        .then(|| residency::window_snapshot(app))
        .flatten();
    let slot = app.kernel.slots.get_or_default(&PERF);
    let visible = slot.state.is_visible();
    if visible && matches!(control, Control::Arm) {
        slot.state.observer().set_waker(waker);
    }
    let was_frozen = slot.state.is_frozen();
    slot.poll_clock.set(PerfPollClock::Unpolled);
    if visible { process::ingest_outside_lock(); }
    let outcome = process::with_feed(|shared| {
        if visible && !was_frozen && matches!(control, Control::Freeze) {
            slot.frozen_allocator = shared.latest_allocator_for_history();
            slot.frozen_residency = res_snap;
        } else if matches!(control, Control::Resume | Control::Arm | Control::Clear) {
            slot.frozen_allocator = None;
            slot.frozen_residency = None;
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
    if matches!(control, Control::Clear | Control::Resume | Control::Arm) {
        slot.cache_baseline = CacheBaseline::Synced { hits, renders };
    }
    if matches!(control, Control::Clear | Control::Resume | Control::Arm) {
        slot.cached_residency.borrow_mut().clear();
    }
    if matches!(control, Control::Clear) {
        slot.cached_spans.borrow_mut().clear();
    }
    let changed = slot.apply_outcome(outcome, tx);
    slot.sync_plugin_live(matches!(control, Control::Clear));
    if changed {
        tx.instant();
    }
}

/// Per-window poll called from `tick::poll`.
///
/// Closed fast path: zero `SamplingLease`s, zero timers, zero wakes, zero mutex locks, zero clock
/// reads, zero allocations, and zero `Tracked` mutations.
pub fn poll(app: &mut App, app_changed: bool, tx: &mut Tx) -> bool {
    let (mode, state_visible, export_ready) = {
        let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
            return false;
        };
        let export_ready = slot.native_export.has_result();
        if slot.mode == PanelMode::Closed && !slot.state.is_visible() && !export_ready {
            if slot.wake_slot.replace(WakeSlot::Synced) == WakeSlot::CancelPending {
                tx.cancel_wake(PERF_WAKE_KEY);
            }
            return false;
        }
        (slot.mode, slot.state.is_visible(), export_ready)
    };

    let mut toast_changed = false;
    if export_ready
        && let Some(res) = app.kernel.slots.try_untracked(&PERF).and_then(|s| s.native_export.take())
    {
        export::show_export_toast(app, res);
        if let Some(slot) = app.kernel.slots.try_untracked(&PERF) {
            slot.needs_root_rebuild.set(true);
        }
        toast_changed = true;
    }
    if mode == PanelMode::Seeded {
        return toast_changed;
    }

    let displayed = mode == PanelMode::Open
        && app.fixture_run.stage.is_none()
        && crate::plugin_host::services::app_meta::window_visible(app);
    if !displayed && !state_visible {
        if let Some(slot) = app.kernel.slots.try_untracked(&PERF)
            && slot.wake_slot.replace(WakeSlot::Synced) == WakeSlot::CancelPending
        {
            tx.cancel_wake(PERF_WAKE_KEY);
        }
        return toast_changed;
    }

    let (clock, hits, renders) = (*app.clock, app.plugins.hits.get(), app.plugins.renders.get());
    if displayed && state_visible && !app_changed
        && let Some(slot) = app.kernel.slots.try_untracked(&PERF)
        && slot.poll_clock.get().matches_same_clock(clock, slot.drawn_seq.get())
        && (slot.state.is_frozen() || slot.cache_baseline == CacheBaseline::Synced { hits, renders })
    {
        return toast_changed;
    }
    let now = rune::time::now();
    let waker = (displayed && !state_visible).then(|| (*app.waker).clone()).flatten();
    // Skip TLS lookup + handle clone + mutex on live poll ticks; sample only if already frozen.
    let res_snap = pending_frozen_residency(app);
    let slot = app.kernel.slots.get_or_default(&PERF);
    if !displayed { slot.pause_capture(now, clock, res_snap, tx); return true; }
    if !slot.state.is_visible() {
        return slot.open_capture(waker, now, clock, hits, renders, tx) || toast_changed;
    }
    process::ingest_outside_lock();
    if !slot.state.is_frozen() {
        match slot.cache_baseline {
            CacheBaseline::Unset => slot.cache_baseline = CacheBaseline::Synced { hits, renders },
            CacheBaseline::Synced { hits: prev_h, renders: prev_r } => {
                let (dh, dr) = (hits.saturating_sub(prev_h), renders.saturating_sub(prev_r));
                slot.cache_baseline = CacheBaseline::Synced { hits, renders };
                if dh > 0 || dr > 0 { slot.state.record_cache(0, CacheCounts::new(dh, dr)); }
            }
        }
    }
    let outcome = process::with_feed(|shared| {
        if slot.state.is_frozen() {
            if slot.frozen_allocator.is_none() { slot.frozen_allocator = shared.latest_allocator_for_history(); }
            if slot.frozen_residency.is_none() { slot.frozen_residency = res_snap; }
        }
        let out = slot.state.poll_with_clock(&mut shared.feed, now, clock, app_changed);
        if slot.state.is_frozen() && slot.frozen_allocator.is_none() {
            slot.frozen_allocator = shared.latest_allocator_for_history();
        }
        shared.sync_lease_state();
        out
    });
    let need_res_after = slot.state.is_frozen() && slot.frozen_residency.is_none();
    slot.poll_clock.set(PerfPollClock::Polled {
        last_clock_bits: clock.to_bits(), last_drawn_seq: slot.drawn_seq.get(),
    });
    let changed = slot.apply_outcome(outcome, tx);
    slot.sync_plugin_live(changed);
    if need_res_after && let Some(snap) = residency::window_snapshot(app) {
        app.kernel.slots.get_or_default(&PERF).frozen_residency = Some(snap);
    }
    changed || toast_changed
}

/// Returns the lazy passive `El::shape_with_rev` live bar chart source for third-party
/// `ui.perfChart` plugins (`Histogram`, `Alloc`, `TapeH`, `TapeV` on live non-seeded windows).
pub(crate) fn live_chart_source(app: &App, kind: PerfChartKind) -> Option<Rc<PluginLiveChart>> {
    if !kind.is_live_bar() {
        return None;
    }
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if slot.mode == PanelMode::Seeded || slot.state.is_frozen() {
        return None;
    }
    let mut cell = slot.plugin_live.try_borrow_mut().ok()?;
    let seq = slot.drawn_seq.get();
    let live =
        cell.get_or_insert_with(|| Rc::new(PluginLiveChart::new(&slot.state, seq, slot.budget_ms)));
    live.sync(&slot.state, seq, false);
    Some(Rc::clone(live))
}

/// Borrows this window's raw `WindowSnapshot` and shared launch origin on live (non-seeded)
/// windows so `Diagnostics.Perf()` projects raw `exclusiveMs`, `uiAllocRequests`, and breach stages.
fn with_live_snapshot<R>(
    app: &App,
    f: impl FnOnce(&rune_perf_monitor::WindowSnapshot<'_>, Instant) -> R,
) -> Option<R> {
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if slot.mode == PanelMode::Seeded {
        return None;
    }
    slot.state.with_window_snapshot(rune::time::now(), f)
}

/// Returns this window's immutable published snapshot without starting collection or sampling OS.
pub fn snapshot_for_window(app: &App) -> Rc<PerfSnapshot> {
    if let Some(slot) = app.kernel.slots.try_untracked(&PERF)
        && let Some(panel) = slot.state.snapshot()
    {
        let observed = slot.mode == PanelMode::Seeded
            || (slot.state.is_visible() && !slot.state.is_frozen());
        return Rc::new(PerfSnapshot::from_panel(panel, observed, slot.current_allocator()));
    }
    Rc::new(PerfSnapshot::empty())
}

/// Snapshot publication revision for `Diagnostics.Perf()` / `Diagnostics.PerfSummary()`.
pub fn pub_version(app: &App) -> u64 {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return 0;
    };
    let rev = slot.state.pub_rev();
    if slot.mode == PanelMode::Seeded { rev.max(1) } else { rev }
}

/// Per-window dependency revision read by `Dep::Perf`.
pub fn dep_version(app: &App) -> u64 {
    pub_version(app)
}

/// Returns the deterministic headless `--snap` view override, or `Data::Nil` during live runs
/// (retained for `Diagnostics.Get("perf.seed")` compatibility).
pub fn seed_view_data(app: &App) -> Data {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF).filter(|s| s.mode == PanelMode::Seeded)
    else {
        return Data::Nil;
    };
    let layout = slot.state.layout();
    let edge = if layout.is_right() { "right" } else { "bottom" };
    crate::plugin_host::services::map([
        ("edge", Data::String(edge.to_owned())),
        ("compact", Data::Bool(layout.is_compact())),
        ("stageMode", Data::String(slot.state.stage_mode().as_str().to_owned())),
    ])
}

/// Installs a deterministic frozen [`PanelSnapshot`] and layout (used strictly by `--snap` scenes).
pub(crate) fn install_seeded(
    app: &mut App,
    snap: PanelSnapshot,
    layout: PerfLayout,
    stage_mode: StageMode,
) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.mode = PanelMode::Seeded;
    slot.frozen_allocator = None;
    slot.frozen_residency = None;
    slot.cache_baseline = CacheBaseline::Unset;
    slot.poll_clock.set(PerfPollClock::Unpolled);
    slot.state.set_layout(layout);
    slot.state.set_stage_mode(stage_mode);
    process::with_feed(|shared| {
        slot.state.install_seeded(Rc::new(snap));
        slot.state.set_export_recording(false);
        shared.sync_lease_state();
    });
    *slot.plugin_live.borrow_mut() = None;
    slot.cached_spans.borrow_mut().clear();
    slot.cached_residency.borrow_mut().clear();
}
