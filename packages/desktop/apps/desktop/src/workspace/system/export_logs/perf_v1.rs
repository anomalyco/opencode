//! Snapshot-based performance export (`perf/rune-perf-v1.json`) for `Export Logs`.
//!
//! Synthesizes an `opencode.export.perf-lite.v1` snapshot aligned with `rune.perf.v1`
//! (`PerfAction::ExportTrace` in `shell/perf/export.rs`), populated even when the Perf Panel was
//! never opened: live `procwatch::usage()` / `heap()`, `rune_perf_monitor::gauge_breakdown()`,
//! `WindowHandle` residency + `layerPools`, and (when observed) rolling latency quantiles,
//! `fastPaths`, `poseScroll`, frame points, and process memory history from
//! `crate::shell::perf::snapshot_for_window(app)`. Unmeasured fields are always emitted as `null`
//! rather than fabricated zeroes or empty arrays.

use rune::Tracked;
use rune::render::residency::{LayerSurfacePools, OwnerResidency, WindowResidency};
use rune_perf_monitor::ui::{
    BinMetrics, CacheMetrics, FrameDetail, PLOT_CAPACITY, WindowMetrics, launch_origin,
};
use rune_perf_monitor::{
    Activity, CacheCounts, Capture, EXPORT_FLAG_BREACH, EXPORT_FLAG_HAS_ALLOC,
    EXPORT_FLAG_STAGE_VALID, EXPORT_SCHEMA_VERSION, Readiness, STAGE_NAMES,
};
use serde_json::{Map, Value, json};

use super::perf_export::{
    build_perf_json_with, fast_paths_json, pose_telemetry_json, stage_name,
};
use crate::shell::perf;
use crate::{App, Route};

const PERF_LITE_SCHEMA_VERSION: &str = "opencode.export.perf-lite.v1";
const MAX_SPIKES: usize = 16;

/// Captures BOTH `perf.json` (`opencode.export.perf.v1`) and `perf/rune-perf-v1.json`
/// (`opencode.export.perf-lite.v1`) on the UI thread with zero disk I/O and zero new perf sampling
/// leases.
pub(super) fn build_perf_pair(app: &App, iso: &str) -> (Value, Value) {
    let snap = perf::snapshot_for_export(app);
    let summary_perf = build_perf_json_with(app, iso, &snap);
    let v1 = build_rune_perf_v1(app, iso, &summary_perf, &snap);
    (summary_perf, v1)
}

fn build_rune_perf_v1(app: &App, iso: &str, live_perf: &Value, snap: &perf::snapshot::PerfSnapshot) -> Value {
    let w = &*snap.window;
    let p = &*snap.process;
    let panel_open = perf::active_edge(app).is_some();
    let observed = snap.window.observed || w.has_frames();

    let plugins = Tracked::untracked(&app.plugins);
    let win_id = Tracked::untracked(&app.window).id.clone();
    let handle = crate::windows::handle(&win_id);
    let residency_sample = handle.as_ref().and_then(|h| h.residency_sample());
    let viewport = handle
        .as_ref()
        .and_then(|h| h.outer_size())
        .map_or([0u32, 0u32], |(w, h)| [w.max(0.0).round() as u32, h.max(0.0).round() as u32]);

    let meta = build_meta_json(app, viewport, plugins.dark.get(), plugins.running().count());
    let summary = build_summary_json(w, observed);
    let spikes = build_spikes_json(w, observed);
    let memory = build_memory_json(app, p, residency_sample.as_ref());
    let frames = build_frames_json(w, observed);

    let (memo_hits, renders) = (plugins.hits.get(), plugins.renders.get());
    let dep_stamps = crate::plugin_host::ui::dep_stamps::report(renders, memo_hits).and_then(|r| {
        let mut buf = Vec::new();
        r.write_json(&mut buf).ok()?;
        serde_json::from_slice::<Value>(&buf).ok()
    });

    let mut root = Map::new();
    root.insert("schema".into(), json!(PERF_LITE_SCHEMA_VERSION));
    root.insert("baseSchema".into(), json!(EXPORT_SCHEMA_VERSION));
    root.insert("source".into(), json!("export_snapshot"));
    root.insert("panelOpen".into(), json!(panel_open));
    root.insert("exportedAt".into(), json!(iso));
    root.insert("meta".into(), meta);
    root.insert(
        "dictionaries".into(),
        json!({
            "stages": STAGE_NAMES,
            "hostSpans": Value::Null,
            "outcomes": ["drawn", "unchanged", "skipped"],
        }),
    );
    root.insert("summary".into(), summary);
    if let Some(fp) = snap.window.fast_paths.as_deref() {
        root.insert("fastPaths".into(), fast_paths_json(fp));
    }
    root.insert("spikes".into(), spikes);
    root.insert("memory".into(), memory);
    root.insert("frames".into(), frames);
    root.insert(
        "diagnostics".into(),
        json!({
            "panelOpen": panel_open,
            "perfPanelObserved": snap.window.observed,
            "hasCapturedFrames": w.has_frames(),
            "poseScroll": pose_telemetry_json(snap.window.pose_telemetry),
            "surfaceStats": live_perf["window"]["surfaceStats"],
            "gpuResources": live_perf["window"]["gpuResources"],
            "marks": live_perf["marks"],
        }),
    );
    if let Some(stamps) = dep_stamps {
        root.insert("pluginDepStamps".into(), stamps);
    }
    Value::Object(root)
}

fn build_meta_json(app: &App, viewport: [u32; 2], dark: bool, running_plugins: usize) -> Value {
    let channel = match crate::updater::build_channel() {
        "stable" | "prod" | "latest" => "prod",
        "beta" => "beta",
        "dev" => "dev",
        _ => "local",
    };
    let route_kind = if app.window.is_settings() || app.settings_open() {
        "settings"
    } else {
        match *Tracked::untracked(&app.route) {
            Route::Landing | Route::Home => "home",
            Route::Draft(_) => "draft",
            Route::Session { .. } => "session",
            Route::Automations => "automations",
        }
    };
    let window_kind = match app.window.kind {
        crate::windows::Kind::Main => "main",
        crate::windows::Kind::Settings => "settings",
    };
    let display_hz = app
        .kernel
        .slots
        .try_untracked(&crate::app::DISPLAY_HZ)
        .and_then(|d| d.0.get())
        .filter(|hz| hz.is_finite());

    json!({
        "app": match channel { "prod" => "opencode", "beta" => "opencode-rune", _ => "opencode-dev" },
        "appVersion": crate::updater::build_version(),
        "channel": channel,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "routeKind": route_kind,
        "windowKind": window_kind,
        "theme": if dark { "dark" } else { "light" },
        "displayHz": display_hz,
        "scaleFactor": crate::windows::view_scale(app),
        "viewport": viewport,
        "windowCount": crate::windows::host_window_count(),
        "tabCount": Tracked::untracked(&app.tabs).len(),
        "runningPluginCount": running_plugins,
        "serverCount": crate::servers::runtime::listed().len(),
    })
}

fn build_summary_json(w: &WindowMetrics, observed: bool) -> Value {
    if !observed {
        return json!({
            "verdict": Value::Null,
            "captureMode": Value::Null,
            "activity": Value::Null,
            "budgetMs": finite(w.latency.budget_ms),
            "rollingWindow": Value::Null,
            "caches": Value::Null,
            "ring": {
                "retained": 0,
                "capacity": PLOT_CAPACITY,
                "spanMs": Value::Null,
                "outcomeCounts": Value::Null,
                "omittedQuietAttempts": Value::Null,
                "hostUnavailableCount": Value::Null,
            },
            "topHostSpans": Value::Null,
            "topSystems": Value::Null,
        });
    }

    let verdict = match w.readiness {
        Readiness::Warming { seen, needed } => {
            json!({ "kind": "warming", "count": seen, "target": needed })
        }
        Readiness::Ready => json!({ "kind": w.latency.verdict.as_str() }),
    };
    let capture_mode = match w.capture {
        Capture::Live => "live",
        Capture::ArmedTrigger => "armedTrigger",
        Capture::Frozen => "frozen",
    };
    let activity = match w.activity {
        Activity::Unknown => json!({ "kind": "unknown" }),
        Activity::Rest => json!({ "kind": "rest" }),
        Activity::Idle => json!({ "kind": "idle" }),
        Activity::Active { drawn_hz } => {
            json!({ "kind": "active", "drawnHz": finite(drawn_hz) })
        }
        Activity::PhantomWake { unchanged_hz } => {
            json!({ "kind": "phantomWake", "unchangedHz": finite(unchanged_hz) })
        }
    };
    let span_ms = match (w.frames.first(), w.frames.last()) {
        (Some(a), Some(b)) => finite((b.at_ms - a.at_ms).max(0.0)),
        _ => None,
    };

    json!({
        "verdict": verdict,
        "captureMode": capture_mode,
        "activity": activity,
        "budgetMs": finite(w.latency.budget_ms),
        "rollingWindow": {
            "samples": w.latency.count,
            "breaches": w.latency.breaches,
            "p50": bin_pair(w.latency.p50),
            "p95": bin_pair(w.latency.p95),
            "p99": bin_pair(w.latency.p99),
            "p995": bin_pair(w.latency.p995),
            "meanMs": finite_opt(w.latency.mean_ms),
            "maxMs": finite_opt(w.latency.max_ms),
            "inputToFrameP95Ms": finite_opt(w.input_to_frame_p95_ms),
            "meanAllocBytes": finite_opt(w.mean_alloc_bytes),
            "dominantBreachStage": w.dominant_breach_stage.map(stage_name),
        },
        "caches": caches_v1(w.caches),
        "ring": {
            "retained": w.frame_count(),
            "capacity": PLOT_CAPACITY,
            "spanMs": span_ms,
            "outcomeCounts": {
                "drawn": w.frame_count(),
                "unchanged": Value::Null,
                "skipped": Value::Null,
            },
            "omittedQuietAttempts": Value::Null,
            "hostUnavailableCount": Value::Null,
        },
        "topHostSpans": Value::Null,
        "topSystems": Value::Null,
    })
}

fn build_spikes_json(w: &WindowMetrics, observed: bool) -> Value {
    if !observed {
        return Value::Null;
    }
    let mut spikes: Vec<Value> = Vec::new();
    let mut seen_seqs: Vec<u64> = Vec::new();

    for detail in [w.worst.as_ref(), w.held_peak.as_ref()].into_iter().flatten() {
        if !seen_seqs.contains(&detail.point.seq) {
            seen_seqs.push(detail.point.seq);
            spikes.push(detail_spike_json(detail));
        }
    }
    let budget = w.latency.budget_ms;
    let mut breaches: Vec<_> = w
        .frames
        .iter()
        .filter(|pt| pt.work_ms.is_some_and(|ms| ms.is_finite() && ms >= budget))
        .collect();
    breaches.sort_by(|a, b| {
        b.work_ms
            .unwrap_or(0.0)
            .total_cmp(&a.work_ms.unwrap_or(0.0))
            .then_with(|| b.seq.cmp(&a.seq))
    });
    for pt in breaches {
        if spikes.len() >= MAX_SPIKES {
            break;
        }
        if seen_seqs.contains(&pt.seq) {
            continue;
        }
        seen_seqs.push(pt.seq);
        spikes.push(json!({
            "seq": pt.seq,
            "atMs": finite(pt.at_ms),
            "workMs": finite_opt(pt.work_ms),
            "pacingMs": Value::Null,
            "inputToFrameMs": finite_opt(pt.input_to_frame_ms),
            "pollCount": Value::Null,
            "allocBytes": pt.ui_alloc_bytes,
            "allocCount": Value::Null,
            "stagesMs": Value::Null,
            "stageGroupsMs": Value::Null,
            "hostSpansMs": Value::Null,
            "omittedHostMs": Value::Null,
            "uninstrumentedRuntimeMs": Value::Null,
            "topSystem": Value::Null,
            "topSystemMs": Value::Null,
        }));
    }
    Value::Array(spikes)
}

fn detail_spike_json(d: &FrameDetail) -> Value {
    let stage_groups = d.stages.as_ref().map(|st| {
        let mut map = Map::new();
        for &(k, v) in &st.group_ms {
            if v.is_finite() && v > 0.0 {
                map.insert(k.to_owned(), json!(v));
            }
        }
        Value::Object(map)
    });
    json!({
        "seq": d.point.seq,
        "atMs": finite(d.point.at_ms),
        "workMs": finite_opt(d.point.work_ms),
        "pacingMs": Value::Null,
        "inputToFrameMs": finite_opt(d.point.input_to_frame_ms),
        "pollCount": Value::Null,
        "allocBytes": d.point.ui_alloc_bytes,
        "allocCount": Value::Null,
        "stagesMs": Value::Null,
        "stageGroupsMs": stage_groups,
        "hostSpansMs": Value::Null,
        "omittedHostMs": Value::Null,
        "uninstrumentedRuntimeMs": Value::Null,
        "topSystem": Value::Null,
        "topSystemMs": Value::Null,
    })
}

fn build_memory_json(
    app: &App,
    p: &rune_perf_monitor::ui::ProcessMetrics,
    residency_sample: Option<&rune::render::residency::ResidencySample>,
) -> Value {
    let mut breakdown = Map::new();
    for (name, bytes) in rune_perf_monitor::gauge_breakdown() {
        breakdown.insert(name.to_owned(), json!(bytes));
    }
    let plugins_vm_bytes: u64 = Tracked::untracked(&app.plugins)
        .list
        .iter()
        .map(|pl| pl.memory_bytes() as u64)
        .sum();
    if plugins_vm_bytes > 0 {
        breakdown.insert("app.plugins.vm".into(), json!(plugins_vm_bytes));
    }
    let (sqlite_used, _) = opencode_storage::sqlite_memory();
    if let Ok(sqlite_bytes) = u64::try_from(sqlite_used)
        && sqlite_bytes > 0
    {
        breakdown.insert("app.storage.sqlite".into(), json!(sqlite_bytes));
    }

    let mut rows: Vec<Value> = p
        .samples
        .iter()
        .map(|m| {
            json!([
                finite(m.at_ms),
                m.resident_bytes,
                m.footprint_bytes,
                m.private_commit_bytes,
                m.heap_live_bytes,
                m.resident_peak_bytes,
                m.footprint_peak_bytes,
                m.anonymous_resident_bytes,
            ])
        })
        .collect();

    // Always append a live `procwatch::usage()` sample when the Perf Panel wasn't sampling so
    // `memory.rows` is never empty on a fresh `Export Logs` capture.
    let status = if rows.is_empty() {
        let usage = procwatch::usage();
        let heap_live = procwatch::alloc::heap().map(|h| h.live);
        let at_ms = finite(launch_origin().elapsed().as_secs_f64() * 1_000.0).unwrap_or(0.0);
        rows.push(json!([
            at_ms,
            usage.resident,
            usage.footprint,
            usage.private_commit,
            heap_live,
            usage.resident_peak,
            usage.footprint_peak,
            usage.anonymous_resident,
        ]));
        "available"
    } else {
        p.status.as_str()
    };

    let primary = if cfg!(target_os = "macos") {
        "footprint"
    } else if cfg!(target_os = "windows") {
        "anonRss"
    } else {
        "rss"
    };

    let last_reclaim = p.last_rest_reclaim_at_ms.and_then(|at| {
        let delta = p.last_rest_drop_bytes.and_then(|d| i64::try_from(d).ok())?;
        Some(json!({ "atMs": finite(at), "deltaBytes": delta }))
    });
    let last_maint = perf::maintenance_reclaim_for_window(app).and_then(|r| {
        let at_ms = finite(r.at_ms_since(launch_origin()))?;
        Some(json!({
            "atMs": at_ms,
            "kind": r.kind.as_str(),
            "deltaBytes": r.delta_bytes,
            "primaryDeltaBytes": r.primary_delta_bytes,
            "commitDeltaBytes": r.commit_delta_bytes,
            "heapLiveDeltaBytes": r.heap_live_delta_bytes,
            "count": r.count,
        }))
    });

    let mut mem = Map::new();
    mem.insert("status".into(), json!(status));
    mem.insert("primary".into(), json!(primary));
    mem.insert("slopeRssBytesPerSec".into(), json!(finite_opt(p.rss_slope_bytes_per_sec)));
    mem.insert("lastRestReclaim".into(), last_reclaim.unwrap_or(Value::Null));
    mem.insert("lastMaintenanceReclaim".into(), last_maint.unwrap_or(Value::Null));
    if !breakdown.is_empty() {
        mem.insert("breakdown".into(), Value::Object(breakdown));
    }
    if let Some(sample) = residency_sample {
        mem.insert(
            "residency".into(),
            residency_v1_json(sample.residency(), sample.layer_pools().as_ref()),
        );
    }
    mem.insert(
        "cols".into(),
        json!(["atMs", "rss", "footprint", "commit", "heapLive", "rssPeak", "footprintPeak", "anonRss"]),
    );
    mem.insert("rows".into(), Value::Array(rows));
    Value::Object(mem)
}

fn owner_v1(r: OwnerResidency, domain: Option<&'static str>) -> Value {
    let mut m = Map::new();
    if let Some(d) = domain {
        m.insert("domain".into(), json!(d));
    }
    m.insert("allocated".into(), json!(r.allocated_bytes));
    m.insert("used".into(), json!(r.used_bytes));
    m.insert("pinned".into(), json!(r.pinned_bytes));
    m.insert("evictable".into(), json!(r.evictable_bytes));
    m.insert("inFlight".into(), json!(r.in_flight_bytes));
    m.insert("allocations".into(), json!(r.allocations));
    Value::Object(m)
}

fn residency_v1_json(res: WindowResidency, pools: Option<&LayerSurfacePools>) -> Value {
    let mut owners = Map::new();
    for (owner, r) in res.iter() {
        owners.insert(owner.as_str().to_owned(), owner_v1(r, Some(owner.domain().as_str())));
    }
    let mut obj = Map::new();
    obj.insert("deviceEpoch".into(), json!(res.device_epoch));
    obj.insert("windowId".into(), json!(res.window_id));
    obj.insert("gpuLogical".into(), owner_v1(res.gpu_logical_totals(), None));
    obj.insert("cpuHeap".into(), owner_v1(res.cpu_heap_totals(), None));
    obj.insert("owners".into(), Value::Object(owners));
    if let Some(p) = pools {
        let mut pool_map = Map::new();
        for (class, r) in p.iter() {
            if r != OwnerResidency::ZERO {
                pool_map.insert(class.as_str().to_owned(), owner_v1(r, None));
            }
        }
        obj.insert("layerPools".into(), Value::Object(pool_map));
    }
    Value::Object(obj)
}

fn build_frames_json(w: &WindowMetrics, observed: bool) -> Value {
    if !observed {
        return Value::Null;
    }
    let seq_base = w.frames.first().map(|f| f.seq);
    let at_base_us = w
        .frames
        .first()
        .map(|f| (f.at_ms.max(0.0) * 1_000.0).round() as u64);
    let seq_base_val = seq_base.unwrap_or(0);
    let at_base_val = at_base_us.unwrap_or(0);
    let budget = w.latency.budget_ms;
    let rows: Vec<Value> = w
        .frames
        .iter()
        .map(|f| {
            let d_seq = i64::try_from(f.seq.saturating_sub(seq_base_val)).unwrap_or(0);
            let at_us = (f.at_ms.max(0.0) * 1_000.0).round() as u64;
            let d_at_us = i64::try_from(at_us.saturating_sub(at_base_val)).unwrap_or(0);
            let work_us = f
                .work_ms
                .filter(|v| v.is_finite())
                .map(|ms| (ms.max(0.0) * 1_000.0).round() as u64);
            let in_to_fr_us = f
                .input_to_frame_ms
                .filter(|v| v.is_finite())
                .map(|ms| (ms.max(0.0) * 1_000.0).round() as u64);
            let mut flags: u16 = 0;
            if f.work_ms.is_some_and(|ms| ms.is_finite() && ms >= budget) {
                flags |= EXPORT_FLAG_BREACH;
            }
            if f.ui_alloc_bytes.is_some() {
                flags |= EXPORT_FLAG_HAS_ALLOC;
            }
            // `FramePoint` rows do not carry per-stage breakdowns (`stages` is `null`), so
            // `EXPORT_FLAG_STAGE_VALID` stays clear.
            flags &= !EXPORT_FLAG_STAGE_VALID;
            json!([
                d_seq,
                d_at_us,
                0,
                work_us,
                Value::Null,
                in_to_fr_us,
                Value::Null,
                flags,
                f.ui_alloc_bytes,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ])
        })
        .collect();
    json!({
        "seqBase": seq_base,
        "atBaseUs": at_base_us,
        "cols": ["dSeq", "dAtUs", "outcome", "workUs", "pacingUs", "inToFrUs", "pollN", "flags", "allocB", "allocN", "stages", "hostSpans", "omittedHostUs", "rtUninstrUs", "topSys", "topSysUs"],
        "rows": rows,
    })
}

fn bin_pair(bin: Option<BinMetrics>) -> Value {
    match bin {
        Some(b) => json!([finite(b.lower_ms), finite_opt(b.upper_exclusive_ms)]),
        None => Value::Null,
    }
}

fn cache_v1(c: CacheCounts) -> Value {
    json!({
        "hits": c.hits,
        "misses": c.misses,
        "hitRate": finite_opt(c.hit_rate()),
    })
}

fn caches_v1(c: CacheMetrics) -> Value {
    json!({
        "memo": cache_v1(c.memo),
        "paint": cache_v1(c.paint),
        "app": cache_v1(c.app),
    })
}

fn finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

fn finite_opt(v: Option<f64>) -> Option<f64> {
    v.filter(|n| n.is_finite())
}
