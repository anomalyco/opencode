//! Zero-cost no-op stubs for `crate::shell::perf` when the `perf-monitor` feature is disabled
//! (production `opencode-web` and `--no-default-features` native builds without `rune-perf-monitor`).
//!
//! Preserves every public signature used across `apps/desktop`, including `WindowPerf::a11y_active`
//! for `palette_sync`'s per-window accessibility latch and `contract.json`-compliant empty
//! `Diagnostics.Perf()` / `Diagnostics.PerfSummary()` objects, while compiling out `rune-perf-monitor`.

use std::cell::Cell;
use std::rc::Rc;

use opencode_kernel::Slot;
use opencode_plugin_runtime::js::{Completer, Data, map};
#[cfg(not(target_arch = "wasm32"))]
use rune::{FrameGate, FrameObservation};
use rune::{Cx, El, RetainedRegion, Tx};

use super::SlotEdge;
use crate::App;

/// Per-window slot holding the lightweight per-window accessibility latch when `perf-monitor` is
/// disabled.
pub static PERF: Slot<WindowPerf> = Slot::new_untracked_mut();

/// Minimal per-window state kept in [`PERF`] when `perf-monitor` is disabled.
#[derive(Default)]
pub struct WindowPerf {
    pub(crate) a11y_active: Cell<bool>,
}

/// Zero-sized no-op window handle matching the enabled `WindowHandle` API on native builds.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
pub struct WindowHandle;

#[cfg(not(target_arch = "wasm32"))]
impl WindowHandle {
    pub fn new() -> Self {
        Self
    }

    pub fn gate(&self) -> FrameGate {
        FrameGate::new(false)
    }

    pub fn observe(&self, _event: FrameObservation<'_>) {}
}

#[cfg(not(target_arch = "wasm32"))]
pub fn install(_app: &mut App, _handle: WindowHandle) {}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_frame_drawn(_rt: &rune::Runtime<App>) {}

pub fn on_visibility(_app: &mut App, _shown: bool, _tx: &mut Tx) {}

pub fn on_close(_app: &mut App) {}

pub fn on_rest(_app: &mut App, _tx: &mut Tx) {}

pub fn poll(_app: &mut App, _app_changed: bool, _tx: &mut Tx) -> bool {
    false
}

#[inline]
pub fn active_span_handle(_app: &App) -> Option<spans::HostSpanHandle> {
    None
}

#[inline]
pub fn active_edge(_app: &App) -> Option<SlotEdge> {
    None
}

pub(crate) fn try_mounted_region(_app: &App, _edge: SlotEdge) -> Option<&RetainedRegion> {
    None
}

pub(crate) fn take_needs_root_rebuild(_app: &App) -> bool {
    false
}

pub fn outer_extent(
    _app: &App,
    _edge: SlotEdge,
    _dims: Option<[f32; 2]>,
    _zoom_sz: Option<[f32; 2]>,
    _cx: &Cx<App>,
) -> Option<f32> {
    None
}

pub fn render_edge(
    _app: &App,
    _edge: SlotEdge,
    _dims: Option<[f32; 2]>,
    _zoom_sz: Option<[f32; 2]>,
    _host: El,
) -> Option<El> {
    None
}

#[inline]
pub(crate) fn record_timeline_cache(_app: &App, _hit: bool) {}

pub fn start_export(_app: &App, done: Completer) {
    done.complete(map([(
        "error",
        Data::String("Performance monitor is disabled in this build".to_owned()),
    )]));
}

pub fn pub_version(_app: &App) -> u64 {
    0
}

pub fn dep_version(_app: &App) -> u64 {
    0
}

pub fn snapshot_for_window(_app: &App) -> Rc<snapshot::PerfSnapshot> {
    Rc::new(snapshot::PerfSnapshot)
}

pub fn seed_view_data(_app: &App) -> crate::plugin_host::services::Data {
    crate::plugin_host::services::Data::Nil
}

pub mod spans {
    use std::time::Duration;

    use rune::time::Instant;

    use crate::plugin_host::Tier;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HostSpanId;

    #[derive(Clone, Copy, Debug)]
    pub enum HostSpanToken {}

    #[derive(Clone, Debug)]
    pub enum HostSpanHandle {}

    impl HostSpanHandle {
        #[inline]
        pub fn is_enabled(&self) -> bool {
            false
        }

        #[inline]
        pub fn enter_span_at(&self, _id: HostSpanId, _at: Instant) -> Option<HostSpanToken> {
            None
        }

        #[inline]
        pub fn exit_span_at(&self, _token: HostSpanToken, _at: Instant) {}

        #[inline]
        pub fn note_poll_pass(&self) {}

        #[inline]
        pub fn record_system_sample(&self, _name: &'static str, _dur: Duration) {}
    }

    pub const POLL_BG_SERVERS: HostSpanId = HostSpanId;
    pub const POLL_INGEST_OTHER: HostSpanId = HostSpanId;
    pub const POLL_PLUGINS_EVENTS: HostSpanId = HostSpanId;
    pub const POLL_PLUGINS_VM: HostSpanId = HostSpanId;
    pub const POLL_PLUGINS_MEDIA_REQ: HostSpanId = HostSpanId;
    pub const POLL_PERSIST_TAIL: HostSpanId = HostSpanId;
    pub const VIEW_PLUGIN_SURFACE: HostSpanId = HostSpanId;
    pub const INPUT_ON_KEY: HostSpanId = HostSpanId;
    pub const INPUT_ACTION: HostSpanId = HostSpanId;

    #[inline]
    pub fn span_for_system(_stage: &'static str, _name: &'static str) -> HostSpanId {
        POLL_INGEST_OTHER
    }

    #[inline]
    pub fn bundled_plugin_label(_tier: Tier, _id: &str) -> &'static str {
        "plugin:external"
    }

    #[inline]
    pub fn record_with_sample<R>(
        _handle: &HostSpanHandle,
        _id: HostSpanId,
        _sample_name: Option<&'static str>,
        f: impl FnOnce() -> R,
    ) -> R {
        f()
    }

    #[inline]
    pub fn record_opt<R>(
        _handle: Option<&HostSpanHandle>,
        _id: HostSpanId,
        _sample_name: Option<&'static str>,
        f: impl FnOnce() -> R,
    ) -> R {
        f()
    }

    #[inline]
    pub fn run_scheduled<R>(
        _handle: &HostSpanHandle,
        _stage: &'static str,
        _name: &'static str,
        f: impl FnOnce() -> R,
    ) -> R {
        f()
    }
}

pub mod snapshot {
    use rune_psychoscript::bridge::{HostCtx, Val};

    const DEFAULT_MINIMUM_SAMPLES: f64 = 200.0;
    const DEFAULT_BUDGET_MS: f64 = 5.0;
    const DEFAULT_CEIL_MS: f64 = 8.0;

    /// Empty snapshot marker returned for valid windows when `perf-monitor` is disabled.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct PerfSnapshot;

    fn empty_cache_val(ctx: &mut HostCtx<'_>) -> Val {
        let o = ctx.new_object(2);
        ctx.obj_set_str(o, "hits", Val::num(0.0));
        ctx.obj_set_str(o, "misses", Val::num(0.0));
        o
    }

    fn empty_caches_obj(ctx: &mut HostCtx<'_>) -> Val {
        let o = ctx.new_object(3);
        let memo = empty_cache_val(ctx);
        let paint = empty_cache_val(ctx);
        let app = empty_cache_val(ctx);
        ctx.obj_set_str(o, "memo", memo);
        ctx.obj_set_str(o, "paint", paint);
        ctx.obj_set_str(o, "app", app);
        o
    }

    fn empty_window_base(ctx: &mut HostCtx<'_>, cap: usize) -> Val {
        let act = ctx.new_object(1);
        let kind_s = ctx.new_str("unknown");
        ctx.obj_set_str(act, "kind", kind_s);

        let lat = ctx.new_object(5);
        let verdict_s = ctx.new_str("warming");
        ctx.obj_set_str(lat, "count", Val::num(0.0));
        ctx.obj_set_str(lat, "minimumSamples", Val::num(DEFAULT_MINIMUM_SAMPLES));
        ctx.obj_set_str(lat, "budgetMs", Val::num(DEFAULT_BUDGET_MS));
        ctx.obj_set_str(lat, "breaches", Val::num(0.0));
        ctx.obj_set_str(lat, "verdict", verdict_s);

        let cap_s = ctx.new_str("live");
        let caches = empty_caches_obj(ctx);
        let win = ctx.new_object(cap);
        ctx.obj_set_str(win, "revision", Val::num(0.0));
        ctx.obj_set_str(win, "observed", Val::bool(false));
        ctx.obj_set_str(win, "capture", cap_s);
        ctx.obj_set_str(win, "activity", act);
        ctx.obj_set_str(win, "latency", lat);
        ctx.obj_set_str(win, "eligibleStageFrames", Val::num(0.0));
        ctx.obj_set_str(win, "caches", caches);
        win
    }

    fn empty_process_obj(ctx: &mut HostCtx<'_>, include_samples: bool) -> Val {
        let proc_obj = ctx.new_object(if include_samples { 3 } else { 2 });
        let status_s = ctx.new_str("unsupported");
        ctx.obj_set_str(proc_obj, "revision", Val::num(0.0));
        ctx.obj_set_str(proc_obj, "status", status_s);
        if include_samples {
            let empty = ctx.new_array_from(&[]);
            ctx.obj_set_str(proc_obj, "samples", empty);
        }
        proc_obj
    }

    /// Serializes a `contract.json`-compliant empty `PerfSnapshot` for valid windows when
    /// `perf-monitor` is disabled (empty history arrays, never `null`).
    pub fn to_js_val(ctx: &mut HostCtx<'_>, _snap: &PerfSnapshot) -> Val {
        let win = empty_window_base(ctx, 9);
        let frames = ctx.new_array_from(&[]);
        let breaches = ctx.new_array_from(&[]);
        ctx.obj_set_str(win, "frames", frames);
        ctx.obj_set_str(win, "recentBreaches", breaches);
        let proc_obj = empty_process_obj(ctx, true);
        let root = ctx.new_object(2);
        ctx.obj_set_str(root, "window", win);
        ctx.obj_set_str(root, "process", proc_obj);
        root
    }

    /// Serializes a `contract.json`-compliant empty `PerfSummary` for valid windows when
    /// `perf-monitor` is disabled (never `null`).
    pub fn to_summary_js_val(ctx: &mut HostCtx<'_>, _snap: &PerfSnapshot) -> Val {
        let win = empty_window_base(ctx, 9);
        ctx.obj_set_str(win, "ceilMs", Val::num(DEFAULT_CEIL_MS));
        ctx.obj_set_str(win, "hasFrames", Val::bool(false));
        let proc_obj = empty_process_obj(ctx, false);
        let root = ctx.new_object(2);
        ctx.obj_set_str(root, "window", win);
        ctx.obj_set_str(root, "process", proc_obj);
        root
    }
}

pub mod process {
    use rune::time::Instant;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MaintenanceReclaimKind {
        MaintenanceSweep,
        #[cfg(target_os = "windows")]
        WinHeapCompact,
        #[cfg(target_os = "windows")]
        WinPostBootCompact,
    }

    pub fn note_maintenance_begin(_now: Instant, _kind: MaintenanceReclaimKind) {}

    pub fn note_maintenance_end(_finished_at: Instant) {}

    #[cfg(target_os = "windows")]
    pub fn note_compact_started(_now: Instant, _kind: MaintenanceReclaimKind) {}

    #[cfg(target_os = "windows")]
    pub fn note_compact_cancelled() {}

    #[cfg(target_os = "windows")]
    pub fn note_compact_finished(_finished_at: Instant) {}
}
