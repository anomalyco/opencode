//! Per-window live performance monitor glue over `rune-perf-monitor`.
//!
//! Zero duplicated histogram, stage-unwind, cache, or OS memory math: every statistic comes
//! directly from [`rune_perf_monitor::WindowMonitor`] and the shared [`process`] sampler.
//!
//! - Stored per-window in [`PERF`] (`opencode_kernel::StateSlots`), never in a thread-local
//!   singleton, so multi-window freeze/clear/input stay completely isolated.
//! - Managed by a single explicit [`PerfState`] state machine (`step(&mut PerfState, Event) -> Vec<Effect>`).
//! - Collection gates strictly on whether the built-in `perf` plugin returned a non-null element
//!   in this window's `window.bottom` or `window.right` slot inside a visible window without a
//!   fixture stage (works across Home, Draft, Automations, inline Settings, popped-out Settings,
//!   and Sessions, including narrow windows when explicitly toggled on).
//! - Publication is capped at `<= 4 Hz` (`250 ms`) piggybacked on already-running turns, with at
//!   most one non-rearming idle-settle wake so `App::on_rest` runs undisturbed at 10 s.
//! - Pure idle/rest activity transitions do NOT bump `window.revision`, so JS never regenerates
//!   or re-decodes SVGs when settling to rest/idle.

#![forbid(unsafe_code)]

pub mod process;
pub mod scenes;
pub mod snapshot;
mod state;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kernel::Slot;
use rune::time::Instant;
use rune::{FrameGate, FrameObservation, Tx};
use rune_perf_monitor::{CacheCounts, Capture, Control, MonitorConfig, WindowMonitor};
use rune_psychoscript::Data;

use crate::App;

use self::process::ProcessLease;
use self::snapshot::{PerfProcess, PerfSnapshot, project_window};
use self::state::{CaptureLease, Effect, Event, PerfState, PublishedView, step};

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

/// Filter preventing a repaint caused solely by `perf`'s own idle settle or SVG decode completion
/// from bumping `raw_gen` into an endless self-observation loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SelfDraw {
    #[default]
    Normal,
    IgnoreNextEncoded,
}

/// Shared UI-thread handle connecting a window's `.on_frame_observation_when` closure directly
/// to that exact window's [`WindowPerf`] slot.
#[derive(Clone)]
pub struct WindowHandle {
    core: Rc<RefCell<MonitorCore>>,
}

struct MonitorCore {
    config: MonitorConfig,
    monitor: WindowMonitor,
    raw_gen: u64,
    self_draw: SelfDraw,
}

impl WindowHandle {
    pub fn new() -> Self {
        let config = MonitorConfig::default();
        let monitor = build_default_monitor(config);
        Self {
            core: Rc::new(RefCell::new(MonitorCore {
                config,
                monitor,
                raw_gen: 0,
                self_draw: SelfDraw::Normal,
            })),
        }
    }

    pub fn gate(&self) -> FrameGate {
        self.core.borrow().monitor.gate()
    }

    /// Invoked from Rune's `.on_frame_observation_when` callback on the UI thread.
    /// Zero allocations, zero JS/JSON, zero redraw requests.
    pub fn observe(&self, event: FrameObservation<'_>) {
        let Ok(mut core) = self.core.try_borrow_mut() else {
            return;
        };
        let is_encoded = matches!(event, FrameObservation::Encoded(_));
        core.monitor.observe(event);
        if is_encoded {
            match core.self_draw {
                SelfDraw::Normal => {
                    core.raw_gen = core.raw_gen.wrapping_add(1);
                }
                SelfDraw::IgnoreNextEncoded => {
                    core.self_draw = SelfDraw::Normal;
                }
            }
        }
    }
}

impl Default for WindowHandle {
    fn default() -> Self {
        Self::new()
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
    /// Owned strictly by the effect executor in lockstep with `CaptureLease::Live`.
    lease: Option<ProcessLease>,
    /// Consumed by the next [`poll`] when `lifecycle::poll` settled exclusively `perf` SVG images.
    self_image_only: bool,
    /// Non-`None` strictly inside deterministic headless `--snap` scenes.
    seed_view: Option<SeedView>,
}

impl WindowPerf {
    fn execute_basic_effects(&mut self, effects: Vec<Effect>, now: Instant) {
        for eff in effects {
            match eff {
                Effect::SetGateVisible(v) => {
                    self.handle.core.borrow_mut().monitor.set_visible(v);
                }
                Effect::AcquireLease => {
                    if self.lease.is_none() {
                        self.lease = Some(process::subscribe());
                    }
                }
                Effect::DropLease => {
                    self.lease = None;
                }
                Effect::FeedCache { hits, misses } => {
                    self.handle
                        .core
                        .borrow_mut()
                        .monitor
                        .record_cache(0, CacheCounts::new(hits, misses));
                }
                Effect::NoteRest => {
                    process::note_rest(self.lease.as_ref(), now);
                }
                Effect::SuppressNextSelfDraw => {
                    self.handle.core.borrow_mut().self_draw = SelfDraw::IgnoreNextEncoded;
                }
                Effect::Publish { .. } | Effect::WakeAt(_) => {}
            }
        }
    }
}

/// Installs `handle` into `app`'s [`PERF`] slot during window initialization so the window's
/// `on_frame_observation_when` closure and `Diagnostics.Perf*` services share one `WindowMonitor`.
pub fn install(app: &mut App, handle: WindowHandle) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.handle = handle;
}

fn pause_capture(slot: &mut WindowPerf) {
    let fx = step(&mut slot.state, Event::Hide);
    slot.self_image_only = false;
    slot.handle.core.borrow_mut().self_draw = SelfDraw::Normal;
    slot.execute_basic_effects(fx, rune::time::now());
}

/// Immediately drops `ProcessLease` and sets `FrameGate = false` when the window hides or
/// minimizes (macOS `⌘W` hide, minimize), **without** clearing `slot_open` so an open monitor
/// survives a 10 s Home `App::on_rest` while minimized and resumes automatically on restore.
pub fn on_visibility_hidden(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return;
    }
    pause_capture(slot);
}

/// Immediately clears `slot_open`, drops `ProcessLease`, and sets `FrameGate = false` when the
/// window closes or when the bundled `perf` plugin stops, reloads, sleeps, disables, or errors.
pub fn on_close(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return;
    }
    slot.slot_open.set(SlotDisplay::Hidden);
    pause_capture(slot);
}

/// Commits this window's resolved [`SlotDisplay`] after rendering both `window.bottom` and
/// `window.right` (or `SlotDisplay::Hidden` on fixture stages). Nudges `app.waker` strictly on
/// `Hidden <-> Bottom|Right` visibility transitions so [`poll`] flips `FrameGate` and acquires or
/// drops `ProcessLease` immediately even on an idle Home or Settings screen. Edge flips
/// (`Bottom <-> Right`) remain continuously displayed so `ProcessHistory` stays intact.
pub fn note_slot_display(app: &App, next: SlotDisplay) {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return;
    };
    let prev = slot.slot_open.replace(next);
    if prev.is_visible() != next.is_visible()
        && let Some(wake) = &*app.waker
    {
        wake();
    }
}

/// Notes that `plugin_host::runtime::lifecycle::poll` changed solely because `perf`'s own SVG
/// image finished decoding.
pub fn note_self_image_decode(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    slot.self_image_only = true;
}

/// Returns whether the bundled `perf` monitor is currently toggled open in `app`'s window,
/// even while the window is minimized/hidden (used by `dormant::busy` so 10 s Home rest does not
/// put an open monitor's VM to sleep while minimized).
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
///
/// Remains `true` across window blur so a visible second window keeps updating, and across Home,
/// Draft, Automations, inline Settings, popped-out Settings, Sessions, and narrow windows once
/// toggled on. Stops immediately on hide/minimize/close, fixture stage, hide action, or plugin stop.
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
        core.monitor.control(control, now);
        core.monitor.snapshot(now).capture()
    };
    let fallback_process = (capture_after == Capture::Frozen).then(process::snapshot);
    let fx = step(
        &mut slot.state,
        Event::ControlApplied {
            capture_after,
            reset_cache_baseline: matches!(control, Control::Clear | Control::Resume | Control::Arm),
            hits,
            renders,
            fallback_process,
        },
    );
    slot.execute_basic_effects(fx, now);
}

/// Called from `shell/memory_reclaim::rest_all` (`App::on_rest`).
/// Marks lifecycle rest on this window's monitor and brackets an async post-rest OS memory read
/// only if this window currently holds a [`ProcessLease`]. Never calls `procwatch::usage()` on
/// the UI thread and never requests a frame.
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
    slot.execute_basic_effects(fx, now);
}

/// Piggybacked per-window poll (`tick::poll`): reconciles true displayed visibility, feeds plugin
/// surface cache hit/miss deltas into slot 0, polls shared process memory at `<= 1 Hz`, and
/// publishes immutable snapshots at `<= 4 Hz` with at most one non-rearming idle settle wake.
pub fn poll(app: &mut App, app_changed: bool, tx: &mut Tx) -> bool {
    let clock = *app.clock;
    let hits = app.plugins.hits.get();
    let renders = app.plugins.renders.get();
    let displayed = is_slot_displayed(app);

    // Fast zero-touch exit when never initialized and panel is not shown.
    if !displayed {
        let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
            return false;
        };
        if matches!(slot.state, PerfState::Hidden { .. } | PerfState::Seeded { .. }) {
            return false;
        }
    }

    let slot = app.kernel.slots.get_or_default(&PERF);
    if matches!(slot.state, PerfState::Seeded { .. }) {
        return false;
    }
    let self_image_only = std::mem::take(&mut slot.self_image_only);
    let now = rune::time::now();
    let (capture, raw_gen) = {
        let mut core = slot.handle.core.borrow_mut();
        if app_changed && !self_image_only {
            core.self_draw = SelfDraw::Normal;
        }
        (core.monitor.snapshot(now).capture(), core.raw_gen)
    };
    let proc_rev = slot
        .lease
        .as_ref()
        .map_or(u64::MAX, |lease| process::poll_sample(lease, now));
    let already_frozen = matches!(
        slot.state,
        PerfState::Visible { capture_lease: state::CaptureLease::Frozen { .. }, .. }
    );
    let fallback_process =
        (displayed && capture == Capture::Frozen && !already_frozen).then(process::snapshot);

    let fx = step(
        &mut slot.state,
        Event::Poll {
            displayed,
            app_changed,
            self_image_only,
            clock,
            now,
            capture,
            raw_gen,
            proc_rev,
            hits,
            renders,
            fallback_process,
        },
    );

    let mut publish_req = None;
    for eff in fx {
        match eff {
            Effect::SetGateVisible(v) => {
                slot.handle.core.borrow_mut().monitor.set_visible(v);
            }
            Effect::AcquireLease => {
                if slot.lease.is_none() {
                    slot.lease = Some(process::subscribe());
                }
            }
            Effect::DropLease => {
                slot.lease = None;
            }
            Effect::FeedCache { hits, misses } => {
                slot.handle
                    .core
                    .borrow_mut()
                    .monitor
                    .record_cache(0, CacheCounts::new(hits, misses));
            }
            Effect::NoteRest => {
                process::note_rest(slot.lease.as_ref(), now);
            }
            Effect::SuppressNextSelfDraw => {
                slot.handle.core.borrow_mut().self_draw = SelfDraw::IgnoreNextEncoded;
            }
            Effect::WakeAt(due) => {
                tx.wake_at(due);
            }
            Effect::Publish {
                next_win_rev,
                has_new_win,
                settle_due,
                only_settle,
                self_only_draw,
            } => {
                publish_req = Some((next_win_rev, has_new_win, settle_due, only_settle, self_only_draw));
            }
        }
    }

    let Some((next_win_rev, has_new_win, settle_due, only_settle, self_only_draw)) = publish_req
    else {
        return false;
    };

    // If a fresh lease was just acquired on open, kick off the initial off-thread sample request.
    if let Some(lease) = slot.lease.as_ref() {
        let _ = process::poll_sample(lease, now);
    }

    let process_view = match &slot.state {
        PerfState::Visible {
            capture_lease: CaptureLease::Frozen { retained_process },
            ..
        } => retained_process.clone(),
        _ => process::snapshot(),
    };
    let origin = process::launch_origin();
    let win_view = {
        let core = slot.handle.core.borrow();
        let snap = core.monitor.snapshot(now);
        let observed = snap.capture() != Capture::Frozen;
        project_window(&snap, next_win_rev, observed, core.config.minimum_samples, origin)
    };

    if only_settle
        && let PerfState::Visible { published: PublishedView::Ready { snapshot: prev, .. }, .. } =
            &slot.state
        && prev.window.activity == win_view.activity
    {
        let _ = step(&mut slot.state, Event::SettleNoChange);
        return false;
    }

    let snapshot = Rc::new(PerfSnapshot { window: win_view, process: process_view });
    let post_fx = step(
        &mut slot.state,
        Event::Published {
            snapshot,
            now,
            clock,
            raw_gen,
            win_rev: next_win_rev,
            has_new_win,
            settle_due,
            self_only_draw,
        },
    );
    for eff in post_fx {
        match eff {
            Effect::WakeAt(due) => tx.wake_at(due),
            Effect::SuppressNextSelfDraw => {
                slot.handle.core.borrow_mut().self_draw = SelfDraw::IgnoreNextEncoded;
            }
            _ => {}
        }
    }
    true
}

/// Returns this window's immutable published snapshot without starting collection or sampling OS.
/// A valid window with no samples returns an empty snapshot (never `None`).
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
                let now = rune::time::now();
                let core = slot.handle.core.borrow();
                let snap = core.monitor.snapshot(now);
                let observed = snap.capture() != Capture::Frozen;
                let win = project_window(
                    &snap,
                    counters.win_rev,
                    observed,
                    core.config.minimum_samples,
                    process::launch_origin(),
                );
                let proc_view = match capture_lease {
                    CaptureLease::Frozen { retained_process } => retained_process.clone(),
                    CaptureLease::Live => PerfProcess::empty(),
                };
                return Rc::new(PerfSnapshot { window: win, process: proc_view });
            }
            PerfState::Hidden { retained: None, counters } => {
                let now = rune::time::now();
                let core = slot.handle.core.borrow();
                let snap = core.monitor.snapshot(now);
                let win = project_window(
                    &snap,
                    counters.win_rev,
                    false,
                    core.config.minimum_samples,
                    process::launch_origin(),
                );
                return Rc::new(PerfSnapshot { window: win, process: PerfProcess::empty() });
            }
        }
    }
    let cfg = MonitorConfig::default();
    Rc::new(PerfSnapshot::empty(cfg.work_budget, cfg.minimum_samples))
}

/// Per-window dependency revision read by `Dep::Perf`.
pub fn dep_version(app: &App) -> u64 {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return 0;
    };
    match &slot.state {
        PerfState::Seeded { pub_rev, .. } => (*pub_rev).max(1),
        PerfState::Hidden { counters, .. } | PerfState::Visible { counters, .. } => counters.pub_rev,
    }
}

/// Returns the deterministic headless `--snap` view override, or `Data::Nil` during live runs.
pub fn seed_view_data(app: &App) -> Data {
    let Some(seed) = app.kernel.slots.try_untracked(&PERF).and_then(|s| s.seed_view) else {
        return Data::Nil;
    };
    let edge = match seed.edge {
        SeedEdge::Bottom => "bottom",
        SeedEdge::Right => "right",
    };
    let stage_mode = match seed.stage_mode {
        SeedStageMode::Avg => "avg",
        SeedStageMode::Spike => "spike",
    };
    crate::plugin_host::services::map([
        ("edge", Data::String(edge.to_owned())),
        ("compact", Data::Bool(seed.compact)),
        ("stageMode", Data::String(stage_mode.to_owned())),
    ])
}

/// Installs a deterministic frozen snapshot and slot view state (used strictly by `--snap` scenes).
pub(crate) fn install_seeded(app: &mut App, snap: PerfSnapshot, seed_view: SeedView) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.seed_view = Some(seed_view);
    slot.slot_open.set(match seed_view.edge {
        SeedEdge::Bottom => SlotDisplay::Bottom,
        SeedEdge::Right => SlotDisplay::Right,
    });
    let fx = step(&mut slot.state, Event::InstallSeeded(Rc::new(snap)));
    slot.execute_basic_effects(fx, rune::time::now());
}
