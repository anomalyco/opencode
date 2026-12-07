//! Native GPU vector chart builders (`rune::Shape`) for `ui.perfChart`.
//!
//! Replaces the JS RGBA8 software rasterizer (`plugins/perf/{charts,raster}.js`) so 4 Hz frame and
//! 1 Hz memory redraws emit vector primitives directly into Rune's uber-quad pass with zero
//! `ArrayBuffer` allocations, zero `ImageAtlas` shelf uploads, and zero whole-window damage.
//!
//! Design invariants (`anomaly-design` / `oc-2`):
//! - Transparent background: parent `chartTray` fills `surface-1` directly beneath the shape.
//! - Pure achromatic charcoal palette; every sRGB8 constant decoded via `rune::color::srgb_decode`.
//! - Shared `compute_frame_ceil` with `snapshot.rs` so Y-axis text labels always match bar scale.
//! - Strict vermilion restraint: ONLY bar tips strictly `ms > budget` (never `>=`), over-ceiling
//!   cap ticks (`ms > ceil`), and the `#1` verified breach culprit arc (`culprit_key`) on `stageRing`.
//! - Analytic `ShapeGradient::vertical` (`LinearAngle`) on `Shape::rect_gradient` bars so Rune hits
//!   `try_push_rect_gradient` (single quad instance per bar, zero triangulation).

#![forbid(unsafe_code)]

use std::f32::consts::{FRAC_PI_2, TAU};

use opencode_plugin_spec::PerfChartKind;
use rune::color::srgb_decode;
use rune::{Color, LineCap, Shape, ShapeGradient};

use super::live_ring::{
    LiveBar, LiveBarRing, PLOT_CAP, PixelGrid, base_ceil_for_budget, ceil_rung_for_max,
    push_collinear_pt, sanitize_budget_ms,
};
use super::snapshot::{PerfFrameDetail, PerfPoint, PerfSnapshot, PerfStages, PerfWindow};

const RESIDUAL_EPS_MS: f64 = 0.05;
const RING_FULL_STEPS: usize = 144;
const RING_STEP_DEG: f32 = 2.5;
const RING_KERF_DEG: f32 = 1.5;

/// 6 known stage groups including `host` (`Runtime` + `Redraw`), paired with `STAGE_RAMPS` index.
const STAGE_DEFS: [(&str, usize); 6] = [
    ("host", 5),
    ("text", 4),
    ("layout", 3),
    ("paint", 2),
    ("view", 1),
    ("encodeSubmit", 0),
];

/// Attribution source for [`PerfChartKind::StageRing`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StageMode {
    #[default]
    Avg,
    Spike,
}

/// Optional chart configuration parsed from `ui.perfChart` props.
#[derive(Clone, Debug, Default)]
pub struct ChartOpts {
    pub stage_mode: StageMode,
    pub ceil_ms: Option<f32>,
    pub stroke_width: Option<f32>,
    pub culprit_key: Option<String>,
}

const DARK_STAGE_RGB: [u32; 9] = [
    0x2f2f2f, 0x434343, 0x5a5a5a, 0x787878, 0xa4a4a4, 0xdcdcdc, 0x4e4e4e, 0x393939, 0x262626,
];
const LIGHT_STAGE_RGB: [u32; 9] = [
    0xdcdcdc, 0xc2c2c2, 0xa0a0a0, 0x767676, 0x4c4c4c, 0x242424, 0xb2b2b2, 0xcfcfcf, 0xe6e6e6,
];

struct Palette {
    over: Color,
    budget: Color,
    alloc: Color,
    bar_calm: Color,
    bar_calm_top: Color,
    vermilion: Color,
    vermilion_top: Color,
    p995: Color,
    line: Color,
    heap: Color,
    peak: Color,
    rest: Color,
    track: Color,
    ram_grad_top: f32,
    stages: [Color; 9],
}

#[inline]
fn srgb_u24(rgb: u32, a: f32) -> Color {
    Color {
        r: srgb_decode(f32::from(((rgb >> 16) & 0xff) as u8) / 255.0),
        g: srgb_decode(f32::from(((rgb >> 8) & 0xff) as u8) / 255.0),
        b: srgb_decode(f32::from((rgb & 0xff) as u8) / 255.0),
        a,
    }
}

fn palette(dark: bool) -> Palette {
    let (ink, raw_stages) = if dark { (Color::WHITE, DARK_STAGE_RGB) } else { (Color::BLACK, LIGHT_STAGE_RGB) };
    Palette {
        over: ink.alpha(if dark { 0.028 } else { 0.025 }),
        budget: ink.alpha(if dark { 0.22 } else { 0.20 }),
        alloc: ink.alpha(if dark { 0.36 } else { 0.30 }),
        bar_calm: srgb_u24(if dark { 0x7a7a7a } else { 0x707070 }, 1.0),
        bar_calm_top: srgb_u24(if dark { 0x9a9a9a } else { 0x4f4f4f }, 1.0),
        vermilion: srgb_u24(if dark { 0xf17471 } else { 0xb82d35 }, 1.0),
        vermilion_top: srgb_u24(if dark { 0xf78e8b } else { 0xcc424a }, 1.0),
        p995: srgb_u24(if dark { 0xe8e8e8 } else { 0x161616 }, 0.92),
        line: srgb_u24(if dark { 0xfafafa } else { 0x161616 }, 1.0),
        heap: ink.alpha(if dark { 0.26 } else { 0.24 }),
        peak: ink.alpha(if dark { 0.24 } else { 0.22 }),
        rest: ink.alpha(if dark { 0.52 } else { 0.46 }),
        track: ink.alpha(0.08),
        ram_grad_top: if dark { 0.14 } else { 0.12 },
        stages: raw_stages.map(|c| srgb_u24(c, 1.0)),
    }
}

/// Auto-expanding Y-axis ceiling shared between `ui.perfChart` and `Diagnostics.PerfSummary()`.
///
/// Stays at `max(8.0, budget * 1.6)` when `max_seen <= base_ceil`; otherwise selects the smallest
/// rung in `[8, 16, 24, 32, 48, 64]` covering `max_seen * 1.08`.
pub(crate) fn compute_frame_ceil(frames: &[PerfPoint], budget_ms: f32, latest_p995: Option<f32>) -> f32 {
    let mut max_seen = 0.0f64;
    for pt in tail_slice(frames, PLOT_CAP) {
        if let Some(ms) = pt.work_ms.filter(|v| v.is_finite()) {
            max_seen = max_seen.max(ms);
        }
        if let Some(q) = pt.rolling_p995.as_ref().map(|b| b.lower_ms).filter(|v| v.is_finite()) {
            max_seen = max_seen.max(q);
        }
    }
    if let Some(lp) = latest_p995.filter(|v| v.is_finite()) {
        max_seen = max_seen.max(f64::from(lp));
    }
    ceil_rung_for_max(max_seen, budget_ms)
}

/// Builds a live GPU vector [`Shape`] into a recycled buffer (`El::shape_with_rev`) directly from
/// [`LiveBarRing`]. Honors `opts.ceil_ms` so the budget hairline and JS Y-axis labels never disagree
/// mid-interval; transient spikes above `opts.ceil_ms` draw with the vermilion over-ceiling cap tick.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_live_shape(
    kind: PerfChartKind,
    ring: &LiveBarRing,
    budget_ms: f32,
    fallback_ceil: f32,
    dark: bool,
    sz: [f32; 2],
    scale: f32,
    opts: &ChartOpts,
    shape: Shape,
) -> Shape {
    let [w, h] = sz;
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return shape;
    }
    let sc = if scale.is_finite() && scale > 0.0 { scale.max(0.25) } else { 1.0 };
    let budget = sanitize_budget_ms(budget_ms);
    let ceil = match opts.ceil_ms {
        Some(c) if c.is_finite() && c >= budget => c,
        _ if fallback_ceil.is_finite() && fallback_ceil >= budget => fallback_ceil,
        _ => base_ceil_for_budget(budget),
    };
    let pal = palette(dark);
    match kind {
        PerfChartKind::Histogram | PerfChartKind::TapeH => {
            let grid = PixelGrid::for_span(w, sc);
            let count = ring.len().min(grid.visible);
            render_vertical_bars(shape, ring.iter_tail(count), count, grid, [budget, ceil], &pal, [w, h], kind == PerfChartKind::Histogram)
        }
        PerfChartKind::Alloc => {
            let grid = PixelGrid::for_span(w, sc);
            let count = ring.len().min(grid.visible);
            render_alloc_bars(shape, ring.iter_tail(count), count, ring.max_alloc_bytes(), grid, &pal, h)
        }
        PerfChartKind::TapeV => {
            let grid = PixelGrid::for_span(h, sc);
            let count = ring.len().min(grid.visible);
            render_tape_v_bars(shape, ring.iter_tail(count), count, grid, [budget, ceil], &pal, [w, h])
        }
        _ => shape,
    }
}

/// Builds the GPU vector [`Shape`] for `kind` at laid-out element size `sz` (points) and display `scale`.
pub fn build_shape(
    kind: PerfChartKind,
    snap: &PerfSnapshot,
    dark: bool,
    sz: [f32; 2],
    scale: f32,
    opts: &ChartOpts,
) -> Shape {
    let [w, h] = sz;
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return Shape::new();
    }
    let sc = if scale.is_finite() && scale > 0.0 { scale.max(0.25) } else { 1.0 };
    let pal = palette(dark);
    match kind {
        PerfChartKind::Histogram | PerfChartKind::TapeH => {
            let range = resolve_budget_and_ceil(snap, opts.ceil_ms);
            let grid = PixelGrid::for_span(w, sc);
            let tail = tail_slice(&snap.window.frames, grid.visible);
            render_vertical_bars(Shape::new(), tail.iter().map(LiveBar::from_point), tail.len(), grid, range, &pal, [w, h], kind == PerfChartKind::Histogram)
        }
        PerfChartKind::Alloc => {
            let retained = tail_slice(&snap.window.frames, PLOT_CAP);
            let max_bytes = retained.iter().filter_map(|pt| pt.ui_alloc_bytes).max().unwrap_or(0);
            let grid = PixelGrid::for_span(w, sc);
            let tail = tail_slice(retained, grid.visible);
            render_alloc_bars(Shape::new(), tail.iter().map(LiveBar::from_point), tail.len(), max_bytes, grid, &pal, h)
        }
        PerfChartKind::TapeV => {
            let range = resolve_budget_and_ceil(snap, opts.ceil_ms);
            let grid = PixelGrid::for_span(h, sc);
            let tail = tail_slice(&snap.window.frames, grid.visible);
            render_tape_v_bars(Shape::new(), tail.iter().map(LiveBar::from_point), tail.len(), grid, range, &pal, [w, h])
        }
        PerfChartKind::StageRing => build_stage_ring(&snap.window, &pal, w, h, opts),
        PerfChartKind::MemorySpark => build_memory_spark(snap, &pal, w, h, sc, false),
        PerfChartKind::MemorySparkMini => build_memory_spark(snap, &pal, w, h, sc, true),
    }
}

#[inline]
fn tail_slice(frames: &[PerfPoint], max_len: usize) -> &[PerfPoint] {
    &frames[frames.len().saturating_sub(max_len)..]
}

#[inline]
fn resolve_budget_and_ceil(snap: &PerfSnapshot, override_ceil: Option<f32>) -> [f32; 2] {
    let budget = sanitize_budget_ms(snap.window.latency.budget_ms as f32);
    let ceil = match override_ceil.or(snap.window.ceil_ms) {
        Some(c) if c.is_finite() && c >= budget => c,
        _ => compute_frame_ceil(
            &snap.window.frames,
            budget,
            snap.window.latency.p995.as_ref().map(|b| b.lower_ms as f32),
        ),
    };
    [budget, ceil.max(budget)]
}

#[inline]
fn hairline(px: f32, limit: f32) -> f32 {
    0.75f32.clamp(px.min(limit), limit)
}

/// Shared vertical-bar builder for `histogram` (`full = true`) and `tapeH` (`full = false`).
///
/// Histogram vertical geometry (`pad_top = 3`, `plot_h = (h - 4).max(10)`) matches the pinned Y-axis
/// text labels in `plugins/perf/view.js`.
#[allow(clippy::too_many_arguments)]
fn render_vertical_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    grid: PixelGrid,
    [budget, ceil]: [f32; 2],
    pal: &Palette,
    [w, h]: [f32; 2],
    full: bool,
) -> Shape {
    let px = grid.px;
    let pad_top = (if full { 3.0f32 } else { 2.0f32 }).min(h * 0.25);
    let pad_bot = 1.0f32.min(h * 0.25);
    let plot_h = if full && h >= 14.0 { h - 4.0 } else { (h - pad_top - pad_bot).max(1.0) };
    let y_zero = (pad_top + plot_h).min(h);
    let y_budget_f = pad_top + plot_h * (1.0 - budget / ceil);
    let y_budget = y_budget_f.clamp(0.0, (y_zero - px).max(0.0));

    if y_budget > 0.0 {
        shape = shape.rect([0.0, 0.0, w, y_budget], pal.over);
    }

    let bar_w = grid.bar_pt;
    let inv_ceil = 1.0 / ceil;
    let cap_h = (if full { 2.0f32 } else { 1.5f32 }).min(h);
    let calm_span = (y_zero - y_budget).max(1e-3);
    let tip_span = (y_budget - pad_top).max(1e-3);
    let base_max = (y_zero - 1.0).max(y_budget);
    let tip_max = (y_budget - px).max(0.0);
    let mut p995_runs: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut p995_pts = if full { Vec::with_capacity(32) } else { Vec::new() };

    for (i, bar) in bars.enumerate() {
        let x0 = grid.slot_pos(i, count);
        if let Some(ms) = bar.work_ms_pos() {
            let y_base = (pad_top + plot_h * (1.0 - ms.min(budget) * inv_ceil)).clamp(y_budget, base_max);
            let bh = y_zero - y_base;
            if bh > 0.0 {
                shape = if full {
                    let t = ((y_base - y_budget) / calm_span).clamp(0.0, 1.0);
                    let top = pal.bar_calm_top.mix(pal.bar_calm, t);
                    shape.rect_gradient([x0, y_base, bar_w, bh], ShapeGradient::vertical(top, pal.bar_calm))
                } else {
                    shape.rect([x0, y_base, bar_w, bh], pal.bar_calm_top)
                };
            }
            // Strict geometric boundary: vermilion ONLY for frames strictly `ms > budget`.
            if ms > budget {
                if y_budget > 0.0 {
                    let y_top_f = pad_top + plot_h * (1.0 - ms.min(ceil) * inv_ceil);
                    if y_budget_f - y_top_f > 0.15 {
                        let y_top = y_top_f.clamp(0.0, tip_max);
                        let th = y_budget - y_top;
                        if th > 0.0 {
                            shape = if full {
                                let t = ((y_top - pad_top) / tip_span).clamp(0.0, 1.0);
                                let top = pal.vermilion_top.mix(pal.vermilion, t);
                                shape.rect_gradient([x0, y_top, bar_w, th], ShapeGradient::vertical(top, pal.vermilion))
                            } else {
                                shape.rect([x0, y_top, bar_w, th], pal.vermilion)
                            };
                        }
                    }
                }
                if ms > ceil {
                    shape = shape.rect([x0, 0.0, bar_w, cap_h], pal.vermilion);
                }
            }
        }
        if full {
            if let Some(q) = bar.p995_ms_opt() {
                push_collinear_pt(&mut p995_pts, x0 + bar_w * 0.5, pad_top + plot_h * (1.0 - q.clamp(0.0, ceil) * inv_ceil));
            } else if p995_pts.len() >= 2 {
                p995_runs.push(std::mem::take(&mut p995_pts));
            } else {
                p995_pts.clear();
            }
        }
    }

    let line_h = hairline(px, h);
    shape = shape.rect([0.0, y_budget.min(h - line_h), w, line_h], pal.budget);
    for run in p995_runs { shape = shape.stroke(run, 1.25, pal.p995); }
    if p995_pts.len() >= 2 { shape = shape.stroke(p995_pts, 1.25, pal.p995); }
    shape
}

/// Slim monochrome UI allocation lane synced with the 180-frame ring on the same integer grid.
fn render_alloc_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    max_bytes: u64,
    grid: PixelGrid,
    pal: &Palette,
    h: f32,
) -> Shape {
    if max_bytes == 0 || count == 0 {
        return shape;
    }
    let pad = 1.0f32.min(h * 0.25);
    let plot_h = (h - pad * 2.0).max(1.0);
    let y_zero = (h - pad).max(1.0);
    let min_bar = 1.0f32.min(plot_h);
    let inv_max = plot_h / (max_bytes as f32);

    for (i, bar) in bars.enumerate() {
        if let Some(b) = bar.alloc_bytes.filter(|&b| b > 0) {
            let bh = ((b as f32) * inv_max).clamp(min_bar, y_zero);
            shape = shape.rect([grid.slot_pos(i, count), (y_zero - bh).max(0.0), grid.bar_pt, bh], pal.alloc);
        }
    }
    shape
}

/// Vertical seismograph wall tape (`Right · Tape`: bars grow left -> right, newest at bottom).
fn render_tape_v_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    grid: PixelGrid,
    [budget, ceil]: [f32; 2],
    pal: &Palette,
    [w, h]: [f32; 2],
) -> Shape {
    let px = grid.px;
    let pad_left = 1.0f32.min(w * 0.25);
    let plot_w = (w - pad_left - 2.5).max((w - pad_left).clamp(0.5, 1.0));
    let line_w = hairline(px, w);
    let xb_max = (w - line_w).max(0.0);
    let xb_min = (pad_left + px).min(xb_max);
    let x_budget_f = pad_left + (plot_w * budget) / ceil;
    let x_budget = x_budget_f.clamp(xb_min, xb_max);
    // Start breach vermilion strictly right of the budget hairline so the hairline blends over calm/bg.
    let x_tip_start = (x_budget + line_w).min(w);

    if x_tip_start < w {
        shape = shape.rect([x_tip_start, 0.0, w - x_tip_start, h], pal.over);
    }

    let bar_h = grid.bar_pt;
    let inv_ceil = plot_w / ceil;
    let base_min = (pad_left + 1.0).min(x_tip_start);
    let tip_min = (x_tip_start + px).min(w);
    let cap_w = 1.75f32.min((w - x_tip_start).max(0.0));

    for (i, bar) in bars.enumerate() {
        let Some(ms) = bar.work_ms_pos() else {
            continue;
        };
        let y0 = grid.slot_pos(i, count);
        let base_end = (pad_left + ms.min(budget) * inv_ceil).clamp(base_min, x_tip_start);
        if base_end > pad_left {
            shape = shape.rect([pad_left, y0, base_end - pad_left, bar_h], pal.bar_calm_top);
        }
        if ms > budget {
            if x_tip_start < w {
                let x_end_f = pad_left + ms.min(ceil) * inv_ceil;
                if x_end_f - x_budget_f > 0.15 {
                    let tip_end = x_end_f.clamp(tip_min, w);
                    if tip_end > x_tip_start {
                        shape = shape.rect([x_tip_start, y0, tip_end - x_tip_start, bar_h], pal.vermilion);
                    }
                }
            }
            if ms > ceil {
                let cw = if cap_w > 0.0 { cap_w } else { 1.75f32.min(w) };
                shape = shape.rect([w - cw, y0, cw, bar_h], pal.vermilion);
            }
        }
    }

    shape.rect([x_budget, 0.0, line_w, h], pal.budget)
}

fn group_lookup(stages: &PerfStages, key: &str) -> f64 {
    stages
        .group_ms
        .iter()
        .find(|&&(k, _)| k == key)
        .map_or(0.0, |&(_, v)| if v.is_finite() { v.max(0.0) } else { 0.0 })
}

struct StageSlice {
    key: &'static str,
    ramp: usize,
    ms: f64,
}

fn extract_stage_slices(stages: &PerfStages, ref_work_ms: Option<f64>) -> (Vec<StageSlice>, f64) {
    let ref_work = ref_work_ms.filter(|v| v.is_finite());
    let mut slices = Vec::with_capacity(9);
    let mut known_sum = 0.0f64;
    for (key, ramp) in STAGE_DEFS {
        let ms = group_lookup(stages, key);
        known_sum += ms;
        slices.push(StageSlice { key, ramp, ms });
    }
    let explicit_other = group_lookup(stages, "other");
    let raw_pacing = group_lookup(stages, "pacing");
    let mut pacing_ms = 0.0f64;
    if raw_pacing >= 0.005
        && let Some(rw) = ref_work
        && known_sum + explicit_other + raw_pacing <= rw + RESIDUAL_EPS_MS
    {
        pacing_ms = raw_pacing;
        slices.push(StageSlice { key: "pacing", ramp: 6, ms: pacing_ms });
    }
    slices.sort_by(|a, b| b.ms.total_cmp(&a.ms));

    let measured_sum = known_sum + pacing_ms + explicit_other;
    let mut total = known_sum + pacing_ms;
    if explicit_other >= 0.005 {
        slices.push(StageSlice { key: "other", ramp: 7, ms: explicit_other });
        total += explicit_other;
    }
    if measured_sum > 0.0
        && let Some(rw) = ref_work
        && rw > 0.0
    {
        let unattributed = (rw - total).max(0.0);
        if unattributed >= RESIDUAL_EPS_MS {
            slices.push(StageSlice { key: "unattributed", ramp: 8, ms: unattributed });
            total += unattributed;
        }
    }
    slices.retain(|s| s.ms > 0.0);
    (slices, total)
}

fn pick_worst_spike(win: &PerfWindow) -> Option<&PerfFrameDetail> {
    match (win.held_peak.as_ref(), win.worst.as_ref()) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => {
            let aw = a.point.work_ms.filter(|v| v.is_finite()).unwrap_or(-1.0);
            let bw = b.point.work_ms.filter(|v| v.is_finite()).unwrap_or(-1.0);
            if bw > aw { Some(b) } else if aw > bw || a.stages.is_some() { Some(a) } else { Some(b) }
        }
    }
}

fn annulus_closed(cx: f32, cy: f32, r_in: f32, r_out: f32) -> Vec<[f32; 2]> {
    let ring: Vec<_> = (0..RING_FULL_STEPS)
        .map(|i| {
            let (s, c) = ((i as f32 / RING_FULL_STEPS as f32) * TAU - FRAC_PI_2).sin_cos();
            ([cx + r_in * c, cy + r_in * s], [cx + r_out * c, cy + r_out * s])
        })
        .collect();
    let mut pts = Vec::with_capacity(RING_FULL_STEPS * 6);
    for i in 0..RING_FULL_STEPS {
        let (i0, o0) = ring[i];
        let (i1, o1) = ring[(i + 1) % RING_FULL_STEPS];
        pts.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    }
    pts
}

fn annulus_arc(cx: f32, cy: f32, r_in: f32, r_out: f32, a0_deg: f32, a1_deg: f32) -> Vec<[f32; 2]> {
    let sweep = (a1_deg - a0_deg).max(0.0);
    let steps = (sweep / RING_STEP_DEG).ceil().max(1.0) as usize;
    let mut pts = Vec::with_capacity(steps * 6);
    let pt = |deg: f32| {
        let (s, c) = (deg.to_radians() - FRAC_PI_2).sin_cos();
        ([cx + r_in * c, cy + r_in * s], [cx + r_out * c, cy + r_out * s])
    };
    let (mut pi, mut po) = pt(a0_deg);
    for step in 1..=steps {
        let (ci, co) = pt(a0_deg + sweep * (step as f32 / steps as f32));
        pts.extend_from_slice(&[pi, po, co, pi, co, ci]);
        pi = ci;
        po = co;
    }
    pts
}

/// Hollow F3 stage donut ring (`1.5°` radial kerfs, translucent track with zero double-blending).
fn build_stage_ring(win: &PerfWindow, pal: &Palette, w: f32, h: f32, opts: &ChartOpts) -> Shape {
    let s = w.min(h);
    let sw = opts.stroke_width.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(6.5).min(s * 0.5);
    let half_free = ((s - sw) * 0.5).max(0.0);
    let r = (half_free - 1.0).max(8.0f32.min(half_free));
    let (r_in, r_out) = ((r - sw * 0.5).max(0.0), r + sw * 0.5);
    if r_out <= r_in {
        return Shape::new();
    }
    let (cx, cy) = (w * 0.5, h * 0.5);

    let resolved = match opts.stage_mode {
        StageMode::Spike => pick_worst_spike(win).and_then(|f| {
            let ref_work = f.point.work_ms.filter(|v| v.is_finite());
            let (slices, total) = extract_stage_slices(f.stages.as_ref()?, ref_work);
            Some((slices, ref_work.unwrap_or(total)))
        }),
        StageMode::Avg => win.mean_stages.as_ref().map(|st| {
            let ref_work = win.latency.mean_ms.filter(|v| v.is_finite());
            let (slices, total) = extract_stage_slices(st, ref_work);
            (slices, if total > 0.0 { total } else { ref_work.unwrap_or(0.0) })
        }),
    };
    let Some((slices, center_ms)) = resolved else {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [pal.track]);
    };
    let slice_sum: f64 = slices.iter().map(|s| s.ms).sum();
    let denom = if center_ms.is_finite() && center_ms > slice_sum { center_ms } else { slice_sum };
    if slices.is_empty() || denom <= 0.0 {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [pal.track]);
    }

    let kerf = if slices.len() > 1 { RING_KERF_DEG } else { 0.0 };
    let culprit = opts.culprit_key.as_deref();
    let mut angle = 0.0f32;
    let mut arcs = Vec::with_capacity(slices.len());
    for sl in &slices {
        let sweep = ((sl.ms / denom) * 360.0) as f32;
        let draw = (sweep - kerf).max(0.0);
        if draw >= 0.4 {
            let col = if culprit == Some(sl.key) {
                pal.vermilion
            } else {
                pal.stages.get(sl.ramp).copied().unwrap_or(pal.bar_calm)
            };
            let a0 = angle + kerf * 0.5;
            arcs.push((a0, a0 + draw, col, draw >= 359.5));
        }
        angle += sweep;
    }

    if arcs.len() == 1 && arcs[0].3 {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [arcs[0].2]);
    }
    let mut shape = Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [pal.track]);
    for (a0, a1, col, _) in arcs {
        shape = shape.triangles(annulus_arc(cx, cy, r_in, r_out, a0, a1), [col]);
    }
    shape
}

fn push_dashed_polyline(
    mut shape: Shape,
    pts: &[[f32; 2]],
    width: f32,
    dash: [f32; 2],
    color: Color,
) -> Shape {
    const EPS: f64 = 1e-6;
    let (dash_on, dash_off) = (f64::from(dash[0]), f64::from(dash[1]));
    let period = dash_on + dash_off;
    if pts.len() < 2 || !(period.is_finite() && dash_on > EPS && dash_off > EPS) {
        return shape;
    }
    let flush = |s: Shape, run: &mut Vec<[f32; 2]>| -> Shape {
        if run.len() >= 2 {
            s.stroke_with(std::mem::take(run), false, width, LineCap::Butt, color)
        } else {
            run.clear();
            s
        }
    };
    let mut phase = 0.0f64;
    let mut run: Vec<[f32; 2]> = Vec::new();
    for seg in pts.windows(2) {
        let (x0, y0) = (f64::from(seg[0][0]), f64::from(seg[0][1]));
        let (x1, y1) = (f64::from(seg[1][0]), f64::from(seg[1][1]));
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = dx.hypot(dy);
        if !(len.is_finite() && len > EPS) {
            continue;
        }
        let inv = 1.0 / len;
        let mut cursor = 0.0f64;
        while cursor < len - EPS {
            let on = phase < dash_on;
            let rem = if on { dash_on - phase } else { period - phase };
            if rem <= EPS {
                if on {
                    phase = dash_on;
                    shape = flush(shape, &mut run);
                } else {
                    phase = 0.0;
                }
                continue;
            }
            let next = (cursor + rem.min(len - cursor)).min(len);
            if next <= cursor {
                break;
            }
            if on {
                if run.is_empty() {
                    let t0 = cursor * inv;
                    run.push([(x0 + dx * t0) as f32, (y0 + dy * t0) as f32]);
                }
                let t1 = next * inv;
                run.push([(x0 + dx * t1) as f32, (y0 + dy * t1) as f32]);
            } else {
                shape = flush(shape, &mut run);
            }
            phase += next - cursor;
            if on && phase >= dash_on - EPS {
                phase = dash_on;
                shape = flush(shape, &mut run);
            } else if !on && phase >= period - EPS {
                phase = 0.0;
            }
            cursor = next;
        }
    }
    flush(shape, &mut run)
}

/// Process memory area sparkline (`memorySpark` / `memorySparkMini`).
///
/// Apples-to-apples: macOS `footprint`, Windows EX2 `anonymous_resident` (no peak), else `resident`.
fn build_memory_spark(snap: &PerfSnapshot, pal: &Palette, w: f32, h: f32, scale: f32, mini: bool) -> Shape {
    let samples = &snap.process.samples;
    let Some(latest) = samples.last() else { return Shape::new(); };
    let use_fp = latest.footprint_bytes.is_some();
    let use_pws = !use_fp && cfg!(target_os = "windows") && latest.anonymous_resident_bytes.is_some();

    let mut primary = Vec::with_capacity(samples.len());
    let mut heap = Vec::new();
    let mut peak_val: Option<f64> = None;
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut t_min, mut t_max) = (f64::INFINITY, f64::NEG_INFINITY);

    for (i, s) in samples.iter().enumerate() {
        let at = if s.at_ms.is_finite() { s.at_ms } else { (i as f64) * 1000.0 };
        t_min = t_min.min(at);
        t_max = t_max.max(at);
        let (raw_v, raw_pk) = match (use_fp, use_pws) {
            (true, _) => (s.footprint_bytes, s.footprint_peak_bytes),
            (false, true) => (s.anonymous_resident_bytes, None),
            (false, false) => (s.resident_bytes, s.resident_peak_bytes),
        };
        if let Some(v) = raw_v.map(|b| b as f64) {
            primary.push((i, at, v));
            (lo, hi) = (lo.min(v), hi.max(v));
        }
        if let Some(pk) = raw_pk.map(|b| b as f64) {
            peak_val = Some(peak_val.map_or(pk, |cur| cur.max(pk)));
        }
        if !mini && let Some(hb) = s.heap_live_bytes.filter(|&b| b >= 0).map(|b| b as f64) {
            heap.push((i, at, hb));
            (lo, hi) = (lo.min(hb), hi.max(hb));
        }
    }
    if !mini && let Some(pk) = peak_val {
        hi = hi.max(pk);
    }
    if primary.len() < 2 || !lo.is_finite() || !hi.is_finite() {
        return Shape::new();
    }

    let px = 1.0 / scale;
    let pad_x = (if mini { 2.0f32 } else { 4.0f32 }).min(((w - 1.0) * 0.5).max(0.0));
    let pad_top = (if mini { 2.5f32 } else { 5.0f32 }).min(((h - 1.0) * 0.5).max(0.0));
    let pad_bot = (if mini { 2.0f32 } else { 3.0f32 }).min((h - 1.0 - pad_top).max(0.0));
    let (plot_w, plot_h) = ((w - pad_x * 2.0).max(1.0), (h - pad_top - pad_bot).max(1.0));
    let (x_max, y_bot) = ((pad_x + plot_w).min(w), (pad_top + plot_h).min(h));

    let span = (hi - lo).max(hi * 0.08).max(1.0);
    let (min_v, max_v) = ((lo - span * 0.08).max(0.0), hi + span * 0.08);
    let inv_v = f64::from(plot_h) / (max_v - min_v).max(1.0);
    let t_span = if t_max > t_min { t_max - t_min } else { 0.0 };
    let inv_count = 1.0 / (samples.len().saturating_sub(1).max(1) as f64);
    let x_of = |i: usize, at: f64| {
        let f = if t_span > 0.0 { (at - t_min) / t_span } else { (i as f64) * inv_count };
        (pad_x + (f as f32) * plot_w).clamp(pad_x, x_max)
    };
    let y_of = |v: f64| (pad_top + plot_h - ((v - min_v) * inv_v) as f32).clamp(0.0, y_bot);

    let mut shape = Shape::new();
    // 1. Dashed horizontal peak line (`3,4` pt).
    if !mini && let Some(pk) = peak_val {
        let line_h = hairline(px, h);
        let yp = y_of(pk).clamp(0.0, (h - line_h).max(0.0));
        let mut x = pad_x;
        while x < x_max {
            shape = shape.rect([x, yp, 3.0f32.min(x_max - x), line_h], pal.peak);
            x += 7.0;
        }
    }

    let mut line_pts: Vec<[f32; 2]> = Vec::with_capacity(primary.len());
    for &(i, at, v) in &primary {
        let (mut x, y) = (x_of(i, at), y_of(v));
        if let Some(&[px0, py0]) = line_pts.last() {
            x = x.max(px0);
            if (x - px0).abs() <= 1e-4 && (y - py0).abs() <= 1e-4 {
                continue;
            }
        }
        line_pts.push([x, y]);
    }
    let (Some(&first), Some(&last)) = (line_pts.first(), line_pts.last()) else {
        return shape;
    };

    // 2. Vertical linear-gradient area fill under `line_pts`.
    if line_pts.len() >= 2 && last[0] > first[0] + 1e-4 && line_pts.iter().any(|p| p[1] < y_bot - 1e-3) {
        let mut poly = Vec::with_capacity(line_pts.len() + 2);
        poly.extend_from_slice(&line_pts);
        if last[1] < y_bot - 1e-4 {
            poly.push([last[0], y_bot]);
        }
        if first[1] < y_bot - 1e-4 {
            poly.push([first[0], y_bot]);
        }
        let grad = ShapeGradient::linear(
            [0.0, pad_top],
            [0.0, y_bot],
            [(0.0, pal.line.alpha(pal.ram_grad_top)), (1.0, pal.line.alpha(0.0))],
        );
        shape = shape.fill_gradient(poly, grad);
    }

    // 3. Dashed vertical rest-reclaim tick (`2,2` pt) drawn ON TOP of the gradient fill.
    if !mini
        && let Some(rest_at) = snap.process.last_rest_reclaim_at_ms.filter(|v| v.is_finite())
        && t_span > 0.0
        && rest_at >= t_min
        && rest_at <= t_max
    {
        let tick_w = hairline(px, w);
        let rx = (pad_x + (((rest_at - t_min) / t_span) as f32) * plot_w).clamp(0.0, (w - tick_w).max(0.0));
        let mut y = (pad_top - 1.0).max(0.0);
        while y < y_bot {
            shape = shape.rect([rx, y, tick_w, 2.0f32.min(y_bot - y)], pal.rest);
            y += 4.0;
        }
    }

    // 4. Dashed heap live polyline (`2.5,2.5` pt).
    if !mini && heap.len() >= 2 {
        let heap_pts: Vec<[f32; 2]> = heap.iter().map(|&(i, at, v)| [x_of(i, at), y_of(v)]).collect();
        shape = push_dashed_polyline(shape, &heap_pts, 0.9, [2.5, 2.5], pal.heap);
    }

    // 5. Primary area line + circular endpoint dot in laid-out point space.
    if line_pts.len() >= 2 {
        shape = shape.stroke(line_pts, if mini { 1.2 } else { 1.5 }, pal.line);
    }
    let r = if mini { 1.6 } else { 2.6 };
    shape.rounded_rect([last[0] - r, last[1] - r, r * 2.0, r * 2.0], r, pal.line)
}
