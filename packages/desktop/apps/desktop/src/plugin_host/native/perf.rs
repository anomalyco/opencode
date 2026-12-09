//! `ui.perfChart`: native GPU vector charts over the current window's live ring or published snapshot.
//!
//! Live charts mount via `El::shape_with_rev` with `paint_contained_self()` and skip
//! `cx::read(Dep::Perf)` so neither frame-synced bar charts (`histogram`, `alloc`, `tapeH`, `tapeV`)
//! nor published-snapshot charts (`stageRing`, `memorySpark`, `memorySparkMini`) trigger 1 Hz view
//! invalidations or JS node remounts. Only `Seeded` scenes (and pre-install fallbacks) subscribe to
//! `Dep::Perf` and use static `.shape_with`.

#![forbid(unsafe_code)]

use opencode_plugin_spec::PerfChartKind;
use rune::{El, el};
use rune_psychoscript::NodeArgs;

use crate::plugin_host::cx::{self, Dep};
use crate::shell::perf::LiveChartSource;
use crate::shell::perf::charts::{ChartOpts, StageMode, build_shape};

pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    let raw_kind = a.string("kind").ok_or_else(|| "requires a string `kind` prop".to_owned())?;
    let kind = PerfChartKind::parse(raw_kind)
        .ok_or_else(|| format!("unknown `kind` \"{raw_kind}\""))?;
    let stage_mode = match a.string("stageMode") {
        None | Some("avg") => StageMode::Avg,
        Some("spike") => StageMode::Spike,
        Some(other) => return Err(format!("unknown `stageMode` \"{other}\"")),
    };
    let opts = ChartOpts {
        stage_mode,
        ceil_ms: a.number("ceilMs").map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0),
        stroke_width: a.number("strokeWidth").map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0),
        culprit_key: a.string("culpritKey").filter(|s| !s.is_empty()).map(str::to_owned),
    };
    let dark = a.dark();
    let label = kind_label(kind);

    // Live charts repaint strictly via passive `shape_with_rev` cells (`drawn_gen`, `stage_gen`,
    // `mem_gen`), so check `live_chart_source` BEFORE `cx::read(Dep::Perf)` to avoid subscribing
    // live chart subtrees to 1 Hz snapshot invalidations. Keeping `memorySpark*` passive is
    // intentional so quiet sub-MB noise (identical rounded labels) preserves idle-paint skips and
    // `App::on_rest`; any label change or real draw repaints it immediately. (`work_budget` is
    // immutable; `Live -> Seeded` flips the monotonic `seeded` rev key in JS.)
    if let Some(src) = cx::with_app(|app| crate::shell::perf::live_chart_source(app, kind)).flatten() {
        let base = el().role("img").label(label).w_full().h_full().paint_contained_self();
        return Ok(match src {
            LiveChartSource::Bar { drawn_gen, handle, budget_ms } => {
                base.shape_with_rev(drawn_gen, move |sz, scale, shape| {
                    handle.build_live_chart(kind, budget_ms, dark, sz, scale, &opts, shape)
                })
            }
            LiveChartSource::Snap { rev, snap } => {
                base.shape_with_rev(rev, move |sz, scale, shape| {
                    let Ok(guard) = snap.try_borrow() else {
                        return shape;
                    };
                    let Some(s) = guard.as_ref() else {
                        return shape;
                    };
                    build_shape(kind, s, dark, sz, scale, &opts)
                })
            }
        });
    }

    cx::read(Dep::Perf);
    let Some(snap) = cx::with_app(crate::shell::perf::snapshot_for_window) else {
        return Ok(el().role("img").label(label).w_full().h_full());
    };

    Ok(el()
        .role("img")
        .label(label)
        .w_full()
        .h_full()
        .shape_with(move |sz, scale| build_shape(kind, &snap, dark, sz, scale, &opts)))
}

fn kind_label(kind: PerfChartKind) -> &'static str {
    match kind {
        PerfChartKind::Histogram => "Frame time histogram",
        PerfChartKind::Alloc => "UI allocations lane",
        PerfChartKind::TapeH | PerfChartKind::TapeV => "Frame time tape",
        PerfChartKind::StageRing => "Stage attribution ring",
        PerfChartKind::MemorySpark | PerfChartKind::MemorySparkMini => "Process memory sparkline",
    }
}
