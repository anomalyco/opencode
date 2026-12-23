//! Native [`rune_perf_monitor::ui::PerfPanel`] shell rendering, action dispatch, theme mapping, and layout persistence.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_storage::Lookup;
use rune::{Shape, Tx};
use rune_perf_monitor::ui::{
    CaptureLease, ChartOpts, ControlSync, IdleTimer, LiveRing, PanelLifecycle, PerfAction,
    PerfAttribution, PerfChartKind, PerfLayout, PerfPanelState, PerfTheme, PublishedPhase,
    build_live_shape, format_summary_text,
};

mod render;

pub use render::{outer_extent, render_edge};

use super::snapshot::PerfSnapshot;
use super::{PERF, PanelMode, SlotEdge, active_edge, apply_control, export, hide_panel, try_mounted_region};
use super::{fast_paths, pose, residency, timeline_veto};
use crate::App;
use crate::palette::Pal;

/// Lazily allocated live bar ring backing third-party `ui.perfChart` callers through upstream
/// [`build_live_shape`]. Remains `None` (zero bytes, zero per-frame work) unless a plugin mounts
/// a live bar chart.
pub(crate) struct PluginLiveChart {
    pub(crate) drawn_gen: Rc<Cell<u64>>,
    ring: RefCell<LiveRing>,
    ceil_ms: Cell<f32>,
    last_seq: Cell<u64>,
    budget_ms: f32,
}

impl PluginLiveChart {
    pub(super) fn new(state: &PerfPanelState, drawn_seq: u64, budget_ms: f32) -> Self {
        let live = Self {
            drawn_gen: Rc::new(Cell::new(0)),
            ring: RefCell::new(LiveRing::new()),
            ceil_ms: Cell::new(state.ceil_ms()),
            last_seq: Cell::new(u64::MAX),
            budget_ms,
        };
        live.sync(state, drawn_seq, true);
        live
    }

    pub(super) fn sync(&self, state: &PerfPanelState, drawn_seq: u64, force: bool) {
        if !force && self.last_seq.get() == drawn_seq {
            return;
        }
        let Ok(mut ring) = self.ring.try_borrow_mut() else {
            return;
        };
        state.copy_live_ring_into(&mut ring);
        self.ceil_ms.set(state.ceil_ms());
        self.last_seq.set(drawn_seq);
        self.drawn_gen.set(self.drawn_gen.get().wrapping_add(1));
    }

    /// Paints a live chart into Rune's recycled [`Shape`] buffer using upstream `build_live_shape`.
    pub(crate) fn build_shape(
        &self,
        kind: PerfChartKind,
        theme: &PerfTheme,
        size: [f32; 2],
        scale: f32,
        opts: &ChartOpts,
        shape: Shape,
    ) -> Shape {
        let Ok(ring) = self.ring.try_borrow() else {
            return shape;
        };
        build_live_shape(
            kind,
            &ring,
            self.budget_ms,
            self.ceil_ms.get(),
            theme,
            size,
            scale,
            opts,
            shape,
        )
    }
}

/// Read-only O(1) check mirroring [`try_defer_live_poll`]: returns `true` strictly when a live
/// visible panel would defer at `clock` without arming/cancelling a wake, freezing, raising its
/// ceiling, or flushing a cache delta. Any optional third-party `plugin_live` chart refreshes on
/// `poll_clock`'s `PERF_POLL_CADENCE_SECS` (`250 ms`) deadline (and on non-fast-exit polls) rather
/// than vetoing every intermediate high-refresh frame.
#[inline]
pub(super) fn can_fast_exit(slot: &super::WindowPerf, clock: f64) -> bool {
    use crate::shell::tick_cadence::PerfPollClock;
    if slot.wake_slot.get() != super::WakeSlot::Synced {
        return false;
    }
    let Some(state) = slot.state.get() else {
        return false;
    };
    let PanelLifecycle::Visible { capture_lease, timer, published, control_sync, .. } =
        state.lifecycle()
    else {
        return false;
    };
    if *control_sync != ControlSync::Clean || matches!(published, PublishedPhase::Initial) {
        return false;
    }
    let frozen_now = state.is_frozen();
    if matches!(capture_lease, CaptureLease::Live) && frozen_now {
        return false;
    }
    if !frozen_now && !matches!(slot.cache_baseline, super::CacheBaseline::Synced(_)) {
        return false;
    }
    let timer_due = matches!(
        *timer,
        IdleTimer::TrailingFlush { due_clock } | IdleTimer::IdleSettle { due_clock }
            if clock + 1e-6 >= due_clock
    );
    if timer_due {
        return false;
    }
    let ceil_rose = published.snapshot().and_then(|s| s.window.ceil_ms).is_some_and(|prev| {
        let c = state.ceil_ms();
        c.is_finite() && c > prev
    });
    if ceil_rose {
        return false;
    }
    let trailing_armed = matches!(*timer, IdleTimer::TrailingFlush { .. });
    match slot.poll_clock.get() {
        PerfPollClock::Unpolled => false,
        PerfPollClock::Polled { .. } if frozen_now => true,
        PerfPollClock::WakeArmed { .. } if frozen_now => false,
        PerfPollClock::Polled { last_clock, last_drawn_seq, next_due_clock } => {
            clock >= last_clock
                && clock + 1e-6 < next_due_clock
                && (trailing_armed || slot.activity_seq() == last_drawn_seq)
        }
        PerfPollClock::WakeArmed { last_clock, next_due_clock } => {
            clock >= last_clock && clock + 1e-6 < next_due_clock
        }
    }
}

/// Fast-path deferral for [`super::poll`]: while the panel is live and settled within
/// `PERF_POLL_CADENCE_SECS` (`4 Hz`), skips `rune::time::now()`, `process::ingest_outside_lock()`,
/// and `process::with_feed(...)` mutex locks without missing trigger freezes, Y-axis ceiling
/// step-ups, due timers, or 3rd-party live charts.
pub(super) fn try_defer_live_poll(
    slot: &super::WindowPerf,
    clock: f64,
    app_changed: bool,
    tx: &mut Tx,
) -> bool {
    use crate::shell::tick_cadence::{
        PERF_POLL_WAKE_KEY, PerfPollEffect, PerfPollEvent, apply_wake, step_perf_poll_clock,
    };
    if slot.wake_slot.get() != super::WakeSlot::Synced {
        return false;
    }
    let Some(state) = slot.state.get() else {
        return false;
    };
    let PanelLifecycle::Visible { capture_lease, timer, published, control_sync, .. } =
        state.lifecycle()
    else {
        return false;
    };
    if *control_sync != ControlSync::Clean || matches!(published, PublishedPhase::Initial) {
        return false;
    }
    let frozen_now = state.is_frozen();
    if matches!(capture_lease, CaptureLease::Live) && frozen_now {
        return false;
    }
    let timer_due = matches!(
        *timer,
        IdleTimer::TrailingFlush { due_clock } | IdleTimer::IdleSettle { due_clock }
            if clock + 1e-6 >= due_clock
    );
    if timer_due {
        return false;
    }
    let ceil_rose = published.snapshot().and_then(|s| s.window.ceil_ms).is_some_and(|prev| {
        let c = state.ceil_ms();
        c.is_finite() && c > prev
    });
    if ceil_rose {
        return false;
    }
    let mut poll_clock = slot.poll_clock.get();
    let effect = step_perf_poll_clock(
        &mut poll_clock,
        PerfPollEvent::CheckDefer {
            clock,
            activity_seq: slot.activity_seq(),
            frozen: frozen_now,
            app_changed,
            trailing_armed: matches!(*timer, IdleTimer::TrailingFlush { .. }),
        },
    );
    slot.poll_clock.set(poll_clock);
    match effect {
        PerfPollEffect::Defer(wake) => {
            apply_wake(tx, PERF_POLL_WAKE_KEY, wake);
            if !frozen_now {
                slot.sync_plugin_live(false);
            }
            true
        }
        PerfPollEffect::Run | PerfPollEffect::Done(_) => false,
    }
}

/// Records the next live `perf::poll` cadence deadline and cancels any armed deferral wake.
pub(super) fn record_live_poll_clock(
    slot: &super::WindowPerf,
    clock: f64,
    wake_at: Option<f64>,
    tx: &mut Tx,
) {
    use crate::shell::tick_cadence::{
        PERF_POLL_WAKE_KEY, PerfPollEffect, PerfPollEvent, apply_wake, step_perf_poll_clock,
    };
    let mut poll_clock = slot.poll_clock.get();
    let effect = step_perf_poll_clock(
        &mut poll_clock,
        PerfPollEvent::Completed { clock, activity_seq: slot.activity_seq(), wake_at },
    );
    slot.poll_clock.set(poll_clock);
    if let PerfPollEffect::Done(wake) = effect {
        apply_wake(tx, PERF_POLL_WAKE_KEY, wake);
    }
}

/// Returns the lazy passive `El::shape_with_rev` live bar chart source for third-party
/// `ui.perfChart` plugins (`Histogram`, `Alloc`, `TapeH`, `TapeV` on live non-seeded windows).
pub(crate) fn live_chart_source(app: &App, kind: PerfChartKind) -> Option<Rc<PluginLiveChart>> {
    if !kind.is_live_bar() {
        return None;
    }
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    let state = slot.state.get()?;
    if slot.mode == PanelMode::Seeded || state.is_frozen() {
        return None;
    }
    let mut cell = slot.plugin_live.try_borrow_mut().ok()?;
    let seq = slot.drawn_seq();
    let live = cell.get_or_insert_with(|| Rc::new(PluginLiveChart::new(state, seq, slot.budget_ms)));
    live.sync(state, seq, false);
    Some(Rc::clone(live))
}

/// Returns this window's immutable published snapshot without starting collection or sampling OS.
pub fn snapshot_for_window(app: &App) -> Rc<PerfSnapshot> {
    if let Some(slot) = app.kernel.slots.try_untracked(&PERF)
        && let Some(state) = slot.state.get()
        && let Some(panel) = state.snapshot()
    {
        let observed = slot.mode == PanelMode::Seeded || (state.is_visible() && !state.is_frozen());
        let pose = if slot.mode == PanelMode::Seeded {
            rune::present::PoseTelemetry::default()
        } else {
            slot.pose_telemetry.snapshot(state.is_frozen())
        };
        // `PerfPanelState::fast_paths` is published together with `panel` (and synchronously by
        // `control`), so it stays live, frozen-pinned, or cleared in lockstep with the snapshot.
        let fast_paths = state.fast_paths();
        return Rc::new(PerfSnapshot::from_panel(
            panel,
            observed,
            pose,
            fast_paths,
            slot.current_allocator(),
        ));
    }
    Rc::new(PerfSnapshot::empty())
}

/// Like [`snapshot_for_window`], materializing full `WindowMetrics::frames` via
/// [`rune_perf_monitor::ui::project_snapshot_with_origin`] when the monitor is in
/// `Capture::Live` (whose UI snapshot omits `frames` for zero-clone live publishing) so
/// `Export Logs` emits complete `frames`, `recentFrames`, `spanMs`, and breach `spikes`.
pub fn snapshot_for_export(app: &App) -> Rc<PerfSnapshot> {
    if let Some(slot) = app.kernel.slots.try_untracked(&PERF)
        && let Some(state) = slot.state.get()
        && let Some(published) = state.snapshot()
    {
        let observed = slot.mode == PanelMode::Seeded || (state.is_visible() && !state.is_frozen());
        let panel = if slot.mode != PanelMode::Seeded
            && published.window.capture == rune_perf_monitor::Capture::Live
            && published.window.frames.is_empty()
        {
            let now = rune::time::Instant::now();
            state
                .window_snapshot(now)
                .map(|ws| {
                    Rc::new(rune_perf_monitor::ui::project_snapshot_with_origin(
                        ws.monitor(),
                        now,
                        ws.origin(),
                        published.window.revision,
                        ws.ceil_ms(),
                        published.process.clone(),
                    ))
                })
                .unwrap_or(published)
        } else {
            published
        };
        let pose = if slot.mode == PanelMode::Seeded {
            rune::present::PoseTelemetry::default()
        } else {
            slot.pose_telemetry.snapshot(state.is_frozen())
        };
        let fast_paths = state.fast_paths();
        return Rc::new(PerfSnapshot::from_panel(
            panel,
            observed,
            pose,
            fast_paths,
            slot.current_allocator(),
        ));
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

const PANEL_TITLE: &str = "OpenCode Performance";
const PREF_NS: &str = "opencode.global.dat";
const PREF_KEY: &str = "perf.panel";

/// Maps OpenCode's active [`Pal`] onto [`PerfTheme`], preserving upstream's achromatic 9-stop
/// stage ramp, WCAG AA amber (`#b48414` light / `#f2cf76` dark), and strict vermilion breach
/// restraint while blending chrome with custom themes.
pub fn perf_theme(p: &Pal) -> PerfTheme {
    let mut t = PerfTheme::for_dark(p.dark);
    t.bg_base = p.bg_base;
    t.surface_1 = p.layer1;
    t.surface_hover = p.hover;
    t.surface_press = p.pressed;
    t.border_base = p.border;
    t.border_weak = p.border_muted;
    t.text_chrome = p.text;
    t.text_muted = p.muted;
    t.text_faint = p.faint;
    t.icon_weak = p.icon_muted;
    t.focus_ring = p.ring;
    t
}

/// Routes a fixed-footprint `PerfPanel` action onto `Tx::retained_only` when the panel's
/// `RetainedRegion` is mounted and no root-overlay rebuild is pending, falling back to a full
/// instant commit otherwise.
///
/// Call only from isolated input handlers (never from `poll()`, where unrelated state may also
/// have changed in the same transaction).
pub(super) fn invalidate_panel_or_instant(app: &App, tx: &mut Tx) {
    tx.instant();
    if let Some(region) = active_edge(app).and_then(|e| try_mounted_region(app, e)) {
        tx.retained_only(region.token());
    }
}

fn handle_action(app: &mut App, action: PerfAction, tx: &mut Tx) {
    let perf_spans = super::active_span_handle(app);
    super::spans::record_opt(
        perf_spans.as_ref(),
        super::spans::INPUT_ACTION,
        Some("perf.handle_action"),
        || handle_action_inner(app, action, tx),
    );
}

fn handle_action_inner(app: &mut App, action: PerfAction, tx: &mut Tx) {
    match action {
        PerfAction::SetLayout(layout) => {
            let same_slot_geometry = app.kernel.slots.try_untracked(&PERF).is_some_and(|slot| {
                let prev = slot.state.layout();
                prev.is_right() == layout.is_right() && prev.is_compact() == layout.is_compact()
            });
            let seeded = {
                let slot = if same_slot_geometry {
                    app.kernel.slots.get_or_default_mut_untracked(&PERF)
                } else {
                    app.kernel.slots.get_or_default(&PERF)
                };
                slot.ensure_state().set_layout(layout);
                slot.mode == PanelMode::Seeded
            };
            if !seeded && !crate::headless() {
                save_layout(layout);
            }
            if same_slot_geometry {
                invalidate_panel_or_instant(app, tx);
            } else {
                tx.instant();
            }
        }
        PerfAction::SetStageMode(mode) => {
            app.kernel.slots.get_or_default_mut_untracked(&PERF).ensure_state().set_stage_mode(mode);
            invalidate_panel_or_instant(app, tx);
        }
        PerfAction::Control(cmd) => {
            apply_control(app, cmd, tx);
            if crate::plugin_host::invalidate_perf_window_slots(app, tx) {
                invalidate_panel_or_instant(app, tx);
            } else {
                tx.instant();
            }
        }
        PerfAction::Close => hide_panel(app, tx),
        PerfAction::CopySummary => {
            let copied = app.kernel.slots.try_untracked(&PERF).and_then(|slot| {
                let state = slot.state.get()?;
                let snap = state.snapshot()?;
                let heap_live = snap.process.latest().and_then(|m| m.heap_live_bytes);
                let res = (slot.mode != PanelMode::Seeded)
                    .then(|| residency::export_snapshot(app, slot.frozen_residency.as_deref(), state.is_frozen()))
                    .flatten();
                // Gauges, owner rows, and `residencyLayerPools` all come from this one pair.
                let gauges = residency::memory_gauges(slot.current_allocator(), heap_live, res.map(|s| s.residency()));
                let spans = state.recent_host_spans();
                let attr = PerfAttribution { spans: &spans, gauges: gauges.as_slice() };
                let mut text = format_summary_text(Some(PANEL_TITLE), &snap, attr);
                residency::append_summary(&mut text, res);
                fast_paths::append_summary(&mut text, state.fast_paths().as_ref());
                let pose_tel = (slot.mode != PanelMode::Seeded)
                    .then(|| slot.pose_telemetry.snapshot(state.is_frozen()));
                pose::append_summary(&mut text, pose_tel.as_ref());
                let veto = (slot.mode != PanelMode::Seeded)
                    .then(|| slot.timeline_veto.snapshot(state.is_frozen()))
                    .flatten();
                timeline_veto::append_summary(&mut text, veto.as_ref());
                Some(text)
            });
            if let Some(text) = copied {
                tx.copy(text);
                crate::status_toast::say(app, "Performance snapshot copied", "");
                tx.instant();
            }
        }
        PerfAction::ExportTrace => export::start_native_export(app, tx),
    }
}

fn normalize_edge_right(raw: &str) -> Option<bool> {
    match raw {
        "right" | "side" | "split" => Some(true),
        "bottom" => Some(false),
        _ => None,
    }
}

fn layout_from_parts(right: bool, compact: bool) -> PerfLayout {
    match (right, compact) {
        (false, true) => PerfLayout::BottomTape,
        (false, false) => PerfLayout::BottomFull,
        (true, true) => PerfLayout::RightTape,
        (true, false) => PerfLayout::RightFull,
    }
}

fn read_legacy_plugin_json(key: &str) -> Option<serde_json::Value> {
    let ns = opencode_storage::plugin_namespace("perf");
    let raw = match crate::storage::plugin_value(&ns, key) {
        Lookup::Pending => crate::storage::boot_packet()
            .map_or(Lookup::Pending, |boot| boot.plugin_value(&ns, key)),
        ready => ready,
    };
    match raw {
        Lookup::Ready(Some(text)) => serde_json::from_str(&text).ok(),
        Lookup::Pending | Lookup::Ready(None) => None,
    }
}

/// Loads saved edge/density preferences, performing a one-way migration from the retired
/// `plugins/perf` store (`edge`, `lastPane`, `compact`) when no native preference exists yet.
pub(super) fn load_saved_layout() -> PerfLayout {
    if let Some(val) = crate::storage::json(PREF_NS, PREF_KEY) {
        let right = val
            .get("edge")
            .and_then(serde_json::Value::as_str)
            .and_then(normalize_edge_right)
            .unwrap_or(false);
        let compact = val.get("compact").and_then(serde_json::Value::as_bool).unwrap_or(true);
        return layout_from_parts(right, compact);
    }
    let legacy_edge = read_legacy_plugin_json("edge")
        .and_then(|v| v.as_str().and_then(normalize_edge_right))
        .or_else(|| {
            read_legacy_plugin_json("lastPane")
                .and_then(|v| v.as_str().and_then(normalize_edge_right))
        });
    let legacy_compact = read_legacy_plugin_json("compact").and_then(|v| v.as_bool());
    let layout = layout_from_parts(legacy_edge.unwrap_or(false), legacy_compact.unwrap_or(true));
    if (legacy_edge.is_some() || legacy_compact.is_some()) && !crate::headless() {
        save_layout(layout);
    }
    layout
}

fn save_layout(layout: PerfLayout) {
    let edge = if layout.is_right() { "right" } else { "bottom" };
    crate::storage::set_json(
        PREF_NS,
        PREF_KEY,
        &serde_json::json!({ "edge": edge, "compact": layout.is_compact() }),
    );
}
