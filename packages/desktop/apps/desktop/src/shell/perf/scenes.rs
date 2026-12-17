//! Deterministic headless `--snap` scenes for native `rune_perf_monitor::ui::PerfPanel`
//! visual verification across all four docked layouts (zero JS plugins booted).

use std::rc::Rc;
use std::time::Duration;

use rune::FrameStage;
use rune_perf_monitor::ui::{
    BinMetrics, CacheMetrics, FrameDetail, FramePoint, PanelSnapshot, PerfLayout,
    ProcessMetrics, StageBreakdown, StageMode, VerdictKind, WindowMetrics, compute_frame_ceil,
};
use rune_perf_monitor::{
    Activity, CacheCounts, Capture, FastPathsReport, LatencyHistogram, MemorySample,
    ProcessHistory, Quantile, Readiness, RemountBlockerCounts, RemountFastPathsReport,
    UploadFastPathsReport, UploadRejectCounts, Usage,
};

use crate::stories::scenes::open_scene;
use crate::{App, Route};

use rune_psychoscript::Data;

use super::snapshot::latency_from_hist;
use super::{PERF, PanelMode, process};
use crate::shell::tick_cadence::PerfPollClock;

/// Installs a deterministic frozen [`PanelSnapshot`], optional [`FastPathsReport`], and layout
/// (used strictly by `--snap` scenes).
fn install_seeded(
    app: &mut App,
    snap: PanelSnapshot,
    fast_paths: Option<FastPathsReport>,
    layout: PerfLayout,
    stage_mode: StageMode,
) {
    let slot = app.kernel.slots.get_or_default(&PERF);
    slot.mode = PanelMode::Seeded;
    slot.clear_frozen();
    slot.poll_clock.set(PerfPollClock::Unpolled);
    slot.state.set_layout(layout);
    slot.state.set_stage_mode(stage_mode);
    process::with_feed(|shared| {
        slot.state
            .install_seeded_with_fast_paths(Rc::new(snap), fast_paths);
        slot.state.set_export_recording(false);
        shared.sync_lease_state();
    });
    *slot.plugin_live.borrow_mut() = None;
    slot.reset_live_caches();
}

/// Returns the deterministic headless `--snap` view override, or `Data::Nil` during live runs
/// (retained for `Diagnostics.Get("perf.seed")` compatibility).
pub fn seed_view_data(app: &App) -> Data {
    let Some(slot) = app.kernel.slots.try_untracked(&PERF).filter(|s| s.mode == PanelMode::Seeded)
    else {
        return Data::Nil;
    };
    let layout = slot.state.layout();
    let edge = if layout.is_right() { "right" } else { "bottom" };
    crate::plugin_host::services::map([
        ("edge", Data::String(edge.to_owned())),
        ("compact", Data::Bool(layout.is_compact())),
        ("stageMode", Data::String(slot.state.stage_mode().as_str().to_owned())),
    ])
}

#[derive(Clone, Copy)]
enum Preset {
    /// Windows/Linux streaming breach near 5–8 ms (`Text` culprit, RSS + Peak + Commit).
    Breach,
    /// Realistic ~20 ms `Runtime` (`host`) spike + macOS Footprint 603 / Peak 620 / RSS 775 MB.
    RuntimeSpike,
    /// Calm Rest baseline with -34 MB rest reclaim drop.
    Rest,
}

/// Seeded `fastPaths` aggregate for the full-layout fast-path strip and `CopySummary`.
#[derive(Clone, Copy)]
enum FastPathsSeed {
    /// No observed sample: `fastPaths` omitted and the strip hidden.
    Absent,
    /// GPU window: `LayoutBoundary` remount admission plus `write_instances` prefix diffing.
    Gpu,
    /// No-GPU window: remount counters only; `upload` omitted, never a zero object.
    CpuOnly,
}

/// 1,184 bounded of 1,327 classified remounts (89.2%) across 260 observed frames.
fn seeded_remount() -> RemountFastPathsReport {
    RemountFastPathsReport {
        observed_samples: 260,
        interval_resets: 0,
        bounded: 1_184,
        blockers: RemountBlockerCounts {
            multi_or_items: 46,
            sizing_or_epoch: 21,
            scrollport: 9,
            boundary_style: 14,
            interior_hazard: 32,
            cross_boundary: 18,
            cross_boundary_reasons: Default::default(),
            post_check: 3,
        },
    }
}

/// `write_calls` = `prefix_hits + prefix_fallbacks + no_candidate_calls + patched_calls`
/// (2,318 + 74 + 412 + 156); `reject_reasons` sum to `prefix_fallbacks`; 128 B instances.
fn seeded_upload() -> UploadFastPathsReport {
    UploadFastPathsReport {
        observed_samples: 260,
        interval_resets: 0,
        write_calls: 2_960,
        prefix_hits: 2_318,
        prefix_fallbacks: 74,
        no_candidate_calls: 412,
        patched_calls: 156,
        skipped_prefix_instances: 912_640,
        skipped_prefix_bytes: 116_817_920,
        scanned_instances: 286_410,
        scanned_bytes: 36_660_480,
        compared_instances: 241_208,
        proof_compared_instances: 18_544,
        uploaded_spans: 3_912,
        uploaded_instances: 52_736,
        uploaded_bytes: 6_750_208,
        reject_reasons: UploadRejectCounts {
            no_shadow_baseline: 12,
            stream_or_paint_mismatch: 31,
            device_or_buffer_changed: 0,
            atlas_epoch_changed: 17,
            image_epoch_changed: 6,
            surface_or_env_changed: 4,
            layer_or_effect_active: 3,
            guard_mismatch: 1,
        },
    }
}

impl FastPathsSeed {
    fn report(self) -> Option<FastPathsReport> {
        match self {
            Self::Absent => None,
            Self::Gpu => Some(FastPathsReport {
                remount: seeded_remount(),
                upload: Some(seeded_upload()),
                damage: None,
                paint_keep: None,
                pose_scroll: None,
                pacing: None,
            }),
            Self::CpuOnly => Some(FastPathsReport {
                remount: seeded_remount(),
                upload: None,
                damage: None,
                paint_keep: None,
                pose_scroll: None,
                pacing: None,
            }),
        }
    }
}

fn stages_from_groups(
    host: f64,
    view: f64,
    layout: f64,
    text: f64,
    paint: f64,
    encode_submit: f64,
) -> StageBreakdown {
    StageBreakdown {
        group_ms: [
            ("host", host),
            ("view", view),
            ("layout", layout),
            ("text", text),
            ("paint", paint),
            ("encodeSubmit", encode_submit),
            ("pacing", 0.0),
            // Keep `other` at 0.0 so any gap below `work_ms` is shown as `Unattributed`.
            ("other", 0.0),
        ],
    }
}

fn build_seeded(preset: Preset) -> PanelSnapshot {
    let budget = Duration::from_millis(5);
    let mut hist = LatencyHistogram::new(budget);
    let mut frames = Vec::with_capacity(180);
    let mut worst: Option<(f64, FrameDetail)> = None;
    let mut held_peak: Option<FrameDetail> = None;
    let (mut alloc_sum, mut alloc_count) = (0u128, 0u64);
    let mut inputs = Vec::with_capacity(64);

    let total = 260usize;
    let plot_start = total - 180;

    for i in 0..total {
        let t = i as f64;
        let (work_ms, alloc_kb, input_ms, stage_tuple) = match preset {
            Preset::Breach => {
                let base = 2.05 + 0.45 * (t * 0.19).sin().abs() + 0.24 * (t * 0.43).cos().abs();
                let spike = match i {
                    112 => 3.15,
                    148 => 4.20,
                    149 => 2.55,
                    175 => 5.0 - base,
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
                let alloc = if is_spike {
                    420.0 + spike * 58.0
                } else {
                    44.0 + 26.0 * (t * 0.31).sin().abs()
                };
                let inp = (i % 4 == 0).then_some(w + 1.15);
                (w, alloc, inp, (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms))
            }
            Preset::RuntimeSpike => {
                let base = 2.35 + 0.55 * (t * 0.21).sin().abs() + 0.30 * (t * 0.37).cos().abs();
                let explicit = match i {
                    108 => Some(11.4),
                    136 => Some(14.8),
                    137 => Some(8.6),
                    168 => Some(19.1),
                    192 => Some(13.2),
                    214 => Some(20.4),
                    215 => Some(12.6),
                    238 => Some(16.9),
                    246 => Some(10.8),
                    _ => None,
                };
                let w = explicit.unwrap_or(base);
                let is_spike = explicit.is_some();
                // Frame 214 sums to 20.05 ms of 20.40 ms so 0.35 ms renders as `Unattributed`.
                let (host_ms, text_ms, view_ms, layout_ms, paint_ms, enc_ms) = if i == 214 {
                    (10.80, 3.10, 2.65, 1.70, 1.25, 0.55)
                } else if is_spike {
                    (w * 0.54, w * 0.15, w * 0.12, w * 0.08, w * 0.06, w * 0.03)
                } else {
                    let h = w * 0.22;
                    let tx = w * 0.24;
                    let vw = w * 0.16;
                    let ly = w * 0.16;
                    let pt = w * 0.14;
                    (h, tx, vw, ly, pt, (w - h - tx - vw - ly - pt).max(0.06))
                };
                let alloc = if is_spike {
                    580.0 + w * 24.0
                } else {
                    52.0 + 30.0 * (t * 0.29).sin().abs()
                };
                let inp = (i % 4 == 0).then_some(w + 1.4);
                (w, alloc, inp, (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms))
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
                let inp = (i % 6 == 0).then_some(w + 0.75);
                (w, alloc, inp, (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms))
            }
        };

        hist.push(Duration::from_secs_f64(work_ms / 1_000.0));
        let rolling_p995 = hist.quantile(Quantile::P995).map(BinMetrics::from);

        if i >= plot_start {
            let (host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms) = stage_tuple;
            let alloc_bytes = (alloc_kb * 1024.0) as u64;
            alloc_sum += u128::from(alloc_bytes);
            alloc_count += 1;
            if let Some(inp) = input_ms {
                inputs.push(inp);
            }
            let pt = FramePoint {
                seq: (1000 + i) as u64,
                at_ms: i as f64 * 16.667,
                work_ms: Some(work_ms),
                input_to_frame_ms: input_ms,
                ui_alloc_bytes: Some(alloc_bytes),
                rolling_p995,
            };
            let detail = FrameDetail {
                point: pt,
                stages: Some(stages_from_groups(
                    host_ms, view_ms, layout_ms, text_ms, paint_ms, enc_ms,
                )),
            };
            if matches!(preset, Preset::RuntimeSpike) && i == 168 {
                held_peak = Some(detail);
            }
            if worst.is_none_or(|(prev, _)| work_ms > prev) {
                worst = Some((work_ms, detail));
            }
            frames.push(pt);
        }
    }

    let latest_input_ms = inputs.last().copied();
    let input_to_frame_p95_ms = if inputs.is_empty() {
        None
    } else {
        // `total_cmp` is a total order, so an O(n) selection yields the same p95 as a full sort.
        let idx = ((inputs.len() - 1) * 95) / 100;
        let (_, p95, _) = inputs.select_nth_unstable_by(idx, f64::total_cmp);
        Some(*p95)
    };

    let latency = latency_from_hist(&hist, 200, VerdictKind::from(hist.verdict(200)));
    let p995 = latency.p995;

    let (activity, mean_stages, dom_stage, caches) = match preset {
        Preset::Breach => (
            Activity::Active { drawn_hz: 60.0 },
            stages_from_groups(0.24, 0.30, 0.58, 1.28, 0.49, 0.31),
            Some(FrameStage::SystemFontFallback),
            CacheMetrics {
                memo: CacheCounts::new(41_820, 380),
                paint: CacheCounts::new(28_410, 462),
                app: CacheCounts::new(1_240, 24),
            },
        ),
        Preset::RuntimeSpike => (
            Activity::Active { drawn_hz: 60.0 },
            stages_from_groups(1.64, 0.62, 0.54, 0.78, 0.46, 0.28),
            Some(FrameStage::Runtime),
            CacheMetrics {
                memo: CacheCounts::new(38_940, 512),
                paint: CacheCounts::new(24_180, 610),
                app: CacheCounts::new(1_120, 38),
            },
        ),
        Preset::Rest => (
            Activity::Rest,
            stages_from_groups(0.16, 0.24, 0.36, 0.42, 0.39, 0.19),
            None,
            CacheMetrics {
                memo: CacheCounts::new(54_210, 162),
                paint: CacheCounts::new(38_900, 195),
                app: CacheCounts::new(1_860, 8),
            },
        ),
    };

    let origin = rune::time::now();
    let mut ph = ProcessHistory::default();
    let mb = 1024u64 * 1024u64;
    #[allow(clippy::field_reassign_with_default)]
    let rss_usage = |r: f64, peak_min: f64, peak_add: f64, commit_ratio: f64| {
        let mut u = Usage::default();
        u.resident = Some((r * mb as f64) as u64);
        u.resident_peak = Some((peak_min.max(r + peak_add) * mb as f64) as u64);
        u.private_commit = Some((r * commit_ratio * mb as f64) as u64);
        u
    };
    for i in 0..24u64 {
        let at = origin + Duration::from_secs(i);
        #[allow(clippy::field_reassign_with_default)]
        let (usage, heap_mb) = match preset {
            Preset::Breach => {
                let r = 240.0 + (i as f64) * 3.35 + ((i as f64) * 0.5).sin() * 2.1;
                (rss_usage(r, 348.0, 12.0, 0.86), r * 0.48)
            }
            Preset::RuntimeSpike => {
                let frac = (i as f64) / 23.0;
                let fp = 562.0 + frac * 41.0 + ((i as f64) * 0.6).sin() * if i == 23 { 0.0 } else { 4.2 };
                let rss = 728.0 + frac * 47.0 + ((i as f64) * 0.45).cos() * if i == 23 { 0.0 } else { 5.0 };
                let mut u = Usage::default();
                u.footprint = Some((fp.round() as u64) * mb);
                u.footprint_peak = Some(620 * mb);
                u.resident = Some((rss.round() as u64) * mb);
                (u, 248.0)
            }
            Preset::Rest => {
                let r = if i < 18 { 276.0 + ((i as f64) * 0.35).sin() * 1.4 } else { 242.0 + ((i as f64) * 0.25).cos() * 0.6 };
                (rss_usage(r, 294.0, 8.0, 0.84), r * 0.43)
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

    let ceil_ms = compute_frame_ceil(
        &frames,
        latency.budget_ms as f32,
        p995.map(|b| b.lower_ms as f32),
    );
    let worst_detail = worst.map(|(_, d)| d);
    let window = WindowMetrics {
        revision: 42,
        capture: Capture::Live,
        readiness: Readiness::Ready,
        activity,
        latency,
        ceil_ms: Some(ceil_ms),
        mean_alloc_bytes: (alloc_count > 0).then(|| (alloc_sum as f64) / (alloc_count as f64)),
        input_to_frame_p95_ms,
        latest_input_ms,
        dominant_breach_stage: dom_stage,
        eligible_stage_frames: total,
        mean_stages: Some(mean_stages),
        held_peak: match preset {
            Preset::RuntimeSpike => held_peak,
            Preset::Breach => worst_detail,
            Preset::Rest => None,
        },
        worst: worst_detail,
        caches,
        drawn_frame_count: frames.len(),
        frames,
    };
    PanelSnapshot { window, process: ProcessMetrics::from_history(&ph, 24) }
}

fn perf_scene(
    s: &mut App,
    preset: Preset,
    layout: PerfLayout,
    stage_mode: StageMode,
    setup: impl FnOnce(&mut App),
) {
    perf_scene_with(s, preset, FastPathsSeed::Absent, layout, stage_mode, setup);
}

fn perf_scene_with(
    s: &mut App,
    preset: Preset,
    fast_paths: FastPathsSeed,
    layout: PerfLayout,
    stage_mode: StageMode,
    setup: impl FnOnce(&mut App),
) {
    open_scene(s);
    s.finish_stream();
    setup(s);
    install_seeded(s, build_seeded(preset), fast_paths.report(), layout, stage_mode);
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // 1. Inline Settings page with bottom Full deck (1440x900 dark).
    ("perf-global-settings-bottom-full", |s| perf_scene(s, Preset::Breach, PerfLayout::BottomFull, StageMode::Avg, App::open_settings)),
    // 2. Home screen with sidebar + default 36 pt chromeless bottom Tape (1440x900 dark).
    ("perf-global-home-bottom-tape", |s| perf_scene(s, Preset::Breach, PerfLayout::BottomTape, StageMode::Avg, |s| {
        crate::scenes::side_tabs(s);
        *s.sidebar_open = true;
        s.settings.session_browser = crate::settings::SessionBrowser::Home;
        *s.route = Route::Home;
    })),
    // 3. Session + realistic 20.4 ms `Runtime` spike + macOS Footprint 603 / Peak 620 / RSS 775 MB.
    ("perf-global-runtime-spike", |s| perf_scene(s, Preset::RuntimeSpike, PerfLayout::BottomFull, StageMode::Spike, |_| {})),
    // 4. 52 pt right vertical Tape clear of native titlebar caption buttons (1440x900 dark).
    ("perf-global-right-tape", |s| perf_scene(s, Preset::Breach, PerfLayout::RightTape, StageMode::Avg, |_| {})),
    // 5. 340 pt right Full beside Session + side toggle aligned (1440x900 dark).
    ("perf-global-right-full", |s| perf_scene(s, Preset::Breach, PerfLayout::RightFull, StageMode::Avg, |_| {})),
    // 6. Popped-out `Kind::Settings` window with Light theme parity (1280x800 --theme light).
    ("perf-global-settings-light", |s| perf_scene(s, Preset::Breach, PerfLayout::BottomFull, StageMode::Avg, |s| {
        s.window.kind = crate::windows::Kind::Settings;
        s.open_settings();
    })),
    // 7. Calm rest reference scene (-34 MB reclaim drop).
    ("perf-global-bottom-full-rest", |s| perf_scene(s, Preset::Rest, PerfLayout::BottomFull, StageMode::Avg, |_| {})),
    // 8. Full-height 340 pt right Full with seeded GPU fast-path counters (remount + upload).
    ("perf-global-right-full-fast-paths", |s| perf_scene_with(s, Preset::Breach, FastPathsSeed::Gpu, PerfLayout::RightFull, StageMode::Avg, |_| {})),
    // 9. No-GPU right Full: remount readout only, `upload` omitted rather than zeroed.
    ("perf-global-right-full-no-gpu", |s| perf_scene_with(s, Preset::Rest, FastPathsSeed::CpuOnly, PerfLayout::RightFull, StageMode::Avg, |_| {})),
]);
