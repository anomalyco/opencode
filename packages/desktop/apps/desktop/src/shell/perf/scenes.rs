//! Deterministic headless `--snap` scenes for PR #2 visual verification.
//!
//! Uses real `rune_perf_monitor` (`LatencyHistogram`, `ProcessHistory`, `CacheCounts`,
//! `BudgetVerdict`) to compute every quantile, breach count, verdict, and RSS OLS slope.

use std::time::Duration;

use rune_perf_monitor::{
    BudgetVerdict, CacheCounts, Capture, LatencyHistogram, MemorySample, ProcessHistory, Quantile,
    Usage,
};

use crate::App;
use crate::panels::{SessionPane, open_side_tab_for_session, width::set_panel_compact};
use crate::stories::scenes::open_scene;

use super::process::project_history;
use super::snapshot::{
    PerfActivity, PerfBin, PerfCacheCounts, PerfCaches, PerfFrameDetail, PerfLatency, PerfPoint,
    PerfSnapshot, PerfStages, PerfWindow, VerdictKind, dur_ms,
};
use super::{PANEL_KEY, install_seeded};

#[derive(Clone, Copy)]
enum Preset {
    Breach,
    Rest,
}

fn build_seeded(preset: Preset) -> PerfSnapshot {
    let budget = Duration::from_millis(5);
    let mut hist = LatencyHistogram::new(budget);
    let mut frames = Vec::with_capacity(180);
    let mut recent_breaches = Vec::new();
    let mut worst: Option<(f64, PerfFrameDetail)> = None;

    // Seed 260 total frames (first 80 populate the 1,000-frame rolling histogram before the 180-pt plot).
    let total = 260usize;
    let plot_start = total - 180;

    for i in 0..total {
        let t = i as f64;
        let (work_ms, alloc_kb, input_ms, stage_tuple) = match preset {
            Preset::Breach => {
                // Realistic steady 2.1-3.2 ms baseline with clustered streaming text/fallback spikes
                // crossing 5.0 ms, including an exact 5.0 ms sample and >8.0 ms overflow spike.
                let base = 2.15 + 0.52 * (t * 0.19).sin().abs() + 0.28 * (t * 0.43).cos().abs();
                let spike = match i {
                    112 => 3.45,
                    148 => 4.35,
                    149 => 2.55,
                    175 => 5.0 - base, // exact 5.0 ms boundary check
                    196 => 4.10,
                    218 => 6.45, // > 8.0 ms ceiling tick
                    219 => 3.70,
                    220 => 2.95,
                    236 => 3.35,
                    244 => 5.25,
                    245 => 3.85,
                    251 => 2.85,
                    _ => 0.0,
                };
                let w = base + spike;
                let is_spike = spike > 1.5;
                let text_ms = if is_spike { w * 0.44 } else { w * 0.27 };
                let layout_ms = if is_spike { w * 0.19 } else { w * 0.21 };
                let paint_ms = w * 0.17;
                let view_ms = w * 0.11;
                let enc_ms = (w - text_ms - layout_ms - paint_ms - view_ms).max(0.08);
                let alloc = if is_spike { 420.0 + spike * 58.0 } else { 44.0 + 26.0 * (t * 0.31).sin().abs() };
                let inp = if i % 4 == 0 { Some(w + 1.15) } else { None };
                (w, alloc, inp, (view_ms, layout_ms, text_ms, paint_ms, enc_ms))
            }
            Preset::Rest => {
                let w = 1.45 + 0.48 * (t * 0.17).sin().abs() + 0.22 * (t * 0.39).cos().abs();
                let text_ms = w * 0.24;
                let layout_ms = w * 0.22;
                let paint_ms = w * 0.23;
                let view_ms = w * 0.14;
                let enc_ms = (w - text_ms - layout_ms - paint_ms - view_ms).max(0.06);
                let alloc = 18.0 + 14.0 * (t * 0.23).sin().abs();
                let inp = if i % 6 == 0 { Some(w + 0.75) } else { None };
                (w, alloc, inp, (view_ms, layout_ms, text_ms, paint_ms, enc_ms))
            }
        };

        let dur = Duration::from_secs_f64(work_ms / 1000.0);
        hist.push(dur);
        let rolling_p995 = hist.quantile(Quantile::P995).map(PerfBin::from);

        if i >= plot_start {
            let (view_ms, layout_ms, text_ms, paint_ms, enc_ms) = stage_tuple;
            let groups = vec![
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
            let fallback_ms = if is_spike { text_ms * 0.56 } else { text_ms * 0.08 };
            let detail = PerfFrameDetail {
                point: pt.clone(),
                stages: Some(PerfStages {
                    exclusive_ms: vec![
                        ("view", view_ms * 0.78),
                        ("commit", view_ms * 0.22),
                        ("layout", layout_ms * 0.85),
                        ("apply", layout_ms * 0.15),
                        ("text", text_ms - fallback_ms),
                        ("systemFontFallback", fallback_ms),
                        ("paint", paint_ms),
                        ("encode", enc_ms * 0.68),
                        ("submit", enc_ms * 0.32),
                    ],
                    group_ms: groups,
                    largest_work_stage: Some(if is_spike { "systemFontFallback" } else { "text" }),
                }),
            };
            if is_spike {
                if recent_breaches.len() == 16 {
                    recent_breaches.remove(0);
                }
                recent_breaches.push(detail.clone());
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
                    ("text", 0.74),
                    ("systemFontFallback", 0.58),
                    ("layout", 0.62),
                    ("paint", 0.52),
                    ("encode", 0.34),
                    ("view", 0.33),
                ],
                group_ms: vec![
                    ("text", 1.32),
                    ("layout", 0.62),
                    ("paint", 0.52),
                    ("encodeSubmit", 0.34),
                    ("view", 0.33),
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
        Preset::Rest => (
            PerfActivity::Rest,
            PerfStages {
                exclusive_ms: vec![
                    ("text", 0.44),
                    ("paint", 0.41),
                    ("layout", 0.39),
                    ("view", 0.25),
                    ("encode", 0.21),
                ],
                group_ms: vec![
                    ("text", 0.44),
                    ("paint", 0.41),
                    ("layout", 0.39),
                    ("view", 0.25),
                    ("encodeSubmit", 0.21),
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

    // Real ProcessHistory + RssTrend OLS slope calculation.
    let origin = rune::time::now();
    let mut ph = ProcessHistory::default();
    let mb = 1024u64 * 1024u64;
    for i in 0..24u64 {
        let at = origin + Duration::from_secs(i);
        let (rss_mb, peak_mb, commit_mb, heap_mb) = match preset {
            Preset::Breach => {
                // Gently climbing resident set (~+3.3 MB/s) with private commit <= RSS and peak >= RSS.
                let r = 240.0 + (i as f64) * 3.35 + ((i as f64) * 0.5).sin() * 2.1;
                (r, 348.0_f64.max(r + 12.0), r * 0.86, r * 0.48)
            }
            Preset::Rest => {
                // Calm baseline with a visible -34 MB rest drop at sample 18 (commit <= RSS, peak >= RSS).
                let r = if i < 18 {
                    276.0 + ((i as f64) * 0.35).sin() * 1.4
                } else {
                    242.0 + ((i as f64) * 0.25).cos() * 0.6
                };
                (r, 294.0_f64.max(r + 8.0), r * 0.84, r * 0.43)
            }
        };
        // `Usage` is `#[non_exhaustive]`, so fields must be assigned after `default()`.
        #[allow(clippy::field_reassign_with_default)]
        let usage = {
            let mut u = Usage::default();
            u.resident = Some((rss_mb * mb as f64) as u64);
            u.resident_peak = Some((peak_mb * mb as f64) as u64);
            u.private_commit = Some((commit_mb * mb as f64) as u64);
            u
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
        held_peak: if matches!(preset, Preset::Breach) { worst_detail } else { None },
        mean_stages: Some(mean_stages),
        eligible_stage_frames: total,
        dominant_breach_stage: dom_stage,
        caches,
    };
    let proc_view = project_history(&ph, origin, 24);
    PerfSnapshot { window: win, process: proc_view }
}

fn setup_scene(s: &mut App, pane: SessionPane, compact: bool, preset: Preset) {
    open_scene(s);
    s.finish_stream();
    crate::plugin_host::boot_builtin(s, "perf");
    install_seeded(s, build_seeded(preset));
    let Some(sid) = s.active_session_id().map(str::to_owned) else {
        return;
    };
    open_side_tab_for_session(s, &sid, PANEL_KEY, Some(pane), false, false);
    let root = s.panel_root(&sid).to_owned();
    set_panel_compact(s, &root, PANEL_KEY, compact);
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("perf-pr2-bottom-full-breach", |s| setup_scene(s, SessionPane::Bottom, false, Preset::Breach)),
    ("perf-pr2-bottom-tape-breach", |s| setup_scene(s, SessionPane::Bottom, true, Preset::Breach)),
    ("perf-pr2-bottom-full-rest", |s| setup_scene(s, SessionPane::Bottom, false, Preset::Rest)),
    ("perf-pr2-right-full-breach", |s| setup_scene(s, SessionPane::Side, false, Preset::Breach)),
    ("perf-pr2-right-tape-breach", |s| setup_scene(s, SessionPane::Side, true, Preset::Breach)),
    // Alias of right-full-breach captured with `--theme light` for light-mode verification.
    ("perf-pr2-right-full-light", |s| setup_scene(s, SessionPane::Side, false, Preset::Breach)),
    ("perf-pr2-bottom-full-sidebar", |s| {
        crate::scenes::side_tabs(s);
        *s.sidebar_open = true;
        setup_scene(s, SessionPane::Bottom, false, Preset::Breach);
    }),
    ("perf-pr2-bottom-tape-sidebar", |s| {
        crate::scenes::side_tabs(s);
        *s.sidebar_open = true;
        setup_scene(s, SessionPane::Bottom, true, Preset::Breach);
    }),
]);
