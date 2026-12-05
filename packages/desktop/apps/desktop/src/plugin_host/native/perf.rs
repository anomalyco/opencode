//! `ui.perfChart`: native GPU vector charts over the current window's published `PerfSnapshot`.
//!
//! Reads `Dep::Perf` so standalone mounts stay reactive; inside `plugins/perf/view.js`, surrounding
//! `v.Memo` blocks key on `window.revision` (4 Hz) or `process.revision` (1 Hz), creating a fresh
//! `Rc<ShapeBuilder>` only when data changes so Rune repaints strictly the updated chart rect.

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
