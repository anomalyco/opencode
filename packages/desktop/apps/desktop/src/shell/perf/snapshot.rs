//! Immutable published snapshot DTOs matching `contract.json` 1.16 (`PerfSnapshot`) and direct
//! Psychoscript `Val` serialization with zero intermediate JSON strings.

use std::time::Duration;

use opencode_plugin_runtime::js::{HostCtx, Val};
use rune::FrameStage;
use rune::time::Instant;
use rune_perf_monitor::{
    Activity, BinRange, BudgetVerdict, CacheCounts, Capture, FrameSample, Quantile, StageGroup,
    StageTimes, WindowSnapshot,
};

#[derive(Clone, Debug)]
pub struct PerfBin {
    pub lower_ms: f64,
    pub upper_exclusive_ms: Option<f64>,
}

impl From<BinRange> for PerfBin {
    fn from(r: BinRange) -> Self {
        Self {
            lower_ms: dur_ms(r.lower),
            upper_exclusive_ms: r.upper_exclusive.map(dur_ms),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerdictKind {
    Warming,
    Calm,
    Breach,
}

impl VerdictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warming => "warming",
            Self::Calm => "calm",
            Self::Breach => "breach",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PerfLatency {
    pub count: usize,
    pub minimum_samples: u16,
    pub budget_ms: f64,
    pub breaches: usize,
    pub verdict: VerdictKind,
    pub p50: Option<PerfBin>,
    pub p95: Option<PerfBin>,
    pub p99: Option<PerfBin>,
    pub p995: Option<PerfBin>,
    pub mean_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PerfActivity {
    Unknown,
    Rest,
    Idle,
    Active { drawn_hz: f64 },
    PhantomWake { unchanged_hz: f64 },
}

impl From<Activity> for PerfActivity {
    fn from(a: Activity) -> Self {
        match a {
            Activity::Unknown => Self::Unknown,
            Activity::Rest => Self::Rest,
            Activity::Idle => Self::Idle,
            Activity::Active { drawn_hz } => Self::Active { drawn_hz },
            Activity::PhantomWake { unchanged_hz } => Self::PhantomWake { unchanged_hz },
        }
    }
}

#[derive(Clone, Debug)]
pub struct PerfStages {
    pub exclusive_ms: Vec<(&'static str, f64)>,
    pub group_ms: Vec<(&'static str, f64)>,
    pub largest_work_stage: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PerfCacheCounts {
    pub hits: u64,
    pub misses: u64,
    pub hit_rate: Option<f64>,
}

impl From<CacheCounts> for PerfCacheCounts {
    fn from(c: CacheCounts) -> Self {
        Self { hits: c.hits, misses: c.misses, hit_rate: c.hit_rate() }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PerfCaches {
    pub memo: PerfCacheCounts,
    pub paint: PerfCacheCounts,
    pub app: PerfCacheCounts,
}

#[derive(Clone, Debug)]
pub struct PerfPoint {
    pub seq: u64,
    pub at_ms: f64,
    pub work_ms: Option<f64>,
    pub input_to_frame_ms: Option<f64>,
    pub ui_alloc_bytes: Option<u64>,
    pub rolling_p995: Option<PerfBin>,
}

#[derive(Clone, Debug)]
pub struct PerfFrameDetail {
    pub point: PerfPoint,
    pub stages: Option<PerfStages>,
}

#[derive(Clone, Debug)]
pub struct PerfWindow {
    pub revision: u64,
    pub observed: bool,
    pub capture: Capture,
    pub activity: PerfActivity,
    pub latency: PerfLatency,
    pub frames: Vec<PerfPoint>,
    pub recent_breaches: Vec<PerfFrameDetail>,
    pub worst: Option<PerfFrameDetail>,
    pub held_peak: Option<PerfFrameDetail>,
    pub mean_stages: Option<PerfStages>,
    pub eligible_stage_frames: usize,
    pub dominant_breach_stage: Option<&'static str>,
    pub caches: PerfCaches,
    /// Hysteresis-smoothed Y-axis ceiling from live `CeilState`; `None` for `Seeded`/empty scenes.
    pub ceil_ms: Option<f32>,
    /// Inline scalar frame aggregates for summary-only live publishes where `frames` is omitted.
    pub frame_summary: Option<FrameSummary>,
}

impl PerfWindow {
    /// True when at least one drawn frame exists (whether `frames[]` is materialized or summarized).
    #[inline]
    pub fn has_frames(&self) -> bool {
        self.latency.count > 0
            || !self.frames.is_empty()
            || self.frame_summary.is_some_and(|fs| fs.has_frames)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessStatus {
    Waiting,
    Available,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Unsupported,
}

impl ProcessStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Available => "available",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PerfMemoryPoint {
    pub at_ms: f64,
    pub resident_bytes: Option<u64>,
    pub resident_peak_bytes: Option<u64>,
    pub private_commit_bytes: Option<u64>,
    pub anonymous_resident_bytes: Option<u64>,
    pub footprint_bytes: Option<u64>,
    pub footprint_peak_bytes: Option<u64>,
    pub heap_live_bytes: Option<i64>,
    /// Live `mimalloc` arena committed bytes (Windows native only; `None` on Unix release where
    /// `madvise` purges leave `committed.current` undecremented, `wasm32`, and seeded scenes).
    pub allocator_committed_bytes: Option<u64>,
    /// Live `mimalloc` arena reserved bytes (native mimalloc builds only; `None` on `wasm32` and
    /// seeded scenes).
    pub allocator_reserved_bytes: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct PerfProcess {
    pub revision: u64,
    pub status: ProcessStatus,
    pub samples: Vec<PerfMemoryPoint>,
    pub rss_bytes_per_second: Option<f64>,
    pub last_rest_rss_drop_bytes: Option<i64>,
    pub last_rest_reclaim_at_ms: Option<f64>,
}

impl PerfProcess {
    pub fn empty() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self::unsupported()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                revision: 0,
                status: ProcessStatus::Waiting,
                samples: Vec::new(),
                rss_bytes_per_second: None,
                last_rest_rss_drop_bytes: None,
                last_rest_reclaim_at_ms: None,
            }
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn unsupported() -> Self {
        Self {
            revision: 0,
            status: ProcessStatus::Unsupported,
            samples: Vec::new(),
            rss_bytes_per_second: None,
            last_rest_rss_drop_bytes: None,
            last_rest_reclaim_at_ms: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PerfSnapshot {
    pub window: PerfWindow,
    pub process: PerfProcess,
}

impl PerfSnapshot {
    /// Honest empty snapshot for a fresh window whose `PERF` slot has never been initialized.
    pub fn empty(budget: Duration, minimum_samples: u16) -> Self {
        Self {
            window: PerfWindow {
                revision: 0,
                observed: false,
                capture: Capture::Live,
                activity: PerfActivity::Unknown,
                latency: PerfLatency {
                    count: 0,
                    minimum_samples,
                    budget_ms: dur_ms(budget),
                    breaches: 0,
                    verdict: VerdictKind::Warming,
                    p50: None,
                    p95: None,
                    p99: None,
                    p995: None,
                    mean_ms: None,
                    max_ms: None,
                },
                frames: Vec::new(),
                recent_breaches: Vec::new(),
                worst: None,
                held_peak: None,
                mean_stages: None,
                eligible_stage_frames: 0,
                dominant_breach_stage: None,
                caches: PerfCaches::default(),
                ceil_ms: None,
                frame_summary: None,
            },
            process: PerfProcess::empty(),
        }
    }
}

#[inline]
pub fn dur_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

pub fn capture_str(c: Capture) -> &'static str {
    match c {
        Capture::Live => "live",
        Capture::ArmedTrigger => "armed",
        Capture::Frozen => "frozen",
    }
}

pub fn stage_name(s: FrameStage) -> &'static str {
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
        _ => "other",
    }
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

pub fn project_groups(times: &StageTimes) -> Vec<(&'static str, f64)> {
    let mut out = Vec::with_capacity(8);
    for (group, name) in ALL_GROUPS {
        let d = times.group(group);
        if !d.is_zero() {
            out.push((name, dur_ms(d)));
        }
    }
    out
}

pub fn project_stages(times: &StageTimes) -> PerfStages {
    let mut exclusive_ms: Vec<(&'static str, f64)> = times
        .iter()
        .map(|(stage, dur)| (stage_name(stage), dur_ms(dur)))
        .collect();
    if !times.other().is_zero() {
        exclusive_ms.push(("other", dur_ms(times.other())));
    }
    PerfStages {
        exclusive_ms,
        group_ms: project_groups(times),
        largest_work_stage: times.largest_non_pacing_stage().map(stage_name),
    }
}

fn project_point(s: &FrameSample, origin: Instant) -> PerfPoint {
    PerfPoint {
        seq: s.seq,
        at_ms: s.at.saturating_duration_since(origin).as_secs_f64() * 1000.0,
        work_ms: s.work.map(dur_ms),
        input_to_frame_ms: s.input_to_frame.map(dur_ms),
        ui_alloc_bytes: s.ui_alloc.map(|a| a.bytes),
        rolling_p995: s.rolling_p995.map(PerfBin::from),
    }
}

fn project_detail(s: &FrameSample, origin: Instant) -> PerfFrameDetail {
    PerfFrameDetail {
        point: project_point(s, origin),
        stages: s.stages.as_ref().map(project_stages),
    }
}

/// Allocation-free scalar frame aggregates stored inline on summary-only live [`PerfWindow`]s.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameSummary {
    pub has_frames: bool,
    pub mean_alloc_bytes: Option<f64>,
    pub latest_input_ms: Option<f64>,
}

/// Projects a scalar [`PerfWindow`] omitting unused `frames[]` and `recent_breaches[]` `Vec`s,
/// computing `hasFrames`, `meanAllocBytes`, `latestInputMs`, and `worst` in one allocation-free
/// pass (`Diagnostics.Perf()` re-reads atomically from `WindowMonitor` on demand).
pub fn project_window_summary(
    snap: &WindowSnapshot<'_>, revision: u64, observed: bool, minimum_samples: u16, origin: Instant, ceil_ms: Option<f32>,
) -> PerfWindow {
    let hist = snap.latency();
    let verdict = match snap.verdict() {
        BudgetVerdict::Warming { .. } => VerdictKind::Warming,
        BudgetVerdict::Calm => VerdictKind::Calm,
        BudgetVerdict::Breach => VerdictKind::Breach,
    };
    let latency = PerfLatency {
        count: hist.len(), minimum_samples, budget_ms: dur_ms(hist.budget()), breaches: hist.breaches(), verdict,
        p50: hist.quantile(Quantile::P50).map(PerfBin::from), p95: hist.quantile(Quantile::P95).map(PerfBin::from),
        p99: hist.quantile(Quantile::P99).map(PerfBin::from), p995: hist.quantile(Quantile::P995).map(PerfBin::from),
        mean_ms: hist.mean().map(dur_ms), max_ms: hist.max().map(dur_ms),
    };
    let cs = snap.cache_summary();
    let caches = PerfCaches { memo: cs.memo.into(), paint: cs.paint.into(), app: snap.app_cache(0).into() };
    let (mut has_frames, mut alloc_sum, mut alloc_count) = (false, 0u128, 0u64);
    let (mut latest_input_ms, mut worst_sample): (Option<f64>, Option<(&FrameSample, Duration)>) = (None, None);
    for s in snap.frames() {
        has_frames = true;
        if let Some(a) = s.ui_alloc { alloc_sum += u128::from(a.bytes); alloc_count += 1; }
        if let Some(ms) = s.input_to_frame.map(dur_ms).filter(|v| v.is_finite()) { latest_input_ms = Some(ms); }
        if let Some(w) = s.work && worst_sample.is_none_or(|(_, prev)| w > prev) { worst_sample = Some((s, w)); }
    }
    let summary = FrameSummary {
        has_frames,
        mean_alloc_bytes: (alloc_count > 0).then(|| (alloc_sum as f64) / (alloc_count as f64)),
        latest_input_ms,
    };
    PerfWindow {
        revision, observed, capture: snap.capture(), activity: snap.activity().into(), latency,
        frames: Vec::new(), recent_breaches: Vec::new(),
        worst: worst_sample.map(|(s, _)| project_detail(s, origin)),
        held_peak: snap.held_peak().map(|s| project_detail(s, origin)),
        mean_stages: snap.mean_stages().as_ref().map(project_stages),
        eligible_stage_frames: snap.eligible_stage_frames(),
        dominant_breach_stage: snap.dominant_breach_stage().map(stage_name),
        caches, ceil_ms, frame_summary: Some(summary),
    }
}

// ---- Direct Psychoscript `Val` marshaling (no intermediate JSON) ------------------------------
//
// Optional contract fields (`field?: T` in `contract.json` / `plugins/opencode.d.ts`) are omitted
// when `None` instead of written as `null` so runtime objects match the generated TS types.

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

fn bin_obj(ctx: &mut HostCtx<'_>, b: &PerfBin) -> Val {
    let o = ctx.new_object(2);
    ctx.obj_set_str(o, "lowerMs", Val::num(b.lower_ms));
    set_opt_num(ctx, o, "upperExclusiveMs", b.upper_exclusive_ms);
    o
}

#[inline]
fn set_opt_bin(ctx: &mut HostCtx<'_>, o: Val, key: &str, bin: Option<&PerfBin>) {
    if let Some(b) = bin {
        let v = bin_obj(ctx, b);
        ctx.obj_set_str(o, key, v);
    }
}

fn map_val(ctx: &mut HostCtx<'_>, pairs: &[(&'static str, f64)]) -> Val {
    let o = ctx.new_object(pairs.len());
    for &(k, v) in pairs {
        ctx.obj_set_str(o, k, Val::num(v));
    }
    o
}

fn stages_obj(ctx: &mut HostCtx<'_>, st: &PerfStages) -> Val {
    let o = ctx.new_object(3);
    let exc = map_val(ctx, &st.exclusive_ms);
    let grp = map_val(ctx, &st.group_ms);
    ctx.obj_set_str(o, "exclusiveMs", exc);
    ctx.obj_set_str(o, "groupMs", grp);
    set_opt_str(ctx, o, "largestWorkStage", st.largest_work_stage);
    o
}

fn cache_val(ctx: &mut HostCtx<'_>, c: PerfCacheCounts) -> Val {
    let o = ctx.new_object(3);
    ctx.obj_set_str(o, "hits", Val::num(c.hits as f64));
    ctx.obj_set_str(o, "misses", Val::num(c.misses as f64));
    set_opt_num(ctx, o, "hitRate", c.hit_rate);
    o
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

fn point_fields(ctx: &mut HostCtx<'_>, o: Val, pt: &PerfPoint) {
    let mut seq_buf = [0u8; 20];
    let seq = ctx.new_str(fmt_u64_stack(pt.seq, &mut seq_buf));
    ctx.obj_set_str(o, "seq", seq);
    ctx.obj_set_str(o, "atMs", Val::num(pt.at_ms));
    set_opt_num(ctx, o, "workMs", pt.work_ms);
    set_opt_num(ctx, o, "inputToFrameMs", pt.input_to_frame_ms);
    set_opt_u64(ctx, o, "uiAllocBytes", pt.ui_alloc_bytes);
    set_opt_bin(ctx, o, "rollingP995", pt.rolling_p995.as_ref());
}

fn detail_obj(ctx: &mut HostCtx<'_>, d: &PerfFrameDetail) -> Val {
    let o = ctx.new_object(7);
    point_fields(ctx, o, &d.point);
    if let Some(st) = d.stages.as_ref() {
        let v = stages_obj(ctx, st);
        ctx.obj_set_str(o, "stages", v);
    }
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

fn latency_obj(ctx: &mut HostCtx<'_>, l: &PerfLatency) -> Val {
    let lat = ctx.new_object(11);
    let verdict_s = ctx.new_str(l.verdict.as_str());
    ctx.obj_set_str(lat, "count", Val::num(l.count as f64));
    ctx.obj_set_str(lat, "minimumSamples", Val::num(f64::from(l.minimum_samples)));
    ctx.obj_set_str(lat, "budgetMs", Val::num(l.budget_ms));
    ctx.obj_set_str(lat, "breaches", Val::num(l.breaches as f64));
    ctx.obj_set_str(lat, "verdict", verdict_s);
    set_opt_bin(ctx, lat, "p50", l.p50.as_ref());
    set_opt_bin(ctx, lat, "p95", l.p95.as_ref());
    set_opt_bin(ctx, lat, "p99", l.p99.as_ref());
    set_opt_bin(ctx, lat, "p995", l.p995.as_ref());
    set_opt_num(ctx, lat, "meanMs", l.mean_ms);
    set_opt_num(ctx, lat, "maxMs", l.max_ms);
    lat
}

fn caches_obj(ctx: &mut HostCtx<'_>, c: PerfCaches) -> Val {
    let caches = ctx.new_object(3);
    let cmemo = cache_val(ctx, c.memo);
    let cpaint = cache_val(ctx, c.paint);
    let capp = cache_val(ctx, c.app);
    ctx.obj_set_str(caches, "memo", cmemo);
    ctx.obj_set_str(caches, "paint", cpaint);
    ctx.obj_set_str(caches, "app", capp);
    caches
}

fn mem_point_obj(ctx: &mut HostCtx<'_>, m: &PerfMemoryPoint) -> Val {
    let o = ctx.new_object(10);
    ctx.obj_set_str(o, "atMs", Val::num(m.at_ms));
    set_opt_u64(ctx, o, "residentBytes", m.resident_bytes);
    set_opt_u64(ctx, o, "residentPeakBytes", m.resident_peak_bytes);
    set_opt_u64(ctx, o, "privateCommitBytes", m.private_commit_bytes);
    set_opt_u64(ctx, o, "anonymousResidentBytes", m.anonymous_resident_bytes);
    set_opt_u64(ctx, o, "footprintBytes", m.footprint_bytes);
    set_opt_u64(ctx, o, "footprintPeakBytes", m.footprint_peak_bytes);
    set_opt_i64(ctx, o, "heapLiveBytes", m.heap_live_bytes);
    set_opt_u64(ctx, o, "allocatorCommittedBytes", m.allocator_committed_bytes);
    set_opt_u64(ctx, o, "allocatorReservedBytes", m.allocator_reserved_bytes);
    o
}

fn stage_groups_obj(ctx: &mut HostCtx<'_>, st: &PerfStages) -> Val {
    let o = ctx.new_object(2);
    let grp = map_val(ctx, &st.group_ms);
    ctx.obj_set_str(o, "groupMs", grp);
    set_opt_str(ctx, o, "largestWorkStage", st.largest_work_stage);
    o
}

fn frame_summary_obj(ctx: &mut HostCtx<'_>, d: &PerfFrameDetail) -> Val {
    let o = ctx.new_object(3);
    let mut seq_buf = [0u8; 20];
    let seq = ctx.new_str(fmt_u64_stack(d.point.seq, &mut seq_buf));
    ctx.obj_set_str(o, "seq", seq);
    set_opt_num(ctx, o, "workMs", d.point.work_ms);
    if let Some(st) = d.stages.as_ref() {
        let v = stage_groups_obj(ctx, st);
        ctx.obj_set_str(o, "stages", v);
    }
    o
}

fn write_window_js(ctx: &mut HostCtx<'_>, w: &PerfWindow, frames_arr: Val, breaches_arr: Val) -> Val {
    let (act, lat, caches) = (activity_obj(ctx, w.activity), latency_obj(ctx, &w.latency), caches_obj(ctx, w.caches));
    let (win, cap_s) = (ctx.new_object(13), ctx.new_str(capture_str(w.capture)));
    ctx.obj_set_str(win, "revision", Val::num(w.revision as f64));
    ctx.obj_set_str(win, "observed", Val::bool(w.observed));
    ctx.obj_set_str(win, "capture", cap_s);
    ctx.obj_set_str(win, "activity", act);
    ctx.obj_set_str(win, "latency", lat);
    ctx.obj_set_str(win, "frames", frames_arr);
    ctx.obj_set_str(win, "recentBreaches", breaches_arr);
    if let Some(d) = w.worst.as_ref() { let v = detail_obj(ctx, d); ctx.obj_set_str(win, "worst", v); }
    if let Some(d) = w.held_peak.as_ref() { let v = detail_obj(ctx, d); ctx.obj_set_str(win, "heldPeak", v); }
    if let Some(st) = w.mean_stages.as_ref() { let v = stages_obj(ctx, st); ctx.obj_set_str(win, "meanStages", v); }
    ctx.obj_set_str(win, "eligibleStageFrames", Val::num(w.eligible_stage_frames as f64));
    set_opt_str(ctx, win, "dominantBreachStage", w.dominant_breach_stage);
    ctx.obj_set_str(win, "caches", caches);
    win
}

/// Serializes an immutable [`PerfSnapshot`] directly into a Psychoscript JS object.
/// For summary-only live windows (`frames` omitted), projects both scalars and history arrays
/// atomically from a single borrowed `WindowSnapshot` so `frames[]` never disagrees with `latency`/`worst`.
pub fn to_js_val(ctx: &mut HostCtx<'_>, snap: &PerfSnapshot) -> Val {
    let w = &snap.window;
    let win = if w.frames.is_empty() && w.frame_summary.is_some() {
        crate::plugin_host::cx::with_app(|app| {
            super::with_live_snapshot(app, |live, origin| {
                let live_win = project_window_summary(live, w.revision, w.observed, w.latency.minimum_samples, origin, w.ceil_ms);
                let fvs: Vec<Val> = live.frames().map(|s| {
                    let (pt, o) = (project_point(s, origin), ctx.new_object(6));
                    point_fields(ctx, o, &pt);
                    o
                }).collect();
                let bvs: Vec<Val> = live.recent_breaches().map(|s| detail_obj(ctx, &project_detail(s, origin))).collect();
                let (fa, ba) = (ctx.new_array_from(&fvs), ctx.new_array_from(&bvs));
                write_window_js(ctx, &live_win, fa, ba)
            })
        })
        .flatten()
        .unwrap_or_else(|| {
            let (empty_f, empty_b) = (ctx.new_array_from(&[]), ctx.new_array_from(&[]));
            write_window_js(ctx, w, empty_f, empty_b)
        })
    } else {
        let fvs: Vec<Val> = w.frames.iter().map(|pt| {
            let o = ctx.new_object(6);
            point_fields(ctx, o, pt);
            o
        }).collect();
        let bvs: Vec<Val> = w.recent_breaches.iter().map(|d| detail_obj(ctx, d)).collect();
        let (fa, ba) = (ctx.new_array_from(&fvs), ctx.new_array_from(&bvs));
        write_window_js(ctx, w, fa, ba)
    };

    let p = &snap.process;
    let mem_vals: Vec<Val> = p.samples.iter().map(|m| mem_point_obj(ctx, m)).collect();
    let mem_arr = ctx.new_array_from(&mem_vals);
    let proc_obj = ctx.new_object(6);
    let status_s = ctx.new_str(p.status.as_str());
    ctx.obj_set_str(proc_obj, "revision", Val::num(p.revision as f64));
    ctx.obj_set_str(proc_obj, "status", status_s);
    ctx.obj_set_str(proc_obj, "samples", mem_arr);
    set_opt_num(ctx, proc_obj, "rssBytesPerSecond", p.rss_bytes_per_second);
    set_opt_i64(ctx, proc_obj, "lastRestRssDropBytes", p.last_rest_rss_drop_bytes);
    set_opt_num(ctx, proc_obj, "lastRestReclaimAtMs", p.last_rest_reclaim_at_ms);

    let root = ctx.new_object(2);
    ctx.obj_set_str(root, "window", win);
    ctx.obj_set_str(root, "process", proc_obj);
    root
}

/// Serializes a compact scalar `PerfSummary` omitting `frames[]`, `recentBreaches[]`, per-stage
/// `exclusiveMs` maps, and `process.samples[]` for low-allocation 4 Hz polling with `ui.perfChart`.
pub fn to_summary_js_val(ctx: &mut HostCtx<'_>, snap: &PerfSnapshot) -> Val {
    let w = &snap.window;
    let act = activity_obj(ctx, w.activity);
    let lat = latency_obj(ctx, &w.latency);
    let caches = caches_obj(ctx, w.caches);
    let ceil_ms = w.ceil_ms.unwrap_or_else(|| {
        super::charts::compute_frame_ceil(
            &w.frames,
            w.latency.budget_ms as f32,
            w.latency.p995.as_ref().map(|b| b.lower_ms as f32),
        )
    });
    let (has_frames, mean_alloc_bytes, latest_input_ms) = if let Some(fs) = w.frame_summary {
        (w.has_frames(), fs.mean_alloc_bytes, fs.latest_input_ms)
    } else if w.frames.is_empty() {
        (w.latency.count > 0, None, None)
    } else {
        let (mut alloc_sum, mut alloc_count) = (0u128, 0u64);
        for pt in &w.frames {
            if let Some(b) = pt.ui_alloc_bytes { alloc_sum += u128::from(b); alloc_count += 1; }
        }
        let mean = (alloc_count > 0).then(|| (alloc_sum as f64) / (alloc_count as f64));
        let input = w.frames.iter().rev().find_map(|pt| pt.input_to_frame_ms.filter(|v| v.is_finite()));
        (true, mean, input)
    };

    let win = ctx.new_object(15);
    let cap_s = ctx.new_str(capture_str(w.capture));
    ctx.obj_set_str(win, "revision", Val::num(w.revision as f64));
    ctx.obj_set_str(win, "observed", Val::bool(w.observed));
    ctx.obj_set_str(win, "capture", cap_s);
    ctx.obj_set_str(win, "activity", act);
    ctx.obj_set_str(win, "latency", lat);
    ctx.obj_set_str(win, "ceilMs", Val::num(f64::from(ceil_ms)));
    ctx.obj_set_str(win, "hasFrames", Val::bool(has_frames));
    set_opt_num(ctx, win, "meanAllocBytes", mean_alloc_bytes);
    set_opt_num(ctx, win, "latestInputMs", latest_input_ms);
    if let Some(d) = w.worst.as_ref() {
        let v = frame_summary_obj(ctx, d);
        ctx.obj_set_str(win, "worst", v);
    }
    if let Some(d) = w.held_peak.as_ref() {
        let v = frame_summary_obj(ctx, d);
        ctx.obj_set_str(win, "heldPeak", v);
    }
    if let Some(st) = w.mean_stages.as_ref() {
        let v = stage_groups_obj(ctx, st);
        ctx.obj_set_str(win, "meanStages", v);
    }
    ctx.obj_set_str(win, "eligibleStageFrames", Val::num(w.eligible_stage_frames as f64));
    set_opt_str(ctx, win, "dominantBreachStage", w.dominant_breach_stage);
    ctx.obj_set_str(win, "caches", caches);

    let p = &snap.process;
    let proc_obj = ctx.new_object(6);
    let status_s = ctx.new_str(p.status.as_str());
    ctx.obj_set_str(proc_obj, "revision", Val::num(p.revision as f64));
    ctx.obj_set_str(proc_obj, "status", status_s);
    if let Some(m) = p.samples.last() {
        let v = mem_point_obj(ctx, m);
        ctx.obj_set_str(proc_obj, "latest", v);
    }
    set_opt_num(ctx, proc_obj, "rssBytesPerSecond", p.rss_bytes_per_second);
    set_opt_i64(ctx, proc_obj, "lastRestRssDropBytes", p.last_rest_rss_drop_bytes);
    set_opt_num(ctx, proc_obj, "lastRestReclaimAtMs", p.last_rest_reclaim_at_ms);

    let root = ctx.new_object(2);
    ctx.obj_set_str(root, "window", win);
    ctx.obj_set_str(root, "process", proc_obj);
    root
}