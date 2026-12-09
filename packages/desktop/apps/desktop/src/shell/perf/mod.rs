//! Per-window live performance monitor glue over `rune-perf-monitor`.
//!
//! Zero duplicated histogram, stage-unwind, cache, or OS memory math: every statistic comes
//! directly from [`rune_perf_monitor::WindowMonitor`] and the shared [`process`] sampler.
//!
//! - Stored per-window in [`PERF`] (`opencode_kernel::StateSlots`), never in a thread-local
//!   singleton, so multi-window freeze/clear/input stay completely isolated.
//! - Managed by explicit state machines: [`PerfState`] (`IdleTimer`, `PendingImageDecode`),
//!   [`live_ring::CeilState`], and [`SelfDraw`].
//! - Live bar charts (`histogram`, `alloc`, `tapeH`, `tapeV`) update every accepted `Drawn` frame
//!   via `El::shape_with_rev` keyed on a per-window passive `drawn_gen` cell backed by an
//!   L1D-resident [`live_ring::LiveBarRing`].
//! - JS scalar publication is capped at `<= 1 Hz` (`1000 ms`; `250 ms` during initial warmup
//!   before the first frame and OS memory sample) with a single keyed trailing-flush / idle-settle
//!   wake (`PERF_WAKE_KEY`) so `App::on_rest` runs undisturbed at 10 s. User actions, trigger
//!   auto-freeze, and upward `CeilState` step-ups flush immediately.

// Keep unsafe denied across `shell::perf`; only `process::native::mimalloc_stats::sample` opts in
// with `#[allow(unsafe_code)]` for version- and size-checked `mi_stats_get` on macOS/Linux builds.
#![deny(unsafe_code)]

pub mod charts;
pub mod export;
mod live_ring;
pub mod process;
pub mod scenes;
pub mod snapshot;
pub mod spans;
mod state;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kernel::Slot;
use opencode_plugin_spec::PerfChartKind;
use rune::time::Instant;
use rune::{FrameGate, FrameObservation, FrameOutcome, Shape, Tx, WakeKey, Waker};
use rune_perf_monitor::{
    CacheCounts, Capture, Control, HostSpanHandle, MonitorConfig, Quantile, WindowMonitor,
};
use rune_psychoscript::Data;

pub use self::export::start_export;
use self::live_ring::{CeilEvent, CeilState, LiveBar, LiveBarRing, base_ceil_for_budget, step_ceil};
use self::process::ProcessLease;
use self::snapshot::{PerfActivity, PerfProcess, PerfSnapshot, dur_ms, project_window_summary};
use self::state::{
    CaptureLease, Effect, Event, PendingImageDecode, PerfState, PublishedView, step,
};
use crate::App;

/// Which global window slot (if any) currently displays the live bundled `perf` monitor in this
/// window, committed once per view after resolving both `window.bottom` and `window.right`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlotDisplay {
    #[default]
    Hidden,
    Bottom,
    Right,
}

impl SlotDisplay {
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }
}

/// Deterministic edge selection for headless `--snap` scenes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeedEdge {
    Bottom,
    Right,
}

/// Deterministic stage breakdown mode for headless `--snap` scenes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeedStageMode {
    Avg,
    Spike,
}

/// Headless `--snap` display override installed strictly by `scenes.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SeedView {
    pub edge: SeedEdge,
    pub compact: bool,
    pub stage_mode: SeedStageMode,
}

/// Per-window slot holding this window's isolated performance monitor state.
pub static PERF: Slot<WindowPerf> = Slot::new();

/// Per-window keyed wake slot shared by `TrailingFlush` and `IdleSettle` so re-arming replaces
/// the prior deadline in place and hiding/freezing/idling cancels without orphaned wakes.
const PERF_WAKE_KEY: WakeKey = WakeKey::new(0x7065_7266_5f77_616b);

fn build_default_monitor(config: MonitorConfig) -> WindowMonitor {
    match WindowMonitor::new(config) {
        Ok(monitor) => monitor,
        Err(err) => {
            #[allow(clippy::unreachable)]
            {
                unreachable!("MonitorConfig::default() must always be valid: {err:?}");
            }
        }
    }
}

/// Filter preventing an unprompted repaint caused solely by `perf`'s own trailing flush, idle
/// settle, 1 Hz memory refresh, or SVG decode completion from bumping `raw_gen` into a loop.
/// Consumed strictly on `FrameOutcome::Drawn`; bypassed when `input_to_frame` or `just_froze`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SelfDraw {
    #[default]
    Normal,
    IgnoreNextUnprompted,
}

/// Deferred keyed-wake cancellation when `Hide` / `Close` / `Rest` runs without a `&mut Tx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WakeSlot { #[default] Synced, CancelPending }

/// Shared UI-thread handle connecting a window's `.on_frame_observation_when` closure directly
/// to that exact window's [`WindowPerf`] slot and passive `El::shape_with_rev` bar charts.
#[derive(Clone)]
pub struct WindowHandle {
    core: Rc<RefCell<MonitorCore>>,
    /// Monotonically increasing live bar revision (never reset; bumped on accepted `Drawn` and `Clear`).
    drawn_gen: Rc<Cell<u64>>,
    spans: HostSpanHandle,
}

/// Passive `El::shape_with_rev` binding returned to `plugin_host::native::perf` for live charts.
pub(crate) enum LiveChartSource {
    /// Frame-synced bar charts (`Histogram`, `Alloc`, `TapeH`, `TapeV`) over `LiveBarRing`.
    Bar { drawn_gen: Rc<Cell<u64>>, handle: WindowHandle, budget_ms: f32 },
    /// Published-snapshot charts (`StageRing`, `MemorySpark`, `MemorySparkMini`).
    Snap { rev: Rc<Cell<u64>>, snap: Rc<RefCell<Option<Rc<PerfSnapshot>>>> },
}

#[inline]
fn bump_cell(c: &Cell<u64>) { c.set(c.get().wrapping_add(1)); }

#[derive(Default)]
struct PublishedChartCell {
    snap: Rc<RefCell<Option<Rc<PerfSnapshot>>>>,
    stage_gen: Rc<Cell<u64>>,
    mem_gen: Rc<Cell<u64>>,
}

impl PublishedChartCell {
    fn update(&self, next: &Rc<PerfSnapshot>) {
        let Ok(mut slot) = self.snap.try_borrow_mut() else { return };
        // Always bump `stage_gen`: self-draw publishes can shift `mean_stages`/`worst` without bumping `win_rev`.
        bump_cell(&self.stage_gen);
        if slot.as_ref().is_none_or(|p| p.process.revision != next.process.revision) { bump_cell(&self.mem_gen); }
        *slot = Some(Rc::clone(next));
    }
    fn clear(&self) {
        if let Ok(mut slot) = self.snap.try_borrow_mut() { *slot = None; }
        bump_cell(&self.stage_gen);
        bump_cell(&self.mem_gen);
    }
}

struct MonitorCore {
    config: MonitorConfig,
    monitor: WindowMonitor,
    live_ring: LiveBarRing,
    ceil_state: CeilState,
    raw_gen: u64,
    self_draw: SelfDraw,
    waker: Option<Waker>,
}

impl WindowHandle {
    pub fn new() -> Self {
        let config = MonitorConfig::default();
        let budget_ms = dur_ms(config.work_budget) as f32;
        let monitor = build_default_monitor(config).with_host_span_table(spans::table());
        let spans = monitor.host_spans();
        Self {
            core: Rc::new(RefCell::new(MonitorCore {
                config,
                monitor,
                live_ring: LiveBarRing::new(),
                ceil_state: CeilState::new(budget_ms),
                raw_gen: 0,
                self_draw: SelfDraw::Normal,
                waker: None,
            })),
            drawn_gen: Rc::new(Cell::new(0)),
            spans,
        }
    }

    pub fn gate(&self) -> FrameGate {
        self.core.borrow().monitor.gate()
    }

    #[inline]
    fn bump_drawn_gen(&self) {
        self.drawn_gen.set(self.drawn_gen.get().wrapping_add(1));
    }

    /// Invoked from Rune's `.on_frame_observation_when` callback on the UI thread.
    /// Zero allocations, zero JS/JSON, zero redraw requests.
    pub fn observe(&self, event: FrameObservation<'_>) {
        let Ok(mut core) = self.core.try_borrow_mut() else {
            return;
        };
        let FrameObservation::Encoded(enc) = event else {
            core.monitor.observe(event);
            return;
        };
        let has_input = enc.input_to_frame().is_some();
        let is_drawn = enc.outcome() == FrameOutcome::Drawn;
        let at = enc.at();
        let was_frozen = core.monitor.snapshot(at).capture() == Capture::Frozen;
        let prev_ceil = core.ceil_state.rung_ms();

        // Always feed `WindowMonitor` so `AttemptReducer` and `HostSpanHandle` drain cleanly.
        core.monitor.observe(event);

        // Keep `LiveBarRing` 1:1 with `WindowMonitor` on every accepted `Drawn` frame (including
        // self-draws and the triggering breach on `ArmedTrigger -> Frozen`). `drawn_gen` is passive.
        if is_drawn && !was_frozen {
            if let Some(sample) = core.monitor.latest_frame().copied() {
                core.live_ring.push(LiveBar::from_sample(&sample));
                let budget_ms = dur_ms(core.config.work_budget) as f32;
                let latest_p995 = core.monitor.snapshot(at).latency().quantile(Quantile::P995).map(|b| dur_ms(b.lower) as f32);
                let raw_rung = core.live_ring.raw_ceil_rung(budget_ms, latest_p995);
                step_ceil(&mut core.ceil_state, CeilEvent::Sample { raw_rung, now: at });
                self.bump_drawn_gen();
            }
        } else if was_frozen {
            step_ceil(&mut core.ceil_state, CeilEvent::Frozen);
        }

        let just_froze = !was_frozen && core.monitor.snapshot(at).capture() == Capture::Frozen;
        let ceil_stepped_up = core.ceil_state.rung_ms() > prev_ceil;
        if core.self_draw == SelfDraw::IgnoreNextUnprompted {
            if is_drawn {
                core.self_draw = SelfDraw::Normal;
                if !has_input && !just_froze { return; }
            } else if !has_input {
                return;
            }
        }

        core.raw_gen = core.raw_gen.wrapping_add(1);
        let wake = (just_froze || ceil_stepped_up).then(|| core.waker.clone()).flatten();
        drop(core);
        if let Some(wake) = wake { wake(); }
    }

    /// Paints a live frame chart into Rune's recycled [`Shape`] buffer. On an unexpected
    /// re-entrant borrow (`try_borrow` fails), returns the empty cleared buffer without panicking.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_live_chart(
        &self,
        kind: PerfChartKind,
        budget_ms: f32,
        dark: bool,
        sz: [f32; 2],
        scale: f32,
        opts: &charts::ChartOpts,
        shape: Shape,
    ) -> Shape {
        let Ok(core) = self.core.try_borrow() else {
            return shape;
        };
        charts::build_live_shape(kind, &core.live_ring, budget_ms, core.ceil_state.rung_ms(), dark, sz, scale, opts, shape)
    }
}

impl Default for WindowHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns the passive `El::shape_with_rev` source for live (non-`Seeded`) charts so neither
/// frame-synced bar charts nor 1 Hz snapshot charts subscribe to `Dep::Perf` or remount on ticks.
pub(crate) fn live_chart_source(app: &App, kind: PerfChartKind) -> Option<LiveChartSource> {
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if matches!(slot.state, PerfState::Seeded { .. }) { return None; }
    match kind {
        PerfChartKind::Histogram | PerfChartKind::Alloc | PerfChartKind::TapeH | PerfChartKind::TapeV => {
            let budget_ms = dur_ms(slot.handle.core.try_borrow().ok()?.config.work_budget) as f32;
            Some(LiveChartSource::Bar { drawn_gen: Rc::clone(&slot.handle.drawn_gen), handle: slot.handle.clone(), budget_ms })
        }
        PerfChartKind::StageRing | PerfChartKind::MemorySpark | PerfChartKind::MemorySparkMini => {
            if slot.published.snap.try_borrow().ok()?.is_none() {
                slot.published.update(&snapshot_for_window(app));
            }
            let rev = if kind == PerfChartKind::StageRing { &slot.published.stage_gen } else { &slot.published.mem_gen };
            Some(LiveChartSource::Snap { rev: Rc::clone(rev), snap: Rc::clone(&slot.published.snap) })
        }
    }
}

/// Per-window performance monitor state kept inside [`PERF`] (`opencode_kernel::StateSlots`).
#[derive(Default)]
pub struct WindowPerf {
    handle: WindowHandle,
    state: PerfState,
    /// Which global edge slot this window has open (retained across minimize/hide so Home rest
    /// preserves the user's open monitor state while sampling and `ProcessLease` remain paused).
    slot_open: Cell<SlotDisplay>,
    /// Last measured logical window viewport in points (used strictly for `ExportMeta`).
    viewport: Cell<[u32; 2]>,
    /// Explicit per-window in-flight export job gate (`Idle | Saving`).
    export_gate: export::ExportGate,
    /// Owned strictly by the effect executor in lockstep with `CaptureLease::Live`.
    lease: Option<ProcessLease>,
    /// Consumed by the next [`poll`] when `lifecycle::poll` settled exclusively `perf` images.
    pending_image: Cell<PendingImageDecode>,
    /// Deferred `tx.cancel_wake(PERF_WAKE_KEY)` for transitions outside `poll`.
    wake_slot: Cell<WakeSlot>,
    /// Monotonic per-window counter bumped when exclusively `perf` SVG images finish decoding so
    /// `Dep::Perf` refreshes `perf`'s active window slot without touching `app.plugins`.
    img_rev: Cell<u64>,
    /// Non-`None` strictly inside deterministic headless `--snap` scenes.
    seed_view: Option<SeedView>,
    /// Shared latest published snapshot cell for passive `stageRing` / `memorySpark*` charts.
    published: PublishedChartCell,
}

struct PublishReq {
    next_win_rev: u64,
    has_new_win: bool,
    settle_due: bool,
    only_settle: bool,
    self_only_draw: bool,
}

impl WindowPerf {
    fn execute_effects(
        &mut self,
        effects: Vec<Effect>,
        now: Instant,
        mut tx: Option<&mut Tx>,
    ) -> Option<PublishReq> {
        let mut publish_req = None;
        for eff in effects {
            match eff {
                Effect::SetGateVisible(v) => {
                    let mut core = self.handle.core.borrow_mut();
                    core.monitor.set_visible(v);
                    core.monitor.set_export_recording(v);
                }
                Effect::AcquireLease => {
                    if self.lease.is_none() {
                        self.lease = Some(process::subscribe());
                    }
                }
                Effect::DropLease => self.lease = None,
                Effect::FeedCache { hits, misses } => {
                    self.handle.core.borrow_mut().monitor.record_cache(0, CacheCounts::new(hits, misses));
                }
                Effect::NoteRest => process::note_rest(self.lease.as_ref(), now),
                Effect::SuppressNextSelfDraw => {
                    self.handle.core.borrow_mut().self_draw = SelfDraw::IgnoreNextUnprompted;
                }
                Effect::WakeAt(due) => if let Some(tx) = tx.as_deref_mut() {
                    self.wake_slot.set(WakeSlot::Synced);
                    tx.wake_at_key(PERF_WAKE_KEY, due);
                },
                Effect::CancelWake => match tx.as_deref_mut() {
                    Some(tx) => { self.wake_slot.set(WakeSlot::Synced); tx.cancel_wake(PERF_WAKE_KEY); }
                    None => self.wake_slot.set(WakeSlot::CancelPending),
                },
                Effect::Publish { next_win_rev, has_new_win, settle_due, only_settle, self_only_draw } => {
                    publish_req = Some(PublishReq { next_win_rev, has_new_win, settle_due, only_settle, self_only_draw });
                }
            }
        }
        publish_req
    }

    fn project_unseeded(&self, win_rev: u64, allow_observed: bool, process: PerfProcess) -> Rc<PerfSnapshot> {
        let core = self.handle.core.borrow();
        let snap = core.monitor.snapshot(rune::time::now());
        let observed = allow_observed && snap.capture() != Capture::Frozen;
        let window = project_window_summary(&snap, win_rev, observed, core.config.minimum_samples, process::launch_origin(), Some(core.ceil_state.rung_ms()));
        Rc::new(PerfSnapshot { window, process })
    }
}

/// Installs `handle` into `app`'s [`PERF`] slot during window initialization so the window's
/// `on_frame_observation_when` closure and `Diagnostics.Perf*` services share one `WindowMonitor`.
pub fn install(app: &mut App, handle: WindowHandle) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.handle = handle;
}

fn pause_capture(slot: &mut WindowPerf) {
    let now = rune::time::now();
    // If an armed trigger auto-froze on `Encoded` before the next displayed poll, snapshot
    // shared `ProcessHistory` before `Effect::DropLease` clears it on last-lease drop.
    let auto_froze = matches!(
        slot.state,
        PerfState::Visible { capture_lease: CaptureLease::Live, .. }
    ) && slot.handle.core.borrow().monitor.snapshot(now).capture() == Capture::Frozen;
    let fallback_history = if auto_froze { process::clone_history() } else { None };
    let fx = step(&mut slot.state, Event::Hide { fallback_history });
    slot.pending_image.set(PendingImageDecode::None);
    slot.handle.core.borrow_mut().self_draw = SelfDraw::Normal;
    let _ = slot.execute_effects(fx, now, None);
}

/// Returns a cloned [`HostSpanHandle`] strictly when this window's `FrameGate` is enabled.
///
/// Closed fast path: `try_untracked` + 1 relaxed atomic load, zero `RefCell` borrows, zero
/// clock reads, zero allocations, and zero `Tracked` touches.
#[inline]
pub fn active_span_handle(app: &App) -> Option<HostSpanHandle> {
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    slot.handle.spans.is_enabled().then(|| slot.handle.spans.clone())
}

/// Immediately drops `ProcessLease`, sets `FrameGate = false`, and pauses export recording
/// (preserving the ring while `Capture::Frozen`) when the window hides or minimizes, **without**
/// clearing `slot_open` so an open monitor survives a 10 s Home `App::on_rest` while minimized.
pub fn on_visibility_hidden(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return;
    }
    pause_capture(slot);
}

/// Immediately clears `slot_open`, drops `ProcessLease`, releases the export ring and span
/// scratch, and sets `FrameGate = false` when the window closes or when the bundled `perf` plugin
/// leaves `Running`.
pub fn on_close(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return;
    }
    slot.slot_open.set(SlotDisplay::Hidden);
    slot.published.clear();
    let fx = step(&mut slot.state, Event::Close);
    slot.pending_image.set(PendingImageDecode::None);
    slot.handle.core.borrow_mut().self_draw = SelfDraw::Normal;
    let _ = slot.execute_effects(fx, rune::time::now(), None);
    let mut core = slot.handle.core.borrow_mut();
    core.waker = None;
    core.monitor.release_export_ring();
}

/// Commits this window's resolved [`SlotDisplay`] after rendering both `window.bottom` and
/// `window.right` (or `SlotDisplay::Hidden` on fixture stages). Nudges `app.waker` strictly on
/// `Hidden <-> Bottom|Right` visibility transitions so [`poll`] flips `FrameGate` and acquires or
/// drops `ProcessLease` immediately even on an idle Home or Settings screen.
pub fn note_slot_display(app: &App, next: SlotDisplay, viewport: Option<[f32; 2]>) {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return;
    };
    if let Some([w, h]) = viewport
        && w.is_finite()
        && h.is_finite()
        && w > 0.0
        && h > 0.0
    {
        slot.viewport.set([w.round() as u32, h.round() as u32]);
    }
    let prev = slot.slot_open.replace(next);
    if prev.is_visible() != next.is_visible() {
        if let Ok(mut core) = slot.handle.core.try_borrow_mut() {
            core.waker = next.is_visible().then(|| (*app.waker).clone()).flatten();
        }
        if let Some(wake) = &*app.waker { wake(); }
    }
}

/// Notes that `plugin_host::runtime::lifecycle::poll` changed solely because `perf`'s own SVG
/// image finished decoding. Uses `try_untracked` so neither `app.plugins` nor `PERF` invalidates
/// unrelated shell regions; `img_rev` routes the refresh strictly to `Dep::Perf`.
pub fn note_self_image_decode(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return;
    };
    slot.pending_image.set(PendingImageDecode::SelfOnly);
    slot.img_rev.set(slot.img_rev.get().wrapping_add(1));
}

/// Returns whether the bundled `perf` monitor is currently toggled open in `app`'s window,
/// even while the window is minimized/hidden (used by `dormant::busy`).
pub fn is_slot_open(app: &App) -> bool {
    if app.fixture_run.stage.is_some() || !app.plugins.is_builtin_plugin("perf") {
        return false;
    }
    app.kernel
        .slots
        .try_untracked(&PERF)
        .is_some_and(|slot| slot.slot_open.get().is_visible())
}

/// Returns whether the live bundled `perf` monitor is actively displayed in a visible global
/// window slot (`window.bottom` or `window.right`) of `app`'s window.
pub fn is_slot_displayed(app: &App) -> bool {
    crate::plugin_host::services::app_meta::window_visible(app) && is_slot_open(app)
}

/// Applies a validated `Diagnostics.PerfControl` command to `app`'s window monitor only.
/// Never starts a hidden sampler, resets process history, or touches another window.
pub fn apply_control(app: &mut App, control: Control) {
    let now = rune::time::now();
    let hits = app.plugins.hits.get();
    let renders = app.plugins.renders.get();
    let slot = app.kernel.slots.get_or_default(&PERF);
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return;
    }
    let capture_after = {
        let mut core = slot.handle.core.borrow_mut();
        if matches!(control, Control::Arm) && core.waker.is_none() { core.waker = (*app.waker).clone(); }
        core.monitor.control(control, now);
        if matches!(control, Control::Clear) {
            core.live_ring.clear();
            let base_ceil = base_ceil_for_budget(dur_ms(core.config.work_budget) as f32);
            step_ceil(&mut core.ceil_state, CeilEvent::Clear { base_ceil });
            slot.handle.bump_drawn_gen();
        }
        core.monitor.snapshot(now).capture()
    };
    let entering_frozen = capture_after == Capture::Frozen
        && matches!(
            slot.state,
            PerfState::Visible { capture_lease: CaptureLease::Live, .. }
        );
    let fallback_process = entering_frozen.then(process::snapshot);
    let fallback_history = if entering_frozen { process::clone_history() } else { None };
    let fx = step(
        &mut slot.state,
        Event::ControlApplied {
            capture_after,
            reset_cache_baseline: matches!(control, Control::Clear | Control::Resume | Control::Arm),
            hits,
            renders,
            fallback_process,
            fallback_history,
        },
    );
    let _ = slot.execute_effects(fx, now, None);
}

/// Called from `shell/memory_reclaim::rest_all` (`App::on_rest`).
/// Marks lifecycle rest on this window's monitor and brackets an async post-rest OS memory read
/// only if this window currently holds a [`ProcessLease`]. Never requests a frame.
pub fn on_rest(app: &mut App) {
    let now = rune::time::now();
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return;
    }
    slot.handle.core.borrow_mut().monitor.rest(now);
    let fx = step(&mut slot.state, Event::Rest);
    let _ = slot.execute_effects(fx, now, None);
}

struct PollInputs {
    pending_image: PendingImageDecode,
    now: Instant,
    capture: Capture,
    raw_gen: u64,
    ceil_ms: f32,
    proc_rev: u64,
}

fn sample_poll_inputs(slot: &WindowPerf, app_changed: bool) -> PollInputs {
    let pending_image = slot.pending_image.replace(PendingImageDecode::None);
    let now = rune::time::now();
    let (capture, raw_gen, ceil_ms) = {
        let mut core = slot.handle.core.borrow_mut();
        if app_changed && pending_image == PendingImageDecode::None {
            core.self_draw = SelfDraw::Normal;
        }
        (core.monitor.snapshot(now).capture(), core.raw_gen, core.ceil_state.rung_ms())
    };
    let proc_rev = slot
        .lease
        .as_ref()
        .map_or(u64::MAX, |lease| process::poll_sample(lease, now));
    PollInputs { pending_image, now, capture, raw_gen, ceil_ms, proc_rev }
}

/// Piggybacked per-window poll (`tick::poll`): reconciles true displayed visibility, feeds plugin
/// surface cache hit/miss deltas into slot 0, polls shared process memory at `<= 1 Hz`, and
/// publishes immutable snapshots at `<= 1 Hz` (`250 ms` warmup, immediately on controls, trigger
/// freeze, or upward ceiling step-up) via a single keyed wake (`PERF_WAKE_KEY`).
pub fn poll(app: &mut App, app_changed: bool, tx: &mut Tx) -> bool {
    let clock = *app.clock;
    let hits = app.plugins.hits.get();
    let renders = app.plugins.renders.get();
    let displayed = is_slot_displayed(app);

    let pre = if let Some(slot) = app.kernel.slots.try_untracked(&PERF) {
        if slot.wake_slot.replace(WakeSlot::Synced) == WakeSlot::CancelPending { tx.cancel_wake(PERF_WAKE_KEY); }
        if matches!(slot.state, PerfState::Seeded { .. })
            || (!displayed && matches!(slot.state, PerfState::Hidden { .. }))
        {
            slot.pending_image.set(PendingImageDecode::None);
            return false;
        }
        let sampled = sample_poll_inputs(slot, app_changed);
        if !slot.state.needs_poll_step(displayed, clock, sampled.now, sampled.capture, sampled.raw_gen, sampled.ceil_ms, sampled.proc_rev) {
            if sampled.pending_image == PendingImageDecode::SelfOnly {
                slot.handle.core.borrow_mut().self_draw = SelfDraw::IgnoreNextUnprompted;
            }
            return false;
        }
        Some(sampled)
    } else if !displayed {
        return false;
    } else {
        None
    };

    let slot = app.kernel.slots.get_or_default(&PERF);
    if matches!(slot.state, PerfState::Seeded { .. }) {
        slot.pending_image.set(PendingImageDecode::None);
        return false;
    }
    let PollInputs { pending_image, now, capture, raw_gen, ceil_ms, proc_rev } =
        pre.unwrap_or_else(|| sample_poll_inputs(slot, app_changed));
    let already_frozen = matches!(
        slot.state,
        PerfState::Visible { capture_lease: CaptureLease::Frozen { .. }, .. }
            | PerfState::Hidden { retained_history: Some(_), .. }
    );
    let capture_freeze_proc = capture == Capture::Frozen
        && !already_frozen
        && (displayed
            || matches!(
                slot.state,
                PerfState::Visible { capture_lease: CaptureLease::Live, .. }
            ));
    let fallback_process = capture_freeze_proc.then(process::snapshot);
    let fallback_history = if capture_freeze_proc { process::clone_history() } else { None };

    let fx = step(
        &mut slot.state,
        Event::Poll {
            displayed,
            app_changed,
            pending_image,
            clock,
            now,
            capture,
            raw_gen,
            ceil_ms,
            proc_rev,
            hits,
            renders,
            fallback_process,
            fallback_history,
        },
    );

    let Some(PublishReq { next_win_rev, has_new_win, settle_due, only_settle, self_only_draw }) =
        slot.execute_effects(fx, now, Some(tx))
    else {
        return false;
    };

    if let Some(lease) = slot.lease.as_ref() { let _ = process::poll_sample(lease, now); }
    if only_settle
        && let PerfState::Visible { published: PublishedView::Ready { snapshot: prev, .. }, .. } = &slot.state
        && prev.window.activity == PerfActivity::from(slot.handle.core.borrow().monitor.snapshot(now).activity())
    {
        let settle_fx = step(&mut slot.state, Event::SettleNoChange);
        let _ = slot.execute_effects(settle_fx, now, Some(tx));
        if pending_image == PendingImageDecode::SelfOnly { slot.handle.core.borrow_mut().self_draw = SelfDraw::IgnoreNextUnprompted; }
        return false;
    }
    let process_view = match &slot.state {
        PerfState::Visible { capture_lease: CaptureLease::Frozen { retained_process, .. }, .. } => retained_process.clone(),
        PerfState::Visible { published: PublishedView::Ready { snapshot: prev, .. }, .. } => {
            process::snapshot_if_changed(prev.process.revision).unwrap_or_else(|| prev.process.clone())
        }
        _ => process::snapshot(),
    };
    let win_view = {
        let core = slot.handle.core.borrow();
        let snap = core.monitor.snapshot(now);
        let observed = snap.capture() != Capture::Frozen;
        project_window_summary(&snap, next_win_rev, observed, core.config.minimum_samples, process::launch_origin(), Some(core.ceil_state.rung_ms()))
    };
    let snapshot = Rc::new(PerfSnapshot { window: win_view, process: process_view });
    slot.published.update(&snapshot);
    let post_fx = step(&mut slot.state, Event::Published {
        snapshot, now, clock, raw_gen, win_rev: next_win_rev, has_new_win, settle_due, self_only_draw,
    });
    let _ = slot.execute_effects(post_fx, now, Some(tx));
    true
}

pub(super) fn with_live_snapshot<R>(app: &App, f: impl FnOnce(&rune_perf_monitor::WindowSnapshot<'_>, Instant) -> R) -> Option<R> {
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if matches!(slot.state, PerfState::Seeded { .. }) { return None; }
    Some(f(&slot.handle.core.try_borrow().ok()?.monitor.snapshot(rune::time::now()), process::launch_origin()))
}

/// Returns this window's immutable published snapshot without starting collection or sampling OS.
pub fn snapshot_for_window(app: &App) -> Rc<PerfSnapshot> {
    if let Some(slot) = app.kernel.slots.try_untracked(&PERF) {
        match &slot.state {
            PerfState::Seeded { snapshot, .. } => return Rc::clone(snapshot),
            PerfState::Visible { published: PublishedView::Ready { snapshot, .. }, .. } => {
                return Rc::clone(snapshot);
            }
            PerfState::Hidden { retained: Some(snapshot), .. } => {
                return Rc::clone(snapshot);
            }
            PerfState::Visible { capture_lease, counters, .. } => {
                let proc_view = match capture_lease {
                    CaptureLease::Frozen { retained_process, .. } => retained_process.clone(),
                    CaptureLease::Live => PerfProcess::empty(),
                };
                return slot.project_unseeded(counters.win_rev, true, proc_view);
            }
            PerfState::Hidden { retained: None, counters, .. } => {
                return slot.project_unseeded(counters.win_rev, false, PerfProcess::empty());
            }
        }
    }
    let cfg = MonitorConfig::default();
    Rc::new(PerfSnapshot::empty(cfg.work_budget, cfg.minimum_samples))
}

#[inline]
fn combine_rev(pub_rev: u64, img_rev: u64) -> u64 {
    if img_rev == 0 { pub_rev } else { pub_rev ^ img_rev.rotate_left(32) }
}

/// Snapshot publication revision only (excludes self-image decode completions).
pub fn pub_version(app: &App) -> u64 {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else { return 0 };
    match &slot.state {
        PerfState::Seeded { pub_rev, .. } => (*pub_rev).max(1),
        PerfState::Hidden { counters, .. } | PerfState::Visible { counters, .. } => counters.pub_rev,
    }
}

/// Per-window dependency revision read by `Dep::Perf`.
pub fn dep_version(app: &App) -> u64 {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else { return 0 };
    let img_rev = slot.img_rev.get();
    match &slot.state {
        PerfState::Seeded { pub_rev, .. } => combine_rev((*pub_rev).max(1), img_rev).max(1),
        PerfState::Hidden { counters, .. } | PerfState::Visible { counters, .. } => combine_rev(counters.pub_rev, img_rev),
    }
}

/// Returns the deterministic headless `--snap` view override, or `Data::Nil` during live runs.
pub fn seed_view_data(app: &App) -> Data {
    let Some(seed) = app.kernel.slots.try_untracked(&PERF).and_then(|s| s.seed_view) else { return Data::Nil };
    let edge = match seed.edge { SeedEdge::Bottom => "bottom", SeedEdge::Right => "right" };
    let stage_mode = match seed.stage_mode { SeedStageMode::Avg => "avg", SeedStageMode::Spike => "spike" };
    crate::plugin_host::services::map([
        ("edge", Data::String(edge.to_owned())),
        ("compact", Data::Bool(seed.compact)),
        ("stageMode", Data::String(stage_mode.to_owned())),
        ("rev", Data::Number(pub_version(app) as f64)),
    ])
}

/// Installs a deterministic frozen snapshot and slot view state (used strictly by `--snap` scenes).
pub(crate) fn install_seeded(app: &mut App, snap: PerfSnapshot, seed_view: SeedView) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.published.clear();
    slot.seed_view = Some(seed_view);
    slot.slot_open.set(match seed_view.edge {
        SeedEdge::Bottom => SlotDisplay::Bottom,
        SeedEdge::Right => SlotDisplay::Right,
    });
    let fx = step(&mut slot.state, Event::InstallSeeded(Rc::new(snap)));
    let _ = slot.execute_effects(fx, rune::time::now(), None);
}
