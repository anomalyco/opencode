//! Per-window live performance monitor glue over `rune-perf-monitor`.
//!
//! Zero duplicated histogram, stage-unwind, cache, or OS memory math: every statistic comes
//! directly from [`rune_perf_monitor::WindowMonitor`] and the shared [`process`] sampler.
//!
//! - Stored per-window in [`PERF`] (`opencode_kernel::StateSlots`), never in a thread-local
//!   singleton, so multi-window freeze/clear/input stay completely isolated.
//! - Managed by a single explicit [`PerfState`] state machine (`step(&mut PerfState, Event) -> Vec<Effect>`).
//! - Collection gates strictly on whether `perf:main` is actually displayed in a visible,
//!   non-narrow session window without a fixture stage, New tab view, or server cover.
//! - Publication is capped at `<= 4 Hz` (`250 ms`) piggybacked on already-running turns, with at
//!   most one non-rearming idle-settle wake so `App::on_rest` runs undisturbed at 10 s.
//! - Pure idle/rest activity transitions do NOT bump `window.revision`, so JS never regenerates
//!   or re-decodes SVGs when settling to rest/idle.

#![forbid(unsafe_code)]

pub mod process;
pub mod scenes;
pub mod snapshot;
mod state;

use std::cell::RefCell;
use std::rc::Rc;

use opencode_kernel::Slot;
use rune::time::Instant;
use rune::{FrameGate, FrameObservation, Tx};
use rune_perf_monitor::{CacheCounts, Capture, Control, MonitorConfig, WindowMonitor};

use crate::App;
use crate::panels::state::shown_new_tab;
use crate::panels::tabs::{session_pane_tab, session_tab_pane};
use crate::panels::{SessionPane, bottom_open, side_open};

use self::process::ProcessLease;
use self::snapshot::{PerfProcess, PerfSnapshot, project_window};
use self::state::{CaptureLease, Effect, Event, PerfState, PublishedView, step};

/// Built-in performance panel key in `SessionTabs`.
pub const PANEL_KEY: &str = "perf:main";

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
    /// Owned strictly by the effect executor in lockstep with `CaptureLease::Live`.
    lease: Option<ProcessLease>,
    /// Consumed by the next [`poll`] when `lifecycle::poll` settled exclusively `perf` SVG images.
    self_image_only: bool,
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

/// Immediately drops `ProcessLease` and sets `FrameGate = false` when the window hides, minimizes,
/// or closes (macOS `⌘W` hide, minimize, window close).
pub fn on_hide(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    let fx = step(&mut slot.state, Event::Hide);
    slot.self_image_only = false;
    slot.handle.core.borrow_mut().self_draw = SelfDraw::Normal;
    slot.execute_basic_effects(fx, rune::time::now());
}

/// Notes that `plugin_host::runtime::lifecycle::poll` changed solely because `perf`'s own SVG
/// image finished decoding.
pub fn note_self_image_decode(app: &mut App) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PERF) else {
        return;
    };
    slot.self_image_only = true;
}

/// Returns the pane currently displaying `perf:main` when it is **actually displayed** in `app`'s
/// window right now, or `None` otherwise.
///
/// `None` on Home, Automations, Draft, Settings, fixture stage, server cover, narrow breakpoint,
/// minimized/hidden window, New Tab cover, inactive sibling tab, collapsed Bottom dock, shut Side
/// region, or unloaded plugin. Remains `Some` across focus loss so a visible second window keeps
/// updating.
fn displayed_pane(app: &App) -> Option<SessionPane> {
    if !crate::plugin_host::services::app_meta::window_visible(app) {
        return None;
    }
    if app.fixture_run.stage.is_some()
        || app.narrow()
        || app.settings_open()
        || app.active_session_id().is_none()
    {
        return None;
    }
    if !app.plugins.is_builtin_plugin("perf") {
        return None;
    }
    let sid = app.panel_session_id()?;
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    let st = side.sessions.get(sid)?;
    let tabs = &st.tab_state.tabs;
    if !tabs.all.iter().any(|k| k == PANEL_KEY) {
        return None;
    }
    let pane = session_tab_pane(tabs, PANEL_KEY);
    let pane_visible = match pane {
        SessionPane::Bottom => bottom_open(app),
        SessionPane::Side | SessionPane::Split => side_open(app),
    };
    if !pane_visible {
        return None;
    }
    if session_pane_tab(tabs, pane) != Some(PANEL_KEY) {
        return None;
    }
    if shown_new_tab(app, sid, pane, Some(PANEL_KEY)).is_some() {
        return None;
    }
    if crate::plugin_host::has_server_cover(app) {
        return None;
    }
    Some(pane)
}

/// Returns whether `perf:main` is **actually displayed** in `app`'s window right now.
pub fn is_panel_displayed(app: &App) -> bool {
    displayed_pane(app).is_some()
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
    let displayed = is_panel_displayed(app);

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

/// Scoped dependency revision for `features/panels`'s `side-region` cache boundary.
/// Returns `0` unless `perf:main` is currently displayed in `Side` or `Split` (or seeded), so
/// docking `perf:main` in `Bottom` or hiding it never invalidates `side-region`.
pub fn side_dep_version(app: &App) -> u64 {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return 0;
    };
    match &slot.state {
        PerfState::Seeded { pub_rev, .. } => (*pub_rev).max(1),
        PerfState::Visible { counters, .. } => {
            if matches!(displayed_pane(app), Some(SessionPane::Side | SessionPane::Split)) {
                counters.pub_rev
            } else {
                0
            }
        }
        PerfState::Hidden { .. } => 0,
    }
}

/// Installs a deterministic frozen snapshot (used strictly by `--snap` scenes).
pub(crate) fn install_seeded(app: &mut App, snap: PerfSnapshot) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    let fx = step(&mut slot.state, Event::InstallSeeded(Rc::new(snap)));
    slot.execute_basic_effects(fx, rune::time::now());
}
