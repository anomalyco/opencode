//! `ui.perfChart`: public plugin chart contract backed directly by `rune_perf_monitor::ui`.
//!
//! Keeps one shared GPU vector chart renderer for both the native `PerfPanel` and third-party
//! plugins calling `ui.perfChart(props)`. Live bar charts (`histogram`, `alloc`, `tapeH`, `tapeV`)
//! paint into recycled `Shape` buffers via `El::shape_with_rev` and `build_live_shape`; static
//! snapshots, `stageRing`, and memory sparklines call `build_shape`.

#![forbid(unsafe_code)]

#[cfg(feature = "perf-monitor")]
use std::rc::Rc;

use opencode_plugin_spec::PerfChartKind as SpecChartKind;
use rune::{El, el};
#[cfg(feature = "perf-monitor")]
use rune_perf_monitor::ui::{ChartOpts, PerfChartKind, StageMode, build_shape};
use rune_psychoscript::NodeArgs;

#[cfg(feature = "perf-monitor")]
use crate::plugin_host::cx::{self, Dep};

#[cfg(feature = "perf-monitor")]
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    let raw_kind = a.string("kind").ok_or_else(|| "requires a string `kind` prop".to_owned())?;
    let spec_kind = SpecChartKind::parse(raw_kind)
        .ok_or_else(|| format!("unknown `kind` \"{raw_kind}\""))?;
    let kind = map_kind(spec_kind);
    let stage_mode = match a.string("stageMode") {
        None | Some("avg") => StageMode::Avg,
        Some("spike") => StageMode::Spike,
        Some(other) => return Err(format!("unknown `stageMode` \"{other}\"")),
    };
    let opts = ChartOpts {
        stage_mode,
        ceil_ms: a.number("ceilMs").map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0),
        stroke_width: a.number("strokeWidth").map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0),
        culprit_key: a.string("culpritKey").and_then(static_stage_key),
    };
    let theme = crate::shell::perf::perf_theme(&crate::palette::pal(a.dark()));

    let label = kind.accessible_label();

    // Live bar charts repaint via passive `shape_with_rev`, skipping `Dep::Perf` subscription
    // so 1 Hz snapshot ticks never force JS node remounts.
    if let Some(live) = cx::with_app(|app| crate::shell::perf::live_chart_source(app, kind)).flatten() {
        let rev = Rc::clone(&live.drawn_gen);
        return Ok(el()
            .role("img")
            .label(label)
            .w_full()
            .h_full()
            .paint_contained_self()
            .shape_with_rev(rev, move |sz, scale, shape| {
                live.build_shape(kind, &theme, sz, scale, &opts, shape)
            }));
    }

    cx::read(Dep::Perf);
    let Some(panel_snap) = cx::with_app(|app| crate::shell::perf::snapshot_for_window(app).panel())
    else {
        return Ok(el().role("img").label(label).w_full().h_full());
    };

    Ok(el()
        .role("img")
        .label(label)
        .w_full()
        .h_full()
        .shape_with(move |sz, scale| build_shape(kind, &panel_snap, &theme, sz, scale, &opts)))
}

#[cfg(not(feature = "perf-monitor"))]
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    let raw_kind = a.string("kind").ok_or_else(|| "requires a string `kind` prop".to_owned())?;
    let _ = SpecChartKind::parse(raw_kind)
        .ok_or_else(|| format!("unknown `kind` \"{raw_kind}\""))?;
    match a.string("stageMode") {
        None | Some("avg" | "spike") => {}
        Some(other) => return Err(format!("unknown `stageMode` \"{other}\"")),
    }
    Ok(el().role("img").w_full().h_full())
}

#[cfg(feature = "perf-monitor")]
fn map_kind(kind: SpecChartKind) -> PerfChartKind {
    match kind {
        SpecChartKind::Histogram => PerfChartKind::Histogram,
        SpecChartKind::Alloc => PerfChartKind::Alloc,
        SpecChartKind::TapeH => PerfChartKind::TapeH,
        SpecChartKind::TapeV => PerfChartKind::TapeV,
        SpecChartKind::StageRing => PerfChartKind::StageRing,
        SpecChartKind::MemorySpark => PerfChartKind::MemorySpark,
        SpecChartKind::MemorySparkMini => PerfChartKind::MemorySparkMini,
    }
}

/// Maps dynamic plugin `culpritKey` strings to known static donut slice keys without interning.
#[cfg(feature = "perf-monitor")]
fn static_stage_key(raw: &str) -> Option<&'static str> {
    match raw {
        "host" => Some("host"),
        "text" => Some("text"),
        "layout" => Some("layout"),
        "paint" => Some("paint"),
        "view" => Some("view"),
        "encodeSubmit" => Some("encodeSubmit"),
        "pacing" => Some("pacing"),
        "other" => Some("other"),
        "unattributed" => Some("unattributed"),
        _ => None,
    }
}
