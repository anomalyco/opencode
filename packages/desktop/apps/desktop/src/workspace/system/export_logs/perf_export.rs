//! Always-on structured performance snapshot (`perf.json`) for `Export Logs`.
//!
//! Reads only existing public, read-only host APIs (`procwatch::usage`, `procwatch::alloc::heap`,
//! `WindowHandle::{surface_stats, residency_sample, gpu_resource_usage}`, `rune::marks`, and
//! `crate::shell::perf::snapshot_for_window`) without starting sampling leases or mutating perf
//! panel state.

use rune::present::{PoseRejectReason, PoseTelemetry};
use rune::render::residency::{
    GpuResourceBytes, GpuResourceUsage, LayerSurfacePools, OwnerResidency, ResidencySample,
    WindowResidency,
};
use rune::render::residency_ledger_snapshot;
use rune::{FrameStage, Pacing, SurfaceCounts, SurfaceStats, Tracked};
use rune_perf_monitor::ui::{
    BinMetrics, CacheMetrics, FrameDetail, FramePoint, LatencyMetrics, MemoryPoint, ProcessMetrics,
    StageBreakdown, WindowMetrics, launch_origin,
};
use rune_perf_monitor::{Activity, CacheCounts, FastPathsReport, Readiness, STAGE_NAMES};
use serde_json::{Map, Value, json};

use crate::App;
use crate::shell::perf;

const MAX_EXPORTED_FRAMES: usize = 120;
const MAX_EXPORTED_MEM_SAMPLES: usize = 120;

const ALL_POSE_REJECT_REASONS: [PoseRejectReason; PoseRejectReason::COUNT] = [
    PoseRejectReason::NoArmedLayer,
    PoseRejectReason::MultipleRetainedLayers,
    PoseRejectReason::NonDirectCompositing,
    PoseRejectReason::OutsidePaintedCoverage,
    PoseRejectReason::AmbiguousOuterClip,
    PoseRejectReason::FractionalOuterClip,
    PoseRejectReason::EnclosingLayer,
    PoseRejectReason::InnerLayersOrEffects,
    PoseRejectReason::ResourceBudgetExceeded,
    PoseRejectReason::UnrelatedDirtyOrCommit,
    PoseRejectReason::ScrollChainHandoff,
    PoseRejectReason::UnsupportedSubtree,
    PoseRejectReason::GenerationMismatch,
    PoseRejectReason::ViewportOrDpiChanged,
    PoseRejectReason::AtlasOrBindingChanged,
    PoseRejectReason::CompositorOrEffectPass,
    PoseRejectReason::PostCompositeOverlay,
    PoseRejectReason::SurfaceOrDeviceLost,
    PoseRejectReason::SubmitFailed,
    PoseRejectReason::EmptyOrClippedOut,
    PoseRejectReason::DragOrResizeActive,
    PoseRejectReason::WheelHandlerOrModifier,
];

/// Captures an always-populated, privacy-safe performance snapshot for `perf.json`.
///
/// The returned `Value` still runs through [`super::redact::Redactor::redact_json`] off the UI
/// thread before being written into the archive.
pub(super) fn build_perf_json_with(app: &App, iso: &str, snap: &perf::snapshot::PerfSnapshot) -> Value {
    let usage = procwatch::usage();
    let heap = procwatch::alloc::heap();
    let uptime_secs = finite(launch_origin().elapsed().as_secs_f64());
    let logical_cpus = std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get);

    let win_id = Tracked::untracked(&app.window).id.clone();
    let handle = crate::windows::handle(&win_id);
    let surface_stats = handle.as_ref().map(|h| h.surface_stats());
    let residency = handle.as_ref().and_then(|h| h.residency_sample());
    let gpu_resources = handle.as_ref().and_then(|h| h.gpu_resource_usage());
    let window_failure = handle.as_ref().and_then(|h| h.failure());

    let display_hz = app
        .kernel
        .slots
        .try_untracked(&crate::app::DISPLAY_HZ)
        .and_then(|d| d.0.get());
    let plugins = Tracked::untracked(&app.plugins);
    let tab_count = Tracked::untracked(&app.tabs).len();

    let pub_version = perf::pub_version(app);
    let panel_open = perf::active_edge(app).is_some();
    let has_window_metrics = snap.window.observed || snap.window.has_frames();
    let has_process_metrics = snap.process.revision > 0 || !snap.process.samples.is_empty();

    json!({
        "schema": "opencode.export.perf.v1",
        "capturedAt": iso,
        "process": {
            "uptimeSecs": uptime_secs,
            "logicalCpus": logical_cpus,
            "footprintBytes": usage.footprint,
            "footprintPeakBytes": usage.footprint_peak,
            "residentBytes": usage.resident,
            "residentPeakBytes": usage.resident_peak,
            "privateCommitBytes": usage.private_commit,
            "anonymousResidentBytes": usage.anonymous_resident,
            "openFds": usage.fds,
            "cpuSecs": usage.cpu_time.and_then(|d| finite(d.as_secs_f64())),
            "heap": heap.map(heap_json),
        },
        "window": {
            "windowCount": crate::windows::host_window_count(),
            "tabCount": tab_count,
            "scaleFactor": crate::windows::view_scale(app),
            "displayHz": display_hz,
            "pluginSurfaceMemo": {
                "hits": plugins.hits.get(),
                "renders": plugins.renders.get(),
            },
            "surfaceStats": surface_stats.as_ref().map(surface_stats_json),
            "residency": residency.as_ref().map(residency_sample_json),
            "residencyLedger": ledger_json(),
            "gpuResources": gpu_resources.as_ref().map(gpu_resources_json),
            "failure": window_failure,
        },
        "marks": marks_json(),
        "perfMonitor": {
            "panelOpen": panel_open,
            "perf_panel_observed": snap.window.observed,
            "has_frames": snap.window.has_frames(),
            "pubVersion": pub_version,
            "windowMetrics": has_window_metrics.then(|| {
                window_metrics_json(
                    &snap.window,
                    snap.window.pose_telemetry,
                    snap.window.fast_paths.as_deref(),
                )
            }),
            "processMetrics": has_process_metrics.then(|| process_metrics_json(&snap.process)),
        },
    })
}

pub(super) fn pacing_str(pacing: Pacing) -> String {
    match pacing {
        Pacing::Idle => "idle".to_owned(),
        Pacing::DisplayLink => "display_link".to_owned(),
        Pacing::Unpaced => "unpaced".to_owned(),
        Pacing::Vsync => "vsync".to_owned(),
        Pacing::Failed(code) => format!("failed({code})"),
        _ => "other".to_owned(),
    }
}

fn finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

fn finite_opt(v: Option<f64>) -> Option<f64> {
    v.filter(|n| n.is_finite())
}

fn heap_json(h: procwatch::alloc::Heap) -> Value {
    let tags: Map<String, Value> =
        h.tags.into_iter().map(|(name, bytes)| (name.to_owned(), json!(bytes))).collect();
    json!({
        "liveBytes": h.live,
        "peakBytes": h.peak,
        "allocations": h.allocations,
        "largestBytes": h.largest,
        "bigLiveBytes": h.big_live,
        "bigBlocks": h.big_blocks,
        "tags": tags,
    })
}

fn surface_counts_json(c: &SurfaceCounts) -> Value {
    json!({
        "redraws": c.redraws,
        "unpaced": c.unpaced,
        "presents": c.presents,
        "skipped": c.skipped,
        "occluded": c.occluded,
        "timeouts": c.timeouts,
        "outdated": c.outdated,
        "failed": c.failed(),
        "turns": c.turns,
        "wakes": c.wakes,
        "configures": c.configures,
    })
}

fn surface_stats_json(s: &SurfaceStats) -> Value {
    json!({
        "pacing": pacing_str(s.pacing),
        "totals": surface_counts_json(&s.totals),
        "perSecond": surface_counts_json(&s.per_second),
    })
}

fn owner_residency_json(r: OwnerResidency) -> Value {
    json!({
        "allocatedBytes": r.allocated_bytes,
        "usedBytes": r.used_bytes,
        "pinnedBytes": r.pinned_bytes,
        "evictableBytes": r.evictable_bytes,
        "inFlightBytes": r.in_flight_bytes,
        "allocations": r.allocations,
    })
}

fn window_residency_json(res: WindowResidency) -> Value {
    let mut owners = Map::new();
    for (owner, r) in res.iter() {
        if r.allocated_bytes == 0 && r.allocations == 0 {
            continue;
        }
        owners.insert(
            owner.as_str().to_owned(),
            json!({
                "domain": owner.domain().as_str(),
                "allocatedBytes": r.allocated_bytes,
                "usedBytes": r.used_bytes,
                "pinnedBytes": r.pinned_bytes,
                "evictableBytes": r.evictable_bytes,
                "inFlightBytes": r.in_flight_bytes,
                "allocations": r.allocations,
            }),
        );
    }
    json!({
        "deviceEpoch": res.device_epoch,
        "gpuLogical": owner_residency_json(res.gpu_logical_totals()),
        "cpuHeap": owner_residency_json(res.cpu_heap_totals()),
        "owners": owners,
    })
}

fn layer_pools_json(pools: &LayerSurfacePools) -> Value {
    let mut out = Map::new();
    for (class, r) in pools.iter() {
        if r != OwnerResidency::ZERO {
            out.insert(class.as_str().to_owned(), owner_residency_json(r));
        }
    }
    Value::Object(out)
}

fn residency_sample_json(sample: &ResidencySample) -> Value {
    let mut obj = window_residency_json(sample.residency());
    if let Some(pools) = sample.layer_pools()
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("layerPools".into(), layer_pools_json(&pools));
    }
    obj
}

fn ledger_json() -> Value {
    let ledger = residency_ledger_snapshot();
    json!({
        "windowCount": ledger.window_count,
        "sharedHandleCount": ledger.shared_handle_count,
        "gpuLogical": owner_residency_json(ledger.gpu_logical),
        "cpuHeap": owner_residency_json(ledger.cpu_heap),
    })
}

fn gpu_bytes_json(b: GpuResourceBytes) -> Value {
    json!({ "bytes": b.bytes, "count": b.count })
}

fn gpu_resources_json(usage: &GpuResourceUsage) -> Value {
    let mut kinds = Map::new();
    for (kind, b) in usage.iter() {
        if !b.is_empty() {
            kinds.insert(
                kind.as_str().to_owned(),
                json!({
                    "class": kind.class().as_str(),
                    "bytes": b.bytes,
                    "count": b.count,
                }),
            );
        }
    }
    json!({
        "deviceEpoch": usage.device_epoch,
        "total": gpu_bytes_json(usage.total()),
        "textures": gpu_bytes_json(usage.texture_totals()),
        "buffers": gpu_bytes_json(usage.buffer_totals()),
        "kinds": kinds,
    })
}

fn marks_json() -> Value {
    let raw_marks = rune::marks::marks();
    let origin = raw_marks.first().map(|(_, at)| *at);
    let milestones: Vec<Value> = raw_marks
        .into_iter()
        .map(|(name, at)| {
            let offset_ms = origin
                .map(|t0| at.saturating_duration_since(t0).as_secs_f64() * 1_000.0)
                .and_then(finite);
            json!({ "name": name, "offsetMs": offset_ms })
        })
        .collect();
    let metrics: Map<String, Value> =
        rune::marks::metrics().into_iter().map(|(k, v)| (k.to_owned(), json!(v))).collect();
    let notes: Map<String, Value> =
        rune::marks::notes().into_iter().map(|(k, v)| (k.to_owned(), json!(v))).collect();
    json!({
        "gpuReady": rune::gpu_ready_instant().is_some(),
        "milestones": milestones,
        "metrics": metrics,
        "notes": notes,
    })
}

/// Maps a [`FrameStage`] to its canonical upstream snake_case wire name in
/// [`rune_perf_monitor::STAGE_NAMES`].
pub(super) fn stage_name(s: FrameStage) -> &'static str {
    let idx = match s {
        FrameStage::Redraw => 0,
        FrameStage::DisplayLink => 1,
        FrameStage::Acquire => 2,
        FrameStage::Runtime => 3,
        FrameStage::View => 4,
        FrameStage::Commit => 5,
        FrameStage::Layout => 6,
        FrameStage::Text => 7,
        FrameStage::GlyphAtlas => 8,
        FrameStage::Paint => 9,
        FrameStage::Apply => 10,
        FrameStage::Upload => 11,
        FrameStage::Encode => 12,
        FrameStage::Submit => 13,
        FrameStage::Present => 14,
        FrameStage::TextWarm => 15,
        FrameStage::SystemFontFallback => 16,
        FrameStage::Input => 17,
        FrameStage::Motion => 18,
        FrameStage::A11y => 19,
        FrameStage::Poll => 20,
        FrameStage::Damage => 21,
        FrameStage::Occlude => 22,
        FrameStage::Layers => 23,
        _ => STAGE_NAMES.len() - 1,
    };
    STAGE_NAMES[idx]
}

fn bin_json(b: BinMetrics) -> Value {
    json!({
        "lowerMs": finite(b.lower_ms),
        "upperExclusiveMs": finite_opt(b.upper_exclusive_ms),
    })
}

fn latency_json(l: &LatencyMetrics) -> Value {
    json!({
        "count": l.count,
        "minimumSamples": l.minimum_samples,
        "budgetMs": finite(l.budget_ms),
        "breaches": l.breaches,
        "verdict": l.verdict.as_str(),
        "p50": l.p50.map(bin_json),
        "p95": l.p95.map(bin_json),
        "p99": l.p99.map(bin_json),
        "p995": l.p995.map(bin_json),
        "meanMs": finite_opt(l.mean_ms),
        "maxMs": finite_opt(l.max_ms),
    })
}

fn stage_breakdown_json(st: &StageBreakdown) -> Value {
    let mut map = Map::new();
    for &(k, v) in &st.group_ms {
        if v.is_finite() && v > 0.0 {
            map.insert(k.to_owned(), json!(v));
        }
    }
    Value::Object(map)
}

fn frame_point_json(pt: &FramePoint) -> Value {
    json!({
        "seq": pt.seq,
        "atMs": finite(pt.at_ms),
        "workMs": finite_opt(pt.work_ms),
        "inputToFrameMs": finite_opt(pt.input_to_frame_ms),
        "uiAllocBytes": pt.ui_alloc_bytes,
        "rollingP995": pt.rolling_p995.map(bin_json),
    })
}

fn frame_detail_json(d: &FrameDetail) -> Value {
    json!({
        "point": frame_point_json(&d.point),
        "stages": d.stages.as_ref().map(stage_breakdown_json),
    })
}

fn cache_counts_json(c: CacheCounts) -> Value {
    json!({
        "hits": c.hits,
        "misses": c.misses,
        "hitRate": finite_opt(c.hit_rate()),
    })
}

fn caches_json(c: CacheMetrics) -> Value {
    json!({
        "memo": cache_counts_json(c.memo),
        "paint": cache_counts_json(c.paint),
        "app": cache_counts_json(c.app),
    })
}

fn activity_json(a: Activity) -> Value {
    match a {
        Activity::Unknown => json!({ "kind": "unknown" }),
        Activity::Rest => json!({ "kind": "rest" }),
        Activity::Idle => json!({ "kind": "idle" }),
        Activity::Active { drawn_hz } => json!({ "kind": "active", "drawnHz": finite(drawn_hz) }),
        Activity::PhantomWake { unchanged_hz } => {
            json!({ "kind": "phantomWake", "unchangedHz": finite(unchanged_hz) })
        }
    }
}

fn readiness_json(r: Readiness) -> Value {
    match r {
        Readiness::Warming { seen, needed } => {
            json!({ "state": "warming", "seen": seen, "needed": needed })
        }
        Readiness::Ready => json!({ "state": "ready" }),
    }
}

pub(super) fn pose_telemetry_json(p: PoseTelemetry) -> Value {
    let mut rejections = Map::new();
    for reason in ALL_POSE_REJECT_REASONS {
        let count = p.rejection_count(reason);
        if count > 0 {
            rejections.insert(reason.as_str().to_owned(), json!(count));
        }
    }
    json!({
        "wheelFramesTotal": p.wheel_frames_total,
        "poseOnlyFrames": p.pose_only_frames,
        "poseOnly16bWrites": p.pose_only_16b_writes,
        "poseOnlyBytesWritten": p.pose_only_bytes_written,
        "poseChromeFrames": p.pose_chrome_frames,
        "poseChromeQuadWrites": p.pose_chrome_quad_writes,
        "poseChromeBytesWritten": p.pose_chrome_bytes_written,
        "totalPosePayloadBytes": p.total_pose_payload_bytes(),
        "rejectedTotal": p.rejected_total,
        "rejections": rejections,
    })
}

pub(super) fn fast_paths_json(fp: &FastPathsReport) -> Value {
    let remount = &fp.remount;
    let b = &remount.blockers;
    let upload = fp.upload.as_ref().map(|u| {
        let r = &u.reject_reasons;
        json!({
            "observedSamples": u.observed_samples,
            "intervalResets": u.interval_resets,
            "writeCalls": u.write_calls,
            "prefixHits": u.prefix_hits,
            "prefixFallbacks": u.prefix_fallbacks,
            "candidateCalls": u.candidate_calls(),
            "noCandidateCalls": u.no_candidate_calls,
            "patchedCalls": u.patched_calls,
            "candidateHitRate": finite_opt(u.candidate_hit_rate()),
            "writeCallHitRate": finite_opt(u.write_call_hit_rate()),
            "skippedPrefixInstances": u.skipped_prefix_instances,
            "skippedPrefixBytes": u.skipped_prefix_bytes,
            "scannedInstances": u.scanned_instances,
            "scannedBytes": u.scanned_bytes,
            "comparedInstances": u.compared_instances,
            "proofComparedInstances": u.proof_compared_instances,
            "uploadedSpans": u.uploaded_spans,
            "uploadedInstances": u.uploaded_instances,
            "uploadedBytes": u.uploaded_bytes,
            "rejectReasons": {
                "noShadowBaseline": r.no_shadow_baseline,
                "streamOrPaintMismatch": r.stream_or_paint_mismatch,
                "deviceOrBufferChanged": r.device_or_buffer_changed,
                "atlasEpochChanged": r.atlas_epoch_changed,
                "imageEpochChanged": r.image_epoch_changed,
                "surfaceOrEnvChanged": r.surface_or_env_changed,
                "layerOrEffectActive": r.layer_or_effect_active,
                "guardMismatch": r.guard_mismatch,
            },
        })
    });
    json!({
        "remount": {
            "observedSamples": remount.observed_samples,
            "intervalResets": remount.interval_resets,
            "bounded": remount.bounded,
            "blocked": remount.blocked(),
            "classified": remount.classified(),
            "boundedRate": finite_opt(remount.bounded_rate()),
            "blockers": {
                "multiOrItems": b.multi_or_items,
                "sizingOrEpoch": b.sizing_or_epoch,
                "scrollport": b.scrollport,
                "boundaryStyle": b.boundary_style,
                "interiorHazard": b.interior_hazard,
                "crossBoundary": b.cross_boundary,
                "postCheck": b.post_check,
            },
        },
        "upload": upload,
    })
}

fn window_metrics_json(
    w: &WindowMetrics,
    pose: PoseTelemetry,
    fast_paths: Option<&FastPathsReport>,
) -> Value {
    let start = w.frames.len().saturating_sub(MAX_EXPORTED_FRAMES);
    let recent_frames: Vec<Value> = w.frames[start..].iter().map(frame_point_json).collect();
    json!({
        "revision": w.revision,
        "capture": perf::snapshot::capture_str(w.capture),
        "readiness": readiness_json(w.readiness),
        "activity": activity_json(w.activity),
        "latency": latency_json(&w.latency),
        "meanAllocBytes": finite_opt(w.mean_alloc_bytes),
        "inputToFrameP95Ms": finite_opt(w.input_to_frame_p95_ms),
        "latestInputMs": finite_opt(w.latest_input_ms),
        "dominantBreachStage": w.dominant_breach_stage.map(stage_name),
        "eligibleStageFrames": w.eligible_stage_frames,
        "meanStages": w.mean_stages.as_ref().map(stage_breakdown_json),
        "heldPeak": w.held_peak.as_ref().map(frame_detail_json),
        "worst": w.worst.as_ref().map(frame_detail_json),
        "caches": caches_json(w.caches),
        "poseTelemetry": pose_telemetry_json(pose),
        "fastPaths": fast_paths.map(fast_paths_json),
        "totalFrameSamples": w.frame_count(),
        "recentFrames": recent_frames,
    })
}

fn memory_point_json(m: &MemoryPoint) -> Value {
    json!({
        "atMs": finite(m.at_ms),
        "footprintBytes": m.footprint_bytes,
        "footprintPeakBytes": m.footprint_peak_bytes,
        "residentBytes": m.resident_bytes,
        "residentPeakBytes": m.resident_peak_bytes,
        "privateCommitBytes": m.private_commit_bytes,
        "anonymousResidentBytes": m.anonymous_resident_bytes,
        "heapLiveBytes": m.heap_live_bytes,
        "fds": m.fds,
        "cpuSecs": finite_opt(m.cpu_secs),
    })
}

fn process_metrics_json(p: &ProcessMetrics) -> Value {
    let start = p.samples.len().saturating_sub(MAX_EXPORTED_MEM_SAMPLES);
    let recent: Vec<Value> = p.samples[start..].iter().map(memory_point_json).collect();
    let rest_drop = p.last_rest_drop_bytes.and_then(|d| i64::try_from(d).ok());
    json!({
        "revision": p.revision,
        "status": p.status.as_str(),
        "rssSlopeBytesPerSec": finite_opt(p.rss_slope_bytes_per_sec),
        "lastRestReclaimAtMs": finite_opt(p.last_rest_reclaim_at_ms),
        "lastRestDropBytes": rest_drop,
        "totalSamples": p.samples.len(),
        "recentSamples": recent,
    })
}