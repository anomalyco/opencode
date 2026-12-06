//! `ui.perfChart`: native GPU vector charts over the current window's live ring or published snapshot.
//!
//! Live frame charts (`histogram`, `alloc`, `tapeH`, `tapeV`) mount via `El::shape_with_rev` keyed
//! on the window's passive `drawn_gen` cell so every real `Drawn` frame updates GPU vector bars
//! directly inside paint with recycled `Shape` storage, zero JS calls, zero layout, and zero
//! sibling repaint. `Seeded` scenes, `stageRing`, and memory sparklines stay on static `.shape_with`.

#![forbid(unsafe_code)]

use opencode_plugin_spec::PerfChartKind;
use rune::{El, el};
use rune_psychoscript::NodeArgs;

use crate::plugin_host::cx::{self, Dep};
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

    cx::read(Dep::Perf);
    let label = kind_label(kind);

    if let Some(src) = cx::with_app(|app| crate::shell::perf::live_chart_source(app, kind)).flatten() {
        let handle = src.handle;
        let budget_ms = src.budget_ms;
        return Ok(el()
            .role("img")
            .label(label)
            .w_full()
            .h_full()
            .paint_contained_self()
            .shape_with_rev(src.drawn_gen, move |sz, scale, shape| {
                handle.build_live_chart(kind, budget_ms, dark, sz, scale, &opts, shape)
            }));
    }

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
