//! Square-cornered dot-matrix effort slider with centered readout, level-aware burn coloring,
//! and on-grid LED twinkle above `high`.
//!
//! Layout:
//! - Single-row header with the localized effort label (`model.presets.effort`) on the left and
//!   the active level label on the right (luminous accent tint on normal levels, warning amber on
//!   `xhigh`, hot orange-red on `max` / `persistent`).
//! - Rounded-rectangle track (`32 pt` tall, `8 pt` radius) with subtle inset ring, square stop
//!   ticks ahead of the thumb, and a soft horizontal wash filled with a 6-row square dot matrix
//!   rendered via a single `rune::canvas_with` `Shape` up to the vertical rounded-rectangle thumb
//!   (`20 × 26 pt`, concentric `5 pt` radius, centered grip notch).
//! - At `Burn::High` and `Burn::Max`, sparse on-grid shimmer overlays twinkle at
//!   `AnimRate::DEFAULT_ICON_FPS` (`30 fps` cap). At normal levels (`<= high`), the matrix is
//!   completely static with zero ambient frame wakes.

use std::f32::consts::FRAC_PI_2;

use opencode_kit::model::effort_label;
use opencode_ui::palette::Pal;
use rune::{
    AnimRate, Color, Cycle, Drag, El, LoopSpec, Phase, Shape, Spring, TextStyle, canvas_with, col,
    el, row, spacer, text,
};

use super::actions::set_effort;
use super::state::SliderDrag;
use super::EFFORT_ORDER;
use crate::PickerHost;

/// Rounded-rectangle geometry: thumb corners are concentric with the track (`TRACK_R - THUMB_PAD`)
/// so stop 0 and stop N-1 sit flush inside the rail's inset frame.
const TRACK_H: f32 = 32.0;
const TRACK_R: f32 = 8.0;
const THUMB_PAD: f32 = 3.0;
const THUMB_W: f32 = 20.0;
const THUMB_H: f32 = TRACK_H - 2.0 * THUMB_PAD;
const THUMB_R: f32 = TRACK_R - THUMB_PAD;
const THUMB_CENTER_INSET: f32 = THUMB_PAD + THUMB_W * 0.5;
const GRIP_W: f32 = 1.6;
const GRIP_H: f32 = 10.0;
const GRIP_R: f32 = GRIP_W * 0.5;
const DOT_D: f32 = 3.0;
const DOT_R: f32 = 0.75;

/// 6-row square dot matrix metrics: `6 * 3.0 + 5 * 1.2 = 24.0 pt`, centered in `32.0 pt` (`4 pt`
/// top/bottom margin).
const MATRIX_ROWS: usize = 6;
const MATRIX_CELL: f32 = 3.0;
const MATRIX_GAP: f32 = 1.2;
const MATRIX_PITCH: f32 = MATRIX_CELL + MATRIX_GAP;
const MATRIX_R: f32 = 0.6;
const MATRIX_PAD_X: f32 = 4.0;

/// Critically damped spring for thumb and fill glide (zero overshoot bounce so the fill edge
/// stays locked behind the white thumb center on every frame, even across full jumps).
const SLIDE_SPRING: Spring = Spring::new(0.24, 0.0);
/// Smooth tracking spring while actively dragging the thumb past `DRAG_SLOP`.
const DRAG_SPRING: Spring = Spring::new(0.08, 0.0);
/// Horizontal travel required before a press becomes a continuous drag (prevents click jitter
/// from switching off `SLIDE_SPRING` and snapping the thumb at full speed).
const DRAG_SLOP: f32 = 6.0;
/// Ambient loop frame-rate cap matching desktop's 30 fps guardrail.
const MATRIX_FPS: f32 = AnimRate::DEFAULT_ICON_FPS;

const LABEL_STYLE: TextStyle = TextStyle::new(13.0, 500.0).lh(16.0).tracking(-0.05);

const SHIMMER_STOPS_A: &[(f32, f32)] = &[
    (0.0, 0.15),
    (0.35, 1.0),
    (0.65, 0.25),
    (1.0, 0.15),
];
const SHIMMER_STOPS_B: &[(f32, f32)] = &[
    (0.0, 0.90),
    (0.30, 0.12),
    (0.70, 0.95),
    (1.0, 0.90),
];

/// Quota/limit burn tier for a given effort level name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Burn {
    /// `off`, `none`, `thinking`, `minimal`, `low`, `medium`, `high`.
    Normal,
    /// `xhigh` — noticeably higher quota usage than `high`.
    High,
    /// `max` / `persistent` (and custom `ultra`/`extreme`) — highest quota usage.
    Max,
}

/// Classifies an effort level name independent of its position in a model's subset.
pub(super) fn burn_of(level: &str) -> Burn {
    if let Some(pos) = EFFORT_ORDER.iter().position(|known| known.eq_ignore_ascii_case(level)) {
        if pos >= 8 {
            return Burn::Max;
        }
        if pos == 7 {
            return Burn::High;
        }
        return Burn::Normal;
    }
    let lower = level.to_ascii_lowercase();
    if lower.contains("max") || lower.contains("persistent") || lower.contains("ultra") || lower.contains("extreme") {
        Burn::Max
    } else if lower.contains("xhigh") || lower.contains("x-high") {
        Burn::High
    } else {
        Burn::Normal
    }
}

/// `(bar_fill, title_tint)` for `burn`.
fn burn_colors(p: &Pal, burn: Burn) -> (Color, Color) {
    match burn {
        Burn::Normal => {
            let bar = p.bg_accent;
            let title = if p.dark { Color::WHITE.mix(bar, 0.34) } else { p.accent };
            (bar, title)
        }
        Burn::High => {
            let bar = p.warning;
            let title = if p.dark { Color::WHITE.mix(bar, 0.42) } else { bar };
            (bar, title)
        }
        Burn::Max => {
            let bar = p.warning.mix(p.danger, 0.52);
            let title = if p.dark { Color::WHITE.mix(bar, 0.45) } else { bar };
            (bar, title)
        }
    }
}

/// Fast deterministic integer hash returning a value in `0.0..1.0`.
#[inline]
fn cell_hash(col: u32, row: u32, seed: u32) -> f32 {
    let mut x = col.wrapping_mul(0x9E37_79B9) ^ row.wrapping_mul(0x85EB_CA6B) ^ seed;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    (x & 0x00FF_FFFF) as f32 / 16_777_216.0
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

fn stop_fraction(idx: usize, len: usize, burn: Burn) -> f32 {
    if len <= 1 {
        return match burn {
            Burn::Normal => 0.5,
            Burn::High | Burn::Max => 1.0,
        };
    }
    (idx as f32 / (len - 1) as f32).clamp(0.0, 1.0)
}

fn pointer_frac(d: &Drag) -> f32 {
    let span = (d.w - 2.0 * THUMB_CENTER_INSET).max(1.0);
    ((d.x - THUMB_CENTER_INSET) / span).clamp(0.0, 1.0)
}

fn pointer_stop(d: &Drag, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    (pointer_frac(d) * (len - 1) as f32).round() as usize
}

/// Paints the 6-row square dot matrix covering `[x_origin .. x_origin + width]` in track space.
///
/// Anchoring columns to `MATRIX_PAD_X` in track space means dots never stretch or jump when the
/// fill width changes, and the left cap (`x_origin = 0`) and growing middle span
/// (`x_origin = THUMB_CENTER_INSET`) join with zero seam.
fn paint_dot_matrix(
    x_origin: f32,
    width: f32,
    height: f32,
    bar_color: Color,
    dark: bool,
    with_thumb_glow: bool,
) -> Shape {
    let mut shape = Shape::new();
    if width <= 0.0 || height <= 0.0 {
        return shape;
    }
    let y_pad = (height - (MATRIX_ROWS as f32 * MATRIX_CELL + (MATRIX_ROWS - 1) as f32 * MATRIX_GAP))
        .max(0.0)
        * 0.5;
    let first_col = (((x_origin - MATRIX_PAD_X - MATRIX_CELL) / MATRIX_PITCH).floor()).max(0.0) as u32;
    let end_x = x_origin + width;
    let row_mid = (MATRIX_ROWS as f32 - 1.0) * 0.5;
    let mut col = first_col;
    loop {
        let dot_x = MATRIX_PAD_X + col as f32 * MATRIX_PITCH;
        if dot_x >= end_x {
            break;
        }
        let local_x = dot_x - x_origin;
        if local_x + MATRIX_CELL > 0.0 {
            let left_ramp = smoothstep((dot_x - 2.0) / 56.0);
            let thumb_boost = if with_thumb_glow {
                let dist = (end_x - (dot_x + MATRIX_CELL * 0.5)).max(0.0);
                smoothstep(1.0 - dist / 76.0)
            } else {
                0.0
            };
            let density = (0.28 + 0.72 * left_ramp + 0.25 * thumb_boost).clamp(0.0, 1.0);
            for r in 0..MATRIX_ROWS {
                let h = cell_hash(col, r as u32, 0xA3C5_9AC3);
                if h > density {
                    continue;
                }
                let h2 = cell_hash(col, r as u32, 0x51F7_2D19);
                let v_bias = 1.0 - ((r as f32 - row_mid).abs() / row_mid) * 0.26;
                let lum = (0.24 + 0.56 * h2 + 0.28 * thumb_boost) * v_bias * (0.34 + 0.66 * left_ramp);
                let color = if dark {
                    if lum > 0.72 {
                        Color::WHITE.mix(bar_color, 0.30).alpha((0.68 + 0.28 * lum).min(0.95))
                    } else if lum > 0.44 {
                        Color::WHITE.mix(bar_color, 0.56).alpha(0.36 + 0.44 * lum)
                    } else {
                        bar_color.alpha(0.20 + 0.45 * lum)
                    }
                } else if lum > 0.70 {
                    Color::WHITE.mix(bar_color, 0.36).alpha(0.76)
                } else if lum > 0.42 {
                    bar_color.alpha(0.34 + 0.42 * lum)
                } else {
                    bar_color.alpha(0.18 + 0.34 * lum)
                };
                let local_y = y_pad + r as f32 * MATRIX_PITCH;
                shape = shape.rounded_rect([local_x, local_y, MATRIX_CELL, MATRIX_CELL], MATRIX_R, color);
            }
        }
        col = col.saturating_add(1);
    }
    shape
}

/// Paints a sparse on-grid shimmer overlay matching the exact `MATRIX_PITCH` lattice.
fn paint_shimmer_matrix(
    x_origin: f32,
    width: f32,
    height: f32,
    tint: Color,
    seed: u32,
    threshold: f32,
    peak_alpha: f32,
) -> Shape {
    let mut shape = Shape::new();
    if width <= 0.0 || height <= 0.0 {
        return shape;
    }
    let y_pad = (height - (MATRIX_ROWS as f32 * MATRIX_CELL + (MATRIX_ROWS - 1) as f32 * MATRIX_GAP))
        .max(0.0)
        * 0.5;
    let first_col = (((x_origin - MATRIX_PAD_X - MATRIX_CELL) / MATRIX_PITCH).floor()).max(0.0) as u32;
    let end_x = x_origin + width;
    let mut col = first_col;
    loop {
        let dot_x = MATRIX_PAD_X + col as f32 * MATRIX_PITCH;
        if dot_x >= end_x {
            break;
        }
        let local_x = dot_x - x_origin;
        if local_x + MATRIX_CELL > 0.0 {
            let left_ramp = smoothstep((dot_x - 6.0) / 52.0);
            if left_ramp > 0.05 {
                for r in 0..MATRIX_ROWS {
                    let h = cell_hash(col, r as u32, seed);
                    if h < threshold {
                        continue;
                    }
                    let intensity = ((h - threshold) / (1.0 - threshold)).clamp(0.0, 1.0);
                    let alpha = peak_alpha * left_ramp * (0.45 + 0.55 * intensity);
                    let local_y = y_pad + r as f32 * MATRIX_PITCH;
                    shape = shape.rounded_rect(
                        [local_x, local_y, MATRIX_CELL, MATRIX_CELL],
                        MATRIX_R,
                        tint.alpha(alpha),
                    );
                }
            }
        }
        col = col.saturating_add(1);
    }
    shape
}

struct ShimmerSpec {
    key: &'static str,
    seed: u32,
    threshold: f32,
    peak_alpha: f32,
    period: f32,
    phase: f32,
    stops: &'static [(f32, f32)],
}

fn shimmer_layer(tint: Color, cfg: ShimmerSpec) -> El {
    let spec = LoopSpec::cycle(Cycle {
        period: cfg.period,
        phase: cfg.phase,
        stops: cfg.stops,
        still: 0.0,
        fps: MATRIX_FPS,
    });
    canvas_with(move |size, _| {
        paint_shimmer_matrix(
            THUMB_CENTER_INSET,
            size[0],
            size[1],
            tint,
            cfg.seed,
            cfg.threshold,
            cfg.peak_alpha,
        )
    })
    .key(cfg.key)
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
    .inert()
    .a11y_hidden()
    .looping(spec)
}

/// Phase-shifted on-grid LED twinkle layers rendered only above `high` (`xhigh`, `max`).
fn shimmer_layers(burn: Burn, bar_color: Color) -> Option<(El, El)> {
    if burn == Burn::Normal || opencode_ui::style::settled_software() {
        return None;
    }
    match burn {
        Burn::High => {
            let tint = Color::WHITE.mix(bar_color, 0.18);
            Some((
                shimmer_layer(
                    tint,
                    ShimmerSpec {
                        key: "effort-matrix-twinkle-a",
                        seed: 0x2F4E_91A7,
                        threshold: 0.74,
                        peak_alpha: 0.65,
                        period: 1.85,
                        phase: 0.0,
                        stops: SHIMMER_STOPS_A,
                    },
                ),
                shimmer_layer(
                    tint,
                    ShimmerSpec {
                        key: "effort-matrix-twinkle-b",
                        seed: 0x71D3_0B5E,
                        threshold: 0.76,
                        peak_alpha: 0.58,
                        period: 2.45,
                        phase: 0.37,
                        stops: SHIMMER_STOPS_B,
                    },
                ),
            ))
        }
        Burn::Max => {
            let tint = Color::WHITE.mix(bar_color, 0.08);
            Some((
                shimmer_layer(
                    tint,
                    ShimmerSpec {
                        key: "effort-matrix-twinkle-a",
                        seed: 0x2F4E_91A7,
                        threshold: 0.64,
                        peak_alpha: 0.85,
                        period: 0.95,
                        phase: 0.0,
                        stops: SHIMMER_STOPS_A,
                    },
                ),
                shimmer_layer(
                    tint,
                    ShimmerSpec {
                        key: "effort-matrix-twinkle-b",
                        seed: 0x71D3_0B5E,
                        threshold: 0.66,
                        peak_alpha: 0.78,
                        period: 1.35,
                        phase: 0.42,
                        stops: SHIMMER_STOPS_B,
                    },
                ),
            ))
        }
        Burn::Normal => None,
    }
}

/// Dot-matrix fill ending strictly at the vertical centerline of the thumb.
///
/// The middle span matches the thumb/dot travel span (`W - 2 * THUMB_CENTER_INSET`) via matching
/// left and right slots, so the fill never overshoots past the thumb edge, and both halves draw
/// onto the same track-space grid so dots join seamlessly across `x = THUMB_CENTER_INSET`.
fn fill_layer(
    p: &Pal,
    frac: f32,
    burn: Burn,
    bar_color: Color,
    has_selection: bool,
    motion: Spring,
) -> El {
    let dark = p.dark;
    let left_alpha = 0.16;
    let right_alpha = if dark { 0.46 } else { 0.42 };
    let cap_color = if has_selection {
        bar_color.alpha(left_alpha)
    } else {
        Color::TRANSPARENT
    };
    let mut cap = el()
        .key("effort-slider-cap")
        .w(THUMB_CENTER_INSET)
        .h_full()
        .fill(cap_color)
        .clip_rounded(0.0);
    if has_selection {
        cap = cap.child(
            canvas_with(move |size, _| {
                paint_dot_matrix(0.0, size[0], size[1], bar_color, dark, false)
            })
            .key("effort-matrix-cap")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert()
            .a11y_hidden(),
        );
    }
    let mut fill = el()
        .key("effort-slider-fill")
        .w_frac(frac)
        .h_full()
        .linear_gradient(
            FRAC_PI_2,
            [
                (0.0, bar_color.alpha(left_alpha)),
                (1.0, bar_color.alpha(right_alpha)),
            ],
        )
        .clip_rounded(0.0)
        .frame_motion(motion)
        .child(
            canvas_with(move |size, _| {
                paint_dot_matrix(THUMB_CENTER_INSET, size[0], size[1], bar_color, dark, true)
            })
            .key("effort-matrix-fill")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert()
            .a11y_hidden(),
        );
    if let Some((a, b)) = shimmer_layers(burn, bar_color) {
        fill = fill.child(a).child(b);
    }
    row()
        .key("effort-slider-fill-row")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_rounded(TRACK_R)
        .inert()
        .a11y_hidden()
        .child(cap)
        .child(el().grow(1.0).shrink().min_w(0.0).h_full().child(fill))
        .child(el().key("effort-slider-right-pad").w(THUMB_CENTER_INSET).h_full())
}

/// Evenly spaced square stop ticks aligned with thumb centers ahead of the active selection.
fn stop_dots(p: &Pal, len: usize, frac: f32, has_selection: bool) -> El {
    let mut layer = el()
        .key("effort-slider-dots")
        .pin(Some(THUMB_CENTER_INSET), Some(0.0), Some(THUMB_CENTER_INSET), Some(0.0))
        .inert()
        .a11y_hidden();
    if len == 0 {
        return layer;
    }
    for i in 0..len {
        let pos = if len == 1 { frac } else { i as f32 / (len - 1) as f32 };
        let inside = has_selection && pos < frac - 1e-4;
        if inside {
            continue;
        }
        let dot_color = if p.dark {
            Color::WHITE.alpha(0.24)
        } else {
            p.muted.alpha(0.45)
        };
        let dot = el()
            .size(DOT_D, DOT_D)
            .radius(DOT_R)
            .fill(dot_color)
            .offset(-DOT_D * 0.5, 0.0)
            .motion(SLIDE_SPRING);
        layer = layer.child(
            row()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center_y()
                .child(el().w_frac(pos).h(1.0))
                .child(dot),
        );
    }
    layer
}

/// Chunky white vertical rounded-rectangle thumb with a centered grip notch.
fn thumb_layer(p: &Pal, frac: f32, burn: Burn, bar_color: Color, has_selection: bool, motion: Spring) -> El {
    let shadow_color = if has_selection && burn != Burn::Normal {
        bar_color.alpha(if burn == Burn::Max { 0.45 } else { 0.28 })
    } else {
        Color::BLACK.alpha(if p.dark { 0.38 } else { 0.22 })
    };
    let grip = el()
        .key("effort-slider-grip")
        .size(GRIP_W, GRIP_H)
        .radius(GRIP_R)
        .fill(Color::BLACK.alpha(if p.dark { 0.36 } else { 0.28 }));
    let thumb = el()
        .key("effort-slider-knob")
        .size(THUMB_W, THUMB_H)
        .radius(THUMB_R)
        .fill(Color::WHITE)
        .center()
        .shadow(1.0, if has_selection && burn != Burn::Normal { 6.0 } else { 3.0 }, shadow_color)
        .offset(-THUMB_W * 0.5, 0.0)
        .frame_motion(motion)
        .child(grip);

    row()
        .key("effort-slider-thumb-track")
        .pin(Some(THUMB_CENTER_INSET), Some(0.0), Some(THUMB_CENTER_INSET), Some(0.0))
        .center_y()
        .inert()
        .a11y_hidden()
        .child(
            el().key("effort-slider-lead")
                .w_frac(frac)
                .h(1.0)
                .frame_motion(motion),
        )
        .child(thumb)
}

fn header(p: &Pal, active_level: Option<&str>, title_color: Color) -> El {
    let value = active_level.map(|level| {
        text(effort_label(level))
            .key("effort-slider-value")
            .font(LABEL_STYLE)
            .color(title_color)
    });
    row()
        .key("effort-slider-header")
        .w_full()
        .px(2.0)
        .center_y()
        .gap(8.0)
        .child(
            text(opencode_i18n::t!("model.presets.effort"))
                .key("effort-slider-title")
                .font(LABEL_STYLE)
                .color(p.text)
                .truncate_fade()
                .shrink()
                .min_w(0.0),
        )
        .child(spacer())
        .children(value)
}

/// Builds the square-cornered dot-matrix effort slider for `levels` (ordered via `effort_scale`).
pub(super) fn effort_slider<S: PickerHost>(
    p: &Pal,
    levels: Vec<String>,
    current: Option<&str>,
    drag: SliderDrag,
) -> El {
    let active_idx = current.and_then(|cur| levels.iter().position(|v| v == cur));
    let active_level = active_idx.map(|i| levels[i].as_str());
    let burn = active_level.map_or(Burn::Normal, burn_of);
    let (bar_color, title_color) = burn_colors(p, burn);
    let stop_frac = active_idx.map_or(0.0, |i| stop_fraction(i, levels.len(), burn));
    let (frac, motion) = match drag {
        SliderDrag::Dragging { frac: f } if levels.len() > 1 => (f, DRAG_SPRING),
        _ => (stop_frac, SLIDE_SPRING),
    };
    let has_selection = active_idx.is_some();
    let rail_fill = if p.dark {
        Color::WHITE.alpha(0.07)
    } else {
        p.layer2
    };
    let rail_ring = if p.dark {
        Color::WHITE.alpha(0.11)
    } else {
        p.border_muted
    };

    let drag_levels = levels.clone();
    let step_levels = levels.clone();
    let limit_levels = levels.clone();
    let current_idx = active_idx;
    let max_idx = levels.len().saturating_sub(1);

    let track = el()
        .key("effort-slider-track")
        .role("slider")
        .label_static(opencode_i18n::t!("model.presets.effort"))
        .range_value(active_idx.unwrap_or(0) as f64, 0.0, max_idx as f64)
        .range_step(1.0)
        .tab_index(-1)
        .preserve_focus_on_press(true)
        .w_full()
        .h(TRACK_H)
        .radius(TRACK_R)
        .fill(rail_fill)
        .box_shadow(Pal::ring_in(rail_ring))
        .child(fill_layer(p, frac, burn, bar_color, has_selection, motion))
        .child(stop_dots(p, levels.len(), frac, has_selection))
        .child(thumb_layer(p, frac, burn, bar_color, has_selection, motion))
        .on_drag(move |s: &mut S, d, tx| {
            let target = pointer_stop(d, drag_levels.len());
            if d.cancelled() {
                if !matches!(s.pickers().preset_menu.effort_drag, SliderDrag::Idle) {
                    s.pickers_mut().preset_menu.effort_drag = SliderDrag::Idle;
                    tx.motion(SLIDE_SPRING);
                    tx.color_motion(Spring::NONE);
                }
                return;
            }
            match d.phase {
                Phase::Down => {
                    s.pickers_mut().preset_menu.effort_drag = SliderDrag::Pressed { origin_x: d.x };
                    if current_idx != Some(target)
                        && let Some(level) = drag_levels.get(target)
                    {
                        tx.motion(SLIDE_SPRING);
                        tx.color_motion(Spring::NONE);
                        set_effort(s, level.clone(), true);
                    }
                }
                Phase::Move => {
                    let prev_drag = s.pickers().preset_menu.effort_drag;
                    let origin_x = match prev_drag {
                        SliderDrag::Pressed { origin_x } => origin_x,
                        SliderDrag::Idle => {
                            s.pickers_mut().preset_menu.effort_drag = SliderDrag::Pressed { origin_x: d.x };
                            return;
                        }
                        SliderDrag::Dragging { .. } => d.x - DRAG_SLOP - 1.0,
                    };
                    if (d.x - origin_x).abs() < DRAG_SLOP {
                        return;
                    }
                    let next_drag = if drag_levels.len() > 1 {
                        SliderDrag::Dragging { frac: pointer_frac(d) }
                    } else {
                        SliderDrag::Idle
                    };
                    let drag_changed = match (prev_drag, next_drag) {
                        (SliderDrag::Dragging { frac: prev }, SliderDrag::Dragging { frac: next }) => {
                            (prev - next).abs() > 0.001
                        }
                        (prev, next) => prev != next,
                    };
                    if drag_changed {
                        s.pickers_mut().preset_menu.effort_drag = next_drag;
                        tx.motion(DRAG_SPRING);
                        tx.color_motion(Spring::NONE);
                    }
                    if current_idx != Some(target)
                        && let Some(level) = drag_levels.get(target)
                    {
                        tx.motion(DRAG_SPRING);
                        tx.color_motion(Spring::NONE);
                        set_effort(s, level.clone(), true);
                    }
                }
                Phase::Up => {
                    let prev_drag = s.pickers().preset_menu.effort_drag;
                    if !matches!(prev_drag, SliderDrag::Idle) {
                        s.pickers_mut().preset_menu.effort_drag = SliderDrag::Idle;
                    }
                    if matches!(prev_drag, SliderDrag::Dragging { .. }) {
                        tx.motion(SLIDE_SPRING);
                        tx.color_motion(Spring::NONE);
                    }
                    if current_idx != Some(target)
                        && let Some(level) = drag_levels.get(target)
                    {
                        tx.motion(SLIDE_SPRING);
                        tx.color_motion(Spring::NONE);
                        set_effort(s, level.clone(), true);
                    }
                }
            }
        })
        .on_step(move |s: &mut S, dir, tx| {
            let next = match current_idx {
                Some(i) => (i as i32 + dir).clamp(0, max_idx as i32) as usize,
                None if dir < 0 => max_idx,
                None => 0,
            };
            if current_idx != Some(next)
                && let Some(level) = step_levels.get(next)
            {
                tx.motion(SLIDE_SPRING);
                tx.color_motion(Spring::NONE);
                set_effort(s, level.clone(), true);
            }
        })
        .on_step_limit(move |s: &mut S, end, tx| {
            let next = if end { max_idx } else { 0 };
            if current_idx != Some(next)
                && let Some(level) = limit_levels.get(next)
            {
                tx.motion(SLIDE_SPRING);
                tx.color_motion(Spring::NONE);
                set_effort(s, level.clone(), true);
            }
        });

    // Opt out of `model-presets`'s `instant_changes()` so the thumb, fill bar, dots, and label
    // smoothly glide and cross-fade between stops on clicks, drags, and arrow keys.
    col()
        .key("model-presets-levels")
        .role("group")
        .label_static(opencode_i18n::t!("model.presets.effort"))
        .animated_changes()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .child(header(p, active_level, title_color))
        .child(track)
}
