//! Thin compatibility snapshot wrapper over [`rune_perf_monitor::ui::PanelSnapshot`] plus direct
//! Psychoscript `Val` marshaling for `Diagnostics.Perf()` and `Diagnostics.PerfSummary()`.
//!
//! Keeps zero duplicated histogram, stage, cache, or process-projection structs while preserving
//! the exact public fields read by `plugin_host::services::diag` and `contract.json` 1.16–1.19.

use std::ops::Deref;
use std::rc::Rc;

use opencode_plugin_runtime::js::{HostCtx, Val};
use rune::FrameStage;
use rune::time::Instant;
use rune_perf_monitor::ui::{
    BinMetrics, CacheMetrics, FrameDetail, FramePoint, LatencyMetrics, MemoryPoint, PanelSnapshot,
    ProcessMetrics, StageBreakdown, VerdictKind, WindowMetrics, compute_frame_ceil,
};
use rune_perf_monitor::{
    CacheCounts, Capture, FastPathsReport, FrameSample, LatencyHistogram, Quantile, StageGroup,
    StageTimes, WindowSnapshot,
};

pub use rune_perf_monitor::Activity as PerfActivity;

use super::process::AllocatorStats;

const MAX_RECENT_BREACHES: usize = 16;

/// Zero-copy window view delegating directly to [`WindowMetrics`] inside [`PanelSnapshot`].
#[derive(Clone, Debug)]
pub struct PerfWindow {
    pub observed: bool,
    pub pose_telemetry: rune::present::PoseTelemetry,
    /// Published fast-path interval aggregate (`fastPaths` in `rune.perf.v1`) on the panel's
    /// publication cadence: the live interval while capturing, the pinned interval while frozen,
    /// and `None` before any observed sample, after `Clear`, or on an empty snapshot. Boxed cold.
    pub fast_paths: Option<Box<FastPathsReport>>,
    panel: Rc<PanelSnapshot>,
}

impl Deref for PerfWindow {
    type Target = WindowMetrics;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.panel.window
    }
}

/// Zero-copy process memory view delegating directly to [`ProcessMetrics`] inside [`PanelSnapshot`],
/// carrying optional conditional allocator arena counters for the latest retained sample.
#[derive(Clone, Debug)]
pub struct PerfProcess {
    panel: Rc<PanelSnapshot>,
    latest_allocator: Option<AllocatorStats>,
}

impl Deref for PerfProcess {
    type Target = ProcessMetrics;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.panel.process
    }
}

/// Immutable per-window snapshot returned by [`super::snapshot_for_window`].
#[derive(Clone, Debug)]
pub struct PerfSnapshot {
    pub window: PerfWindow,
    pub process: PerfProcess,
}

impl PerfSnapshot {
    /// Wraps an upstream [`PanelSnapshot`] with observation state, `PoseOnly` scroll telemetry,
    /// the published [`FastPathsReport`], and optional latest allocator stats.
    pub fn from_panel(
        panel: Rc<PanelSnapshot>,
        observed: bool,
        pose_telemetry: rune::present::PoseTelemetry,
        fast_paths: Option<FastPathsReport>,
        latest_allocator: Option<AllocatorStats>,
    ) -> Self {
        let fast_paths = fast_paths.map(Box::new);
        Self {
            window: PerfWindow {
                observed,
                pose_telemetry,
                fast_paths,
                panel: Rc::clone(&panel),
            },
            process: PerfProcess { panel, latest_allocator },
        }
    }

    /// Honest empty snapshot for a window before its first visible publication.
    #[cold]
    #[inline(never)]
    pub fn empty() -> Self {
        Self::from_panel(
            Rc::new(PanelSnapshot::default()),
            false,
            rune::present::PoseTelemetry::default(),
            None,
            None,
        )
    }

    /// Underlying shared [`PanelSnapshot`] for [`rune_perf_monitor::ui::build_shape`].
    #[inline]
    pub fn panel(&self) -> Rc<PanelSnapshot> {
        Rc::clone(&self.window.panel)
    }
}

/// Lowercase wire string for [`Capture`] matching `contract.json` (`PerfCapture`).
pub fn capture_str(c: Capture) -> &'static str {
    match c {
        Capture::Live => "live",
        Capture::ArmedTrigger => "armed",
        Capture::Frozen => "frozen",
    }
}

/// Stable lower-camel wire string for [`FrameStage`].
fn stage_name(s: FrameStage) -> &'static str {
    match s {
        FrameStage::Redraw => "redraw",
        FrameStage::DisplayLink => "displayLink",
        FrameStage::Acquire => "acquire",
        FrameStage::Runtime => "runtime",
        FrameStage::View => "view",
        FrameStage::Commit => "commit",
        FrameStage::Layout => "layout",
        FrameStage::Text => "text",
        FrameStage::GlyphAtlas => "glyphAtlas",
        FrameStage::Paint => "paint",
        FrameStage::Apply => "apply",
        FrameStage::Upload => "upload",
        FrameStage::Encode => "encode",
        FrameStage::Submit => "submit",
        FrameStage::Present => "present",
        FrameStage::TextWarm => "textWarm",
        FrameStage::SystemFontFallback => "systemFontFallback",
        FrameStage::Input => "input",
        FrameStage::Motion => "motion",
        FrameStage::A11y => "a11y",
        FrameStage::Poll => "poll",
        FrameStage::Damage => "damage",
        FrameStage::Occlude => "occlude",
        FrameStage::Layers => "layers",
        _ => "other",
    }
}

#[inline]
fn set_opt_num(ctx: &mut HostCtx<'_>, o: Val, key: &str, v: Option<f64>) {
    if let Some(n) = v.filter(|n| n.is_finite()) {
        ctx.obj_set_str(o, key, Val::num(n));
    }
}

#[inline]
fn set_opt_u64(ctx: &mut HostCtx<'_>, o: Val, key: &str, v: Option<u64>) {
    if let Some(n) = v {
        ctx.obj_set_str(o, key, Val::num(n as f64));
    }
}

#[inline]
fn set_opt_i64(ctx: &mut HostCtx<'_>, o: Val, key: &str, v: Option<i64>) {
    if let Some(n) = v {
        ctx.obj_set_str(o, key, Val::num(n as f64));
    }
}

#[inline]
fn set_opt_str(ctx: &mut HostCtx<'_>, o: Val, key: &str, v: Option<&str>) {
    if let Some(s) = v {
        let js = ctx.new_str(s);
        ctx.obj_set_str(o, key, js);
    }
}

#[inline]
fn set_opt_val(ctx: &mut HostCtx<'_>, o: Val, key: &str, v: Option<Val>) {
    if let Some(val) = v {
        ctx.obj_set_str(o, key, val);
    }
}

#[inline]
fn set_opt_bin(ctx: &mut HostCtx<'_>, o: Val, key: &str, bin: Option<BinMetrics>) {
    if let Some(b) = bin {
        let v = ctx.new_object(2);
        ctx.obj_set_str(v, "lowerMs", Val::num(b.lower_ms));
        set_opt_num(ctx, v, "upperExclusiveMs", b.upper_exclusive_ms);
        ctx.obj_set_str(o, key, v);
    }
}

#[inline]
fn fmt_u64_stack(mut n: u64, buf: &mut [u8; 20]) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}

fn group_map_val(ctx: &mut HostCtx<'_>, st: &StageBreakdown) -> Val {
    let count = st.group_ms.iter().filter(|&&(_, v)| v.is_finite() && v > 0.0).count();
    let o = ctx.new_object(count);
    for &(k, v) in &st.group_ms {
        if v.is_finite() && v > 0.0 {
            ctx.obj_set_str(o, k, Val::num(v));
        }
    }
    o
}

/// Maps a grouped `StageBreakdown` key to its representative lower-camel `FrameStage` name
/// (used only as a fallback when no raw `WindowSnapshot` is available, e.g. seeded scenes).
fn group_fallback_stage(group_key: &'static str) -> &'static str {
    match group_key {
        "host" => "runtime",
        "encodeSubmit" => "encode",
        other => other,
    }
}

fn largest_work_stage_fallback(st: &StageBreakdown) -> Option<&'static str> {
    st.group_ms
        .iter()
        .copied()
        .filter(|&(k, v)| k != "pacing" && v.is_finite() && v > 0.0)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(k, _)| group_fallback_stage(k))
}

fn stages_obj(
    ctx: &mut HostCtx<'_>,
    st: &StageBreakdown,
    include_exclusive: bool,
    raw_largest_stage: Option<&'static str>,
) -> Val {
    let o = ctx.new_object(if include_exclusive { 3 } else { 2 });
    if include_exclusive {
        // Grouped `PanelSnapshot` projections omit raw ungrouped per-stage rows; emit an empty
        // sparse map rather than fabricating sub-stage splits.
        let empty = ctx.new_object(0);
        ctx.obj_set_str(o, "exclusiveMs", empty);
    }
    let grp = group_map_val(ctx, st);
    ctx.obj_set_str(o, "groupMs", grp);
    set_opt_str(
        ctx,
        o,
        "largestWorkStage",
        raw_largest_stage.or_else(|| largest_work_stage_fallback(st)),
    );
    o
}

fn cache_val(ctx: &mut HostCtx<'_>, c: CacheCounts) -> Val {
    let o = ctx.new_object(3);
    ctx.obj_set_str(o, "hits", Val::num(c.hits as f64));
    ctx.obj_set_str(o, "misses", Val::num(c.misses as f64));
    set_opt_num(ctx, o, "hitRate", c.hit_rate());
    o
}

fn caches_obj(ctx: &mut HostCtx<'_>, c: CacheMetrics) -> Val {
    let o = ctx.new_object(3);
    let cmemo = cache_val(ctx, c.memo);
    let cpaint = cache_val(ctx, c.paint);
    let capp = cache_val(ctx, c.app);
    ctx.obj_set_str(o, "memo", cmemo);
    ctx.obj_set_str(o, "paint", cpaint);
    ctx.obj_set_str(o, "app", capp);
    o
}

fn activity_obj(ctx: &mut HostCtx<'_>, activity: PerfActivity) -> Val {
    let act = ctx.new_object(3);
    let (kind, drawn_hz, unchanged_hz) = match activity {
        PerfActivity::Unknown => ("unknown", None, None),
        PerfActivity::Rest => ("rest", None, None),
        PerfActivity::Idle => ("idle", None, None),
        PerfActivity::Active { drawn_hz } => ("active", Some(drawn_hz), None),
        PerfActivity::PhantomWake { unchanged_hz } => ("phantomWake", None, Some(unchanged_hz)),
    };
    let kind_s = ctx.new_str(kind);
    ctx.obj_set_str(act, "kind", kind_s);
    set_opt_num(ctx, act, "drawnHz", drawn_hz);
    set_opt_num(ctx, act, "unchangedHz", unchanged_hz);
    act
}

fn latency_obj(ctx: &mut HostCtx<'_>, l: &LatencyMetrics) -> Val {
    let lat = ctx.new_object(11);
    let verdict_s = ctx.new_str(l.verdict.as_str());
    ctx.obj_set_str(lat, "count", Val::num(l.count as f64));
    ctx.obj_set_str(lat, "minimumSamples", Val::num(f64::from(l.minimum_samples)));
    ctx.obj_set_str(lat, "budgetMs", Val::num(l.budget_ms));
    ctx.obj_set_str(lat, "breaches", Val::num(l.breaches as f64));
    ctx.obj_set_str(lat, "verdict", verdict_s);
    set_opt_bin(ctx, lat, "p50", l.p50);
    set_opt_bin(ctx, lat, "p95", l.p95);
    set_opt_bin(ctx, lat, "p99", l.p99);
    set_opt_bin(ctx, lat, "p995", l.p995);
    set_opt_num(ctx, lat, "meanMs", l.mean_ms);
    set_opt_num(ctx, lat, "maxMs", l.max_ms);
    lat
}

fn set_seq(ctx: &mut HostCtx<'_>, o: Val, seq: u64) {
    let mut buf = [0u8; 20];
    let s = ctx.new_str(fmt_u64_stack(seq, &mut buf));
    ctx.obj_set_str(o, "seq", s);
}

fn point_fields(ctx: &mut HostCtx<'_>, o: Val, pt: &FramePoint) {
    set_seq(ctx, o, pt.seq);
    ctx.obj_set_str(o, "atMs", Val::num(pt.at_ms));
    set_opt_num(ctx, o, "workMs", pt.work_ms);
    set_opt_num(ctx, o, "inputToFrameMs", pt.input_to_frame_ms);
    set_opt_u64(ctx, o, "uiAllocBytes", pt.ui_alloc_bytes);
    set_opt_bin(ctx, o, "rollingP995", pt.rolling_p995);
}

fn frame_point_obj(ctx: &mut HostCtx<'_>, pt: &FramePoint) -> Val {
    let o = ctx.new_object(6);
    point_fields(ctx, o, pt);
    o
}

fn detail_obj(ctx: &mut HostCtx<'_>, d: &FrameDetail) -> Val {
    let o = ctx.new_object(7);
    point_fields(ctx, o, &d.point);
    let stages = d.stages.as_ref().map(|st| stages_obj(ctx, st, true, None));
    set_opt_val(ctx, o, "stages", stages);
    o
}

fn frame_summary_obj(
    ctx: &mut HostCtx<'_>,
    d: &FrameDetail,
    raw_largest_stage: Option<&'static str>,
) -> Val {
    let o = ctx.new_object(3);
    set_seq(ctx, o, d.point.seq);
    set_opt_num(ctx, o, "workMs", d.point.work_ms);
    let stages = d.stages.as_ref().map(|st| stages_obj(ctx, st, false, raw_largest_stage));
    set_opt_val(ctx, o, "stages", stages);
    o
}

fn mem_point_obj(ctx: &mut HostCtx<'_>, m: &MemoryPoint, alloc: Option<AllocatorStats>) -> Val {
    let o = ctx.new_object(10);
    ctx.obj_set_str(o, "atMs", Val::num(m.at_ms));
    set_opt_u64(ctx, o, "residentBytes", m.resident_bytes);
    set_opt_u64(ctx, o, "residentPeakBytes", m.resident_peak_bytes);
    set_opt_u64(ctx, o, "privateCommitBytes", m.private_commit_bytes);
    set_opt_u64(ctx, o, "anonymousResidentBytes", m.anonymous_resident_bytes);
    set_opt_u64(ctx, o, "footprintBytes", m.footprint_bytes);
    set_opt_u64(ctx, o, "footprintPeakBytes", m.footprint_peak_bytes);
    set_opt_i64(ctx, o, "heapLiveBytes", m.heap_live_bytes);
    set_opt_u64(ctx, o, "allocatorCommittedBytes", alloc.and_then(|a| a.committed_bytes));
    set_opt_u64(ctx, o, "allocatorReservedBytes", alloc.and_then(|a| a.reserved_bytes));
    o
}

fn rest_drop_i64(p: &ProcessMetrics) -> Option<i64> {
    p.last_rest_drop_bytes.and_then(|d| i64::try_from(d).ok())
}

const ALL_GROUPS: [(StageGroup, &str); 8] = [
    (StageGroup::Host, "host"),
    (StageGroup::View, "view"),
    (StageGroup::Layout, "layout"),
    (StageGroup::Text, "text"),
    (StageGroup::Paint, "paint"),
    (StageGroup::EncodeSubmit, "encodeSubmit"),
    (StageGroup::Pacing, "pacing"),
    (StageGroup::Other, "other"),
];

#[inline]
pub(super) fn dur_ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

pub(super) fn latency_from_hist(
    hist: &LatencyHistogram,
    minimum_samples: u16,
    verdict: VerdictKind,
) -> LatencyMetrics {
    LatencyMetrics {
        count: hist.len(),
        minimum_samples,
        budget_ms: dur_ms(hist.budget()),
        breaches: hist.breaches(),
        verdict,
        p50: hist.quantile(Quantile::P50).map(BinMetrics::from),
        p95: hist.quantile(Quantile::P95).map(BinMetrics::from),
        p99: hist.quantile(Quantile::P99).map(BinMetrics::from),
        p995: hist.quantile(Quantile::P995).map(BinMetrics::from),
        mean_ms: hist.mean().map(dur_ms),
        max_ms: hist.max().map(dur_ms),
    }
}

fn raw_group_map_val(ctx: &mut HostCtx<'_>, times: &StageTimes) -> Val {
    let mut pairs: [(&'static str, f64); 8] = [("", 0.0); 8];
    let mut len = 0usize;
    for (group, name) in ALL_GROUPS {
        let d = times.group(group);
        if !d.is_zero() {
            pairs[len] = (name, dur_ms(d));
            len += 1;
        }
    }
    let o = ctx.new_object(len);
    for &(k, v) in &pairs[..len] {
        ctx.obj_set_str(o, k, Val::num(v));
    }
    o
}

fn raw_stages_obj(ctx: &mut HostCtx<'_>, times: &StageTimes) -> Val {
    let mut exc_pairs: Vec<(&'static str, f64)> =
        times.iter().map(|(stage, dur)| (stage_name(stage), dur_ms(dur))).collect();
    if !times.other().is_zero() {
        exc_pairs.push(("other", dur_ms(times.other())));
    }
    let exc = ctx.new_object(exc_pairs.len());
    for (k, v) in exc_pairs {
        ctx.obj_set_str(exc, k, Val::num(v));
    }
    let grp = raw_group_map_val(ctx, times);
    let o = ctx.new_object(3);
    ctx.obj_set_str(o, "exclusiveMs", exc);
    ctx.obj_set_str(o, "groupMs", grp);
    set_opt_str(ctx, o, "largestWorkStage", times.largest_non_pacing_stage().map(stage_name));
    o
}

fn raw_point_fields(ctx: &mut HostCtx<'_>, o: Val, s: &FrameSample, origin: Instant) {
    set_seq(ctx, o, s.seq);
    ctx.obj_set_str(o, "atMs", Val::num(dur_ms(s.at.saturating_duration_since(origin))));
    set_opt_num(ctx, o, "workMs", s.work.map(dur_ms));
    set_opt_num(ctx, o, "inputToFrameMs", s.input_to_frame.map(dur_ms));
    if let Some(alloc) = s.ui_alloc {
        ctx.obj_set_str(o, "uiAllocBytes", Val::num(alloc.bytes as f64));
        ctx.obj_set_str(o, "uiAllocRequests", Val::num(alloc.requests as f64));
    }
    set_opt_bin(ctx, o, "rollingP995", s.rolling_p995.map(BinMetrics::from));
}

fn raw_frame_point_obj(ctx: &mut HostCtx<'_>, s: &FrameSample, origin: Instant) -> Val {
    let o = ctx.new_object(8);
    raw_point_fields(ctx, o, s, origin);
    let grp = s.stages.as_ref().map(|t| raw_group_map_val(ctx, t));
    set_opt_val(ctx, o, "groupMs", grp);
    o
}

fn raw_detail_obj(ctx: &mut HostCtx<'_>, s: &FrameSample, origin: Instant) -> Val {
    let o = ctx.new_object(8);
    raw_point_fields(ctx, o, s, origin);
    let st = s.stages.as_ref().map(|t| raw_stages_obj(ctx, t));
    set_opt_val(ctx, o, "stages", st);
    o
}

fn begin_window_obj(
    ctx: &mut HostCtx<'_>,
    cap: usize,
    revision: u64,
    observed: bool,
    capture: Capture,
    activity: PerfActivity,
    latency: &LatencyMetrics,
) -> Val {
    let (act, lat, cap_s) = (
        activity_obj(ctx, activity),
        latency_obj(ctx, latency),
        ctx.new_str(capture_str(capture)),
    );
    let win = ctx.new_object(cap);
    ctx.obj_set_str(win, "revision", Val::num(revision as f64));
    ctx.obj_set_str(win, "observed", Val::bool(observed));
    ctx.obj_set_str(win, "capture", cap_s);
    ctx.obj_set_str(win, "activity", act);
    ctx.obj_set_str(win, "latency", lat);
    win
}

#[allow(clippy::too_many_arguments)]
fn finish_window_obj(
    ctx: &mut HostCtx<'_>,
    win: Val,
    worst: Option<Val>,
    held_peak: Option<Val>,
    mean_stages: Option<Val>,
    eligible_stage_frames: usize,
    dominant_breach_stage: Option<FrameStage>,
    caches: CacheMetrics,
) -> Val {
    set_opt_val(ctx, win, "worst", worst);
    set_opt_val(ctx, win, "heldPeak", held_peak);
    set_opt_val(ctx, win, "meanStages", mean_stages);
    ctx.obj_set_str(win, "eligibleStageFrames", Val::num(eligible_stage_frames as f64));
    set_opt_str(ctx, win, "dominantBreachStage", dominant_breach_stage.map(stage_name));
    let caches_v = caches_obj(ctx, caches);
    ctx.obj_set_str(win, "caches", caches_v);
    win
}

fn live_window_js(
    ctx: &mut HostCtx<'_>,
    live: &WindowSnapshot<'_>,
    origin: Instant,
    revision: u64,
    observed: bool,
    minimum_samples: u16,
) -> Val {
    let latency = latency_from_hist(live.latency(), minimum_samples, VerdictKind::from(live.verdict()));
    let cs = live.cache_summary();
    let app = (0..rune_perf_monitor::APP_CACHE_SLOTS)
        .fold(CacheCounts::default(), |acc, slot| acc.saturating_add(live.app_cache(slot)));
    let caches = CacheMetrics { memo: cs.memo, paint: cs.paint, app };
    let frame_vals: Vec<Val> = live.frames().map(|s| raw_frame_point_obj(ctx, s, origin)).collect();
    let breach_vals: Vec<Val> =
        live.recent_breaches().map(|s| raw_detail_obj(ctx, s, origin)).collect();
    let (frames_arr, breaches_arr) = (ctx.new_array_from(&frame_vals), ctx.new_array_from(&breach_vals));
    let win = begin_window_obj(ctx, 13, revision, observed, live.capture(), live.activity(), &latency);
    ctx.obj_set_str(win, "frames", frames_arr);
    ctx.obj_set_str(win, "recentBreaches", breaches_arr);
    let worst = live.worst().map(|d| raw_detail_obj(ctx, d, origin));
    let held_peak = live.held_peak().map(|d| raw_detail_obj(ctx, d, origin));
    let mean_stages = live.mean_stages().map(|t| raw_stages_obj(ctx, &t));
    finish_window_obj(
        ctx, win, worst, held_peak, mean_stages,
        live.eligible_stage_frames(), live.dominant_breach_stage(), caches,
    )
}

#[cold]
#[inline(never)]
fn fallback_window_js(ctx: &mut HostCtx<'_>, snap: &PerfSnapshot) -> Val {
    let w = &*snap.window;
    let frame_vals: Vec<Val> = w.frames.iter().map(|pt| frame_point_obj(ctx, pt)).collect();
    let budget = w.latency.budget_ms;
    let mut breach_pts: Vec<&FramePoint> = w
        .frames
        .iter()
        .rev()
        .filter(|pt| pt.work_ms.is_some_and(|ms| ms.is_finite() && ms >= budget))
        .take(MAX_RECENT_BREACHES)
        .collect();
    breach_pts.reverse();
    let breach_vals: Vec<Val> = breach_pts.into_iter().map(|pt| frame_point_obj(ctx, pt)).collect();
    let (frames_arr, breaches_arr) = (ctx.new_array_from(&frame_vals), ctx.new_array_from(&breach_vals));
    let win = begin_window_obj(ctx, 13, w.revision, snap.window.observed, w.capture, w.activity, &w.latency);
    ctx.obj_set_str(win, "frames", frames_arr);
    ctx.obj_set_str(win, "recentBreaches", breaches_arr);
    let worst = w.worst.as_ref().map(|d| detail_obj(ctx, d));
    let held_peak = w.held_peak.as_ref().map(|d| detail_obj(ctx, d));
    let mean_stages = w.mean_stages.as_ref().map(|st| stages_obj(ctx, st, true, None));
    finish_window_obj(
        ctx, win, worst, held_peak, mean_stages,
        w.eligible_stage_frames, w.dominant_breach_stage, w.caches,
    )
}

fn build_root_js(
    ctx: &mut HostCtx<'_>,
    win: Val,
    p: &ProcessMetrics,
    payload_key: &str,
    payload: Option<Val>,
) -> Val {
    let proc_obj = ctx.new_object(6);
    let status_s = ctx.new_str(p.status.as_str());
    ctx.obj_set_str(proc_obj, "revision", Val::num(p.revision as f64));
    ctx.obj_set_str(proc_obj, "status", status_s);
    set_opt_val(ctx, proc_obj, payload_key, payload);
    set_opt_num(ctx, proc_obj, "rssBytesPerSecond", p.rss_slope_bytes_per_sec);
    set_opt_i64(ctx, proc_obj, "lastRestRssDropBytes", rest_drop_i64(p));
    set_opt_num(ctx, proc_obj, "lastRestReclaimAtMs", p.last_rest_reclaim_at_ms);
    let root = ctx.new_object(2);
    ctx.obj_set_str(root, "window", win);
    ctx.obj_set_str(root, "process", proc_obj);
    root
}

/// Serializes an immutable [`PerfSnapshot`] directly into a Psychoscript JS object (`contract.json` 1.16).
///
/// For live (non-seeded) windows, projects `window` atomically from the underlying
/// `WindowSnapshot` + shared `launch_origin()` so raw ungrouped `exclusiveMs`, `groupMs`,
/// `uiAllocRequests`, and `recentBreaches[].stages` stay in lockstep with `latency` and `worst`.
pub fn to_js_val(ctx: &mut HostCtx<'_>, snap: &PerfSnapshot) -> Val {
    let w = &*snap.window;
    let win = crate::plugin_host::cx::with_app(|app| {
        super::with_live_snapshot(app, |live, origin| {
            live_window_js(ctx, live, origin, w.revision, snap.window.observed, w.latency.minimum_samples)
        })
    })
    .flatten()
    .unwrap_or_else(|| fallback_window_js(ctx, snap));

    let p = &*snap.process;
    let last_idx = p.samples.len().checked_sub(1);
    let mem_vals: Vec<Val> = p
        .samples
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let alloc = (Some(i) == last_idx).then_some(snap.process.latest_allocator).flatten();
            mem_point_obj(ctx, m, alloc)
        })
        .collect();
    let mem_arr = ctx.new_array_from(&mem_vals);
    build_root_js(ctx, win, p, "samples", Some(mem_arr))
}

/// Serializes a compact scalar `PerfSummary` omitting `frames[]`, `recentBreaches[]`,
/// `exclusiveMs`, and `process.samples[]` (`contract.json` 1.19).
pub fn to_summary_js_val(ctx: &mut HostCtx<'_>, snap: &PerfSnapshot) -> Val {
    let w = &*snap.window;
    let ceil_ms = w.ceil_ms.unwrap_or_else(|| {
        compute_frame_ceil(&w.frames, w.latency.budget_ms as f32, w.latency.p995.map(|b| b.lower_ms as f32))
    });
    let win = begin_window_obj(ctx, 15, w.revision, snap.window.observed, w.capture, w.activity, &w.latency);
    ctx.obj_set_str(win, "ceilMs", Val::num(f64::from(ceil_ms)));
    ctx.obj_set_str(win, "hasFrames", Val::bool(w.has_frames()));
    set_opt_num(ctx, win, "meanAllocBytes", w.mean_alloc_bytes);
    set_opt_num(ctx, win, "latestInputMs", w.latest_input_ms);
    // Match `Diagnostics.Perf()` and `contract.json`: resolve exact ungrouped `FrameStage`
    // names (`"runtime"`, `"systemFontFallback"`, `"encode"`, ...) on live windows rather than
    // `StageBreakdown` group keys (`"host"`, `"encodeSubmit"`).
    let (worst_stage, peak_stage, mean_stage) = crate::plugin_host::cx::with_app(|app| {
        super::with_live_snapshot(app, |live, _| {
            let sample_stage = |sample: Option<&FrameSample>| {
                sample.and_then(|s| s.stages.as_ref()).and_then(StageTimes::largest_non_pacing_stage).map(stage_name)
            };
            (
                sample_stage(live.worst()),
                sample_stage(live.held_peak()),
                live.mean_stages().and_then(|t| t.largest_non_pacing_stage()).map(stage_name),
            )
        })
    })
    .flatten()
    .unwrap_or((None, None, None));
    let worst = w.worst.as_ref().map(|d| frame_summary_obj(ctx, d, worst_stage));
    let held_peak = w.held_peak.as_ref().map(|d| frame_summary_obj(ctx, d, peak_stage));
    let mean_stages = w.mean_stages.as_ref().map(|st| stages_obj(ctx, st, false, mean_stage));
    let win = finish_window_obj(
        ctx, win, worst, held_peak, mean_stages,
        w.eligible_stage_frames, w.dominant_breach_stage, w.caches,
    );
    let p = &*snap.process;
    let latest = p.samples.last().map(|m| mem_point_obj(ctx, m, snap.process.latest_allocator));
    build_root_js(ctx, win, p, "latest", latest)
}
