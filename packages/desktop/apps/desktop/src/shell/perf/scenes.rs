//! Deterministic headless `--snap` scenes for global Performance monitor visual verification.
//!
//! Uses real `rune_perf_monitor` (`LatencyHistogram`, `ProcessHistory`, `CacheCounts`,
//! `BudgetVerdict`) to compute every quantile, breach count, verdict, and memory OLS slope.

use std::time::Duration;

use rune_perf_monitor::{
    BudgetVerdict, CacheCounts, Capture, LatencyHistogram, MemorySample, ProcessHistory, Quantile,
    Usage,
};

use crate::stories::scenes::open_scene;
use crate::{App, Route};

use super::process::project_history;
use super::snapshot::{
    PerfActivity, PerfBin, PerfCacheCounts, PerfCaches, PerfFrameDetail, PerfLatency, PerfPoint,
    PerfSnapshot, PerfStages, PerfWindow, VerdictKind, dur_ms,
};
use super::{SeedEdge, SeedStageMode, SeedView, install_seeded};

#[derive(Clone, Copy)]
enum Preset {
    /// Windows/Linux streaming breach near 5–8.5 ms (`Text` culprit, RSS + Peak + Commit).
    Breach,
    /// Realistic ~20 ms `Runtime` (`host`) spike + macOS Footprint 603 MB / Peak 620 MB / RSS 775 MB.
    RuntimeSpike,
    /// Calm Rest baseline with -34 MB rest reclaim drop.
    Rest,
}

fn build_seeded(preset: Preset) -> PerfSnapshot {
    let budget = Duration::from_millis(5);
    let mut hist = LatencyHistogram::new(budget);
    let mut frames = Vec::with_capacity(180);
    let mut recent_breaches = Vec::new();
    let mut worst: Option<(f64, PerfFrameDetail)> = None;
    let mut held_peak: Option<PerfFrameDetail> = None;

    // Seed 260 total frames (first 80 populate the 1,000-frame rolling histogram before the 180-pt plot).
    let total = 260usize;
    let plot_start = total - 180;

    for i in 0..total {
        let t = i as f64;
        let (work_ms, alloc_kb, input_ms, stage_tuple, unattributed_ms, spike_stage) = match preset {
            Preset::Breach => {
                // Realistic steady 2.0-2.9 ms baseline with clustered streaming text/fallback spikes
                // staying <= 8.0 ms so the default `0–8 ms` locked ceiling is verified cleanly.
                let base = 2.05 + 0.45 * (t * 0.19).sin().abs() + 0.24 * (t * 0.43).cos().abs();
                let spike = match i {
                    112 => 3.15,
                    148 => 4.20,
                    149 => 2.55,
                    175 => 5.0 - base, // exact 5.0 ms boundary check
                    196 => 3.95,
                    218 => 5.40,
                    219 => 3.55,
                    220 => 2.85,
                    236 => 3.30,
                    244 => 5.10,
                    245 => 3.65,
                    251 => 2.75,
                    _ => 0.0,
                };
                let w = (base + spike).min(7.92);
                let is_spike = spike > 1.5;
                let text_ms = if is_spike { w * 0.42 } else { w * 0.26 };
                let layout_ms = if is_spike { w * 0.18 } else { w * 0.20 };
                let paint_ms = w * 0.16;
                let view_ms = w * 0.10;
                let host_ms = w * 0.07;
                let enc_ms = (w - text_ms - layout_ms - paint_ms - view_ms - host_ms).max(0.06);
                let alloc = if is_spike { 420.0 + spike * 58.0 } else { 44.0 + 26.0 * (t * 0.31).sin().abs() };
                let inp = if i % 4 == 0 { Some(w + 1.15) } else { None };
                (
                    w,
                    alloc,
                    inp,
                    (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms),
                    0.0,
                    if is_spike { "systemFontFallback" } else { "text" },
                )
            }
            Preset::RuntimeSpike => {
                // Realistic macOS Air trace: calm ~2.6 ms baseline with real 12–20.4 ms Runtime
                // (`host`) spikes auto-expanding the Y-axis ceiling to `24 ms`.
                let base = 2.35 + 0.55 * (t * 0.21).sin().abs() + 0.30 * (t * 0.37).cos().abs();
                let explicit = match i {
                    108 => Some(11.4),
                    136 => Some(14.8),
                    137 => Some(8.6),
                    168 => Some(19.1), // becomes `held_peak` (smaller than `worst = 20.4`)
                    192 => Some(13.2),
                    214 => Some(20.4), // becomes true `worst` selected by `max(heldPeak, worst)`
                    215 => Some(12.6),
                    238 => Some(16.9),
                    246 => Some(10.8),
                    _ => None,
                };
                let w = explicit.unwrap_or(base);
                let is_spike = explicit.is_some();
                let (host_ms, text_ms, view_ms, layout_ms, paint_ms, enc_ms, unattr) = if i == 214 {
                    // Exact 20.40 ms breakdown: sum(known) = 20.05 ms + 0.35 ms unattributed `Other` = 20.40 ms!
                    (10.80, 3.10, 2.65, 1.70, 1.25, 0.55, 0.35)
                } else if is_spike {
                    let h = w * 0.54;
                    let tx = w * 0.15;
                    let vw = w * 0.12;
                    let ly = w * 0.08;
                    let pt = w * 0.06;
                    let en = w * 0.03;
                    let un = (w - h - tx - vw - ly - pt - en).max(0.0);
                    (h, tx, vw, ly, pt, en, un)
                } else {
                    let h = w * 0.22;
                    let tx = w * 0.24;
                    let vw = w * 0.16;
                    let ly = w * 0.16;
                    let pt = w * 0.14;
                    let en = (w - h - tx - vw - ly - pt).max(0.06);
                    (h, tx, vw, ly, pt, en, 0.0)
                };
                let alloc = if is_spike { 580.0 + w * 24.0 } else { 52.0 + 30.0 * (t * 0.29).sin().abs() };
                let inp = if i % 4 == 0 { Some(w + 1.4) } else { None };
                (
                    w,
                    alloc,
                    inp,
                    (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms),
                    unattr,
                    if is_spike { "runtime" } else { "text" },
                )
            }
            Preset::Rest => {
                let w = 1.45 + 0.48 * (t * 0.17).sin().abs() + 0.22 * (t * 0.39).cos().abs();
                let host_ms = w * 0.10;
                let text_ms = w * 0.22;
                let layout_ms = w * 0.20;
                let paint_ms = w * 0.21;
                let view_ms = w * 0.13;
                let enc_ms = (w - host_ms - text_ms - layout_ms - paint_ms - view_ms).max(0.06);
                let alloc = 18.0 + 14.0 * (t * 0.23).sin().abs();
                let inp = if i % 6 == 0 { Some(w + 0.75) } else { None };
                (
                    w,
                    alloc,
                    inp,
                    (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms),
                    0.0,
                    "text",
                )
            }
        };

        let dur = Duration::from_secs_f64(work_ms / 1000.0);
        hist.push(dur);
        let rolling_p995 = hist.quantile(Quantile::P995).map(PerfBin::from);

        if i >= plot_start {
            let (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms) = stage_tuple;
            let groups = vec![
                ("host", host_ms),
                ("view", view_ms),
                ("layout", layout_ms),
                ("text", text_ms),
                ("paint", paint_ms),
                ("encodeSubmit", enc_ms),
            ];
            let pt = PerfPoint {
                seq: (1000 + i).to_string(),
                at_ms: i as f64 * 16.667,
                work_ms: Some(work_ms),
                input_to_frame_ms: input_ms,
                ui_alloc_bytes: Some((alloc_kb * 1024.0) as u64),
                ui_alloc_requests: Some((alloc_kb * 3.2) as u64),
                rolling_p995,
                group_ms: Some(groups.clone()),
            };
            let is_spike = dur >= budget;
            let fallback_ms = if is_spike && matches!(preset, Preset::Breach) {
                text_ms * 0.56
            } else {
                text_ms * 0.08
            };
            let mut exclusive_ms = vec![
                ("runtime", host_ms * 0.88),
                ("redraw", host_ms * 0.12),
                ("view", view_ms * 0.78),
                ("commit", view_ms * 0.22),
                ("layout", layout_ms * 0.85),
                ("apply", layout_ms * 0.15),
                ("text", text_ms - fallback_ms),
                ("systemFontFallback", fallback_ms),
                ("paint", paint_ms),
                ("encode", enc_ms * 0.68),
                ("submit", enc_ms * 0.32),
            ];
            if unattributed_ms > 0.0 {
                exclusive_ms.push(("other", unattributed_ms));
            }
            let detail = PerfFrameDetail {
                point: pt.clone(),
                stages: Some(PerfStages {
                    exclusive_ms,
                    group_ms: groups,
                    largest_work_stage: Some(spike_stage),
                }),
            };
            if is_spike {
                if recent_breaches.len() == 16 {
                    recent_breaches.remove(0);
                }
                recent_breaches.push(detail.clone());
            }
            if matches!(preset, Preset::RuntimeSpike) && i == 168 {
                held_peak = Some(detail.clone());
            }
            if worst.as_ref().is_none_or(|(prev, _)| work_ms > *prev) {
                worst = Some((work_ms, detail));
            }
            frames.push(pt);
        }
    }

    let verdict = match hist.verdict(200) {
        BudgetVerdict::Warming { .. } => VerdictKind::Warming,
        BudgetVerdict::Calm => VerdictKind::Calm,
        BudgetVerdict::Breach => VerdictKind::Breach,
    };
    let latency = PerfLatency {
        count: hist.len(),
        minimum_samples: 200,
        budget_ms: dur_ms(hist.budget()),
        breaches: hist.breaches(),
        verdict,
        p50: hist.quantile(Quantile::P50).map(PerfBin::from),
        p95: hist.quantile(Quantile::P95).map(PerfBin::from),
        p99: hist.quantile(Quantile::P99).map(PerfBin::from),
        p995: hist.quantile(Quantile::P995).map(PerfBin::from),
        mean_ms: hist.mean().map(dur_ms),
        max_ms: hist.max().map(dur_ms),
    };

    let (activity, mean_stages, dom_stage, caches) = match preset {
        Preset::Breach => (
            PerfActivity::Active { drawn_hz: 60.0 },
            PerfStages {
                exclusive_ms: vec![
                    ("text", 0.72),
                    ("systemFontFallback", 0.56),
                    ("layout", 0.58),
                    ("paint", 0.49),
                    ("encode", 0.31),
                    ("view", 0.30),
                    ("runtime", 0.24),
                ],
                group_ms: vec![
                    ("text", 1.28),
                    ("layout", 0.58),
                    ("paint", 0.49),
                    ("encodeSubmit", 0.31),
                    ("view", 0.30),
                    ("host", 0.24),
                ],
                largest_work_stage: Some("text"),
            },
            Some("systemFontFallback"),
            PerfCaches {
                memo: PerfCacheCounts::from(CacheCounts::new(41_820, 380)),
                paint: PerfCacheCounts::from(CacheCounts::new(28_410, 462)),
                app: PerfCacheCounts::from(CacheCounts::new(1_240, 24)),
            },
        ),
        Preset::RuntimeSpike => (
            PerfActivity::Active { drawn_hz: 60.0 },
            PerfStages {
                exclusive_ms: vec![
                    ("runtime", 1.48),
                    ("redraw", 0.16),
                    ("text", 0.78),
                    ("view", 0.62),
                    ("layout", 0.54),
                    ("paint", 0.46),
                    ("encode", 0.28),
                ],
                group_ms: vec![
                    ("host", 1.64),
                    ("text", 0.78),
                    ("view", 0.62),
                    ("layout", 0.54),
                    ("paint", 0.46),
                    ("encodeSubmit", 0.28),
                ],
                largest_work_stage: Some("runtime"),
            },
            Some("runtime"),
            PerfCaches {
                memo: PerfCacheCounts::from(CacheCounts::new(38_940, 512)),
                paint: PerfCacheCounts::from(CacheCounts::new(24_180, 610)),
                app: PerfCacheCounts::from(CacheCounts::new(1_120, 38)),
            },
        ),
        Preset::Rest => (
            PerfActivity::Rest,
            PerfStages {
                exclusive_ms: vec![
                    ("text", 0.42),
                    ("paint", 0.39),
                    ("layout", 0.36),
                    ("view", 0.24),
                    ("encode", 0.19),
                    ("runtime", 0.16),
                ],
                group_ms: vec![
                    ("text", 0.42),
                    ("paint", 0.39),
                    ("layout", 0.36),
                    ("view", 0.24),
                    ("encodeSubmit", 0.19),
                    ("host", 0.16),
                ],
                largest_work_stage: Some("text"),
            },
            None,
            PerfCaches {
                memo: PerfCacheCounts::from(CacheCounts::new(54_210, 162)),
                paint: PerfCacheCounts::from(CacheCounts::new(38_900, 195)),
                app: PerfCacheCounts::from(CacheCounts::new(1_860, 8)),
            },
        ),
    };

    let origin = rune::time::now();
    let mut ph = ProcessHistory::default();
    let mb = 1024u64 * 1024u64;
    for i in 0..24u64 {
        let at = origin + Duration::from_secs(i);
        #[allow(clippy::field_reassign_with_default)]
        let (usage, heap_mb) = match preset {
            Preset::Breach => {
                let r = 240.0 + (i as f64) * 3.35 + ((i as f64) * 0.5).sin() * 2.1;
                let mut u = Usage::default();
                u.resident = Some((r * mb as f64) as u64);
                u.resident_peak = Some((348.0_f64.max(r + 12.0) * mb as f64) as u64);
                u.private_commit = Some((r * 0.86 * mb as f64) as u64);
                (u, r * 0.48)
            }
            Preset::RuntimeSpike => {
                // Real macOS Air pairing: Footprint ends at 603 MB, Footprint Peak = 620 MB
                // (`current <= peak`!), RSS ends at 775 MB (no `resident_peak` on macOS).
                let frac = (i as f64) / 23.0;
                let fp = 562.0 + frac * 41.0 + ((i as f64) * 0.6).sin() * (if i == 23 { 0.0 } else { 4.2 });
                let rss = 728.0 + frac * 47.0 + ((i as f64) * 0.45).cos() * (if i == 23 { 0.0 } else { 5.0 });
                let mut u = Usage::default();
                u.footprint = Some((fp.round() as u64) * mb);
                u.footprint_peak = Some(620 * mb);
                u.resident = Some((rss.round() as u64) * mb);
                (u, 248.0)
            }
            Preset::Rest => {
                let r = if i < 18 {
                    276.0 + ((i as f64) * 0.35).sin() * 1.4
                } else {
                    242.0 + ((i as f64) * 0.25).cos() * 0.6
                };
                let mut u = Usage::default();
                u.resident = Some((r * mb as f64) as u64);
                u.resident_peak = Some((294.0_f64.max(r + 8.0) * mb as f64) as u64);
                u.private_commit = Some((r * 0.84 * mb as f64) as u64);
                (u, r * 0.43)
            }
        };
        ph.push(MemorySample {
            at,
            usage,
            heap_live_bytes: Some((heap_mb * mb as f64) as i64),
        });
    }
    if matches!(preset, Preset::Rest) {
        ph.record_rest_reclaim(origin + Duration::from_secs(18), 276 * mb, 242 * mb);
    }

    let worst_detail = worst.map(|(_, d)| d);
    let win = PerfWindow {
        revision: 42,
        observed: true,
        capture: Capture::Live,
        activity,
        latency,
        frames,
        recent_breaches,
        worst: worst_detail.clone(),
        held_peak: match preset {
            Preset::RuntimeSpike => held_peak,
            Preset::Breach => worst_detail,
            Preset::Rest => None,
        },
        mean_stages: Some(mean_stages),
        eligible_stage_frames: total,
        dominant_breach_stage: dom_stage,
        caches,
    };
    let proc_view = project_history(&ph, origin, 24);
    PerfSnapshot { window: win, process: proc_view }
}

fn seed_perf(s: &mut App, preset: Preset, edge: SeedEdge, compact: bool, stage_mode: SeedStageMode) {
    crate::plugin_host::boot_builtin(s, "perf");
    install_seeded(s, build_seeded(preset), SeedView { edge, compact, stage_mode });
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // 1. Inline Settings page with `window.bottom` Full (1440x900 dark).
    ("perf-global-settings-bottom-full", |s| {
        open_scene(s);
        s.finish_stream();
        s.open_settings();
        seed_perf(s, Preset::Breach, SeedEdge::Bottom, false, SeedStageMode::Avg);
    }),
    // 2. Home screen with sidebar + default 46 pt chromeless `window.bottom` Tape (1440x900 dark).
    ("perf-global-home-bottom-tape", |s| {
        open_scene(s);
        s.finish_stream();
        crate::scenes::side_tabs(s);
        *s.sidebar_open = true;
        *s.route = Route::Home;
        seed_perf(s, Preset::Breach, SeedEdge::Bottom, true, SeedStageMode::Avg);
    }),
    // 3. Session + realistic 20.4 ms `Runtime` spike + macOS Footprint 603 / Peak 620 / RSS 775 MB.
    ("perf-global-runtime-spike", |s| {
        open_scene(s);
        s.finish_stream();
        seed_perf(s, Preset::RuntimeSpike, SeedEdge::Bottom, false, SeedStageMode::Spike);
    }),
    // 4. 52 pt `window.right` vertical Tape clear of native titlebar caption buttons (1440x900 dark).
    ("perf-global-right-tape", |s| {
        open_scene(s);
        s.finish_stream();
        seed_perf(s, Preset::Breach, SeedEdge::Right, true, SeedStageMode::Avg);
    }),
    // 5. 340 pt `window.right` Full beside Session + side toggle aligned (1440x900 dark).
    ("perf-global-right-full", |s| {
        open_scene(s);
        s.finish_stream();
        seed_perf(s, Preset::Breach, SeedEdge::Right, false, SeedStageMode::Avg);
    }),
    // 6. Popped-out `Kind::Settings` window with Light theme parity (1280x800 --theme light).
    ("perf-global-settings-light", |s| {
        open_scene(s);
        s.finish_stream();
        s.window.kind = crate::windows::Kind::Settings;
        s.open_settings();
        seed_perf(s, Preset::Breach, SeedEdge::Bottom, false, SeedStageMode::Avg);
    }),
    // Bonus calm rest reference scene.
    ("perf-global-bottom-full-rest", |s| {
        open_scene(s);
        s.finish_stream();
        seed_perf(s, Preset::Rest, SeedEdge::Bottom, false, SeedStageMode::Avg);
    }),
]);
