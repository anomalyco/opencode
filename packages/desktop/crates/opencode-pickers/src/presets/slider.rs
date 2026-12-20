//! Codex-style chunky capsule effort slider with centered readout, level-aware burn coloring,
//! and ambient rightward particles above `high`.
//!
//! Layout matches the clean reference card:
//! - Centered effort label (luminous accent tint on normal levels, warning amber on `xhigh`,
//!   hot orange-red on `max` / `persistent`).
//! - Centered muted model name underneath.
//! - Thick rounded capsule rail (`30 pt` tall) with evenly spaced stop dots, vibrant solid fill
//!   stopping cleanly behind the solid white circular thumb (`30 pt` diameter).
//! - At `Burn::High` and `Burn::Max`, subtle luminous particles drift rightward inside the
//!   filled capsule at `AnimRate::DEFAULT_ICON_FPS` (`30 fps` cap). At normal levels (`<= high`),
//!   there are no moving particles and zero ambient frame wakes.

use opencode_kit::model::effort_label;
use opencode_ui::palette::Pal;
use rune::{
    AnimRate, Color, Drag, Easing, El, LoopSpec, Phase, Spring, TextStyle, col, el, row, text,
};

use super::actions::set_effort;
use super::state::SliderDrag;
use super::EFFORT_ORDER;
use crate::PickerHost;

/// Chunky capsule geometry: thumb diameter matches track height so stop 0 and stop N-1 sit
/// flush inside the rail's semicircular caps and stop dots align pixel-exact with thumb centers.
const TRACK_H: f32 = 30.0;
const TRACK_R: f32 = TRACK_H * 0.5;
const THUMB_D: f32 = TRACK_H;
const THUMB_R: f32 = THUMB_D * 0.5;
const DOT_D: f32 = 4.5;
const DOT_R: f32 = DOT_D * 0.5;

/// Critically damped spring for thumb and fill glide (zero overshoot bounce so the fill edge
/// stays locked behind the white thumb center on every frame, even across full jumps).
const SLIDE_SPRING: Spring = Spring::new(0.24, 0.0);
/// Smooth tracking spring while actively dragging the thumb past `DRAG_SLOP`.
const DRAG_SPRING: Spring = Spring::new(0.08, 0.0);
/// Horizontal travel required before a press becomes a continuous drag (prevents click jitter
/// from switching off `SLIDE_SPRING` and snapping the thumb at full speed).
const DRAG_SLOP: f32 = 6.0;
/// Ambient loop frame-rate cap matching desktop's 30 fps guardrail.
const PARTICLE_FPS: f32 = AnimRate::DEFAULT_ICON_FPS;

const TITLE_STYLE: TextStyle = TextStyle::new(15.0, 500.0).lh(18.0).tracking(-0.1);
const SUBTITLE_STYLE: TextStyle = TextStyle::new(12.5, 440.0).lh(16.0);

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

#[derive(Clone, Copy)]
struct Particle {
    /// Horizontal fraction within one seamless tile (`0.0..1.0`).
    x: f32,
    /// Vertical offset from the capsule center in points.
    y: f32,
    w: f32,
    h: f32,
    alpha: f32,
}

const HIGH_PARTICLES: &[Particle] = &[
    Particle { x: 0.08, y: -7.0, w: 3.0, h: 3.0, alpha: 0.42 },
    Particle { x: 0.22, y: 6.5, w: 2.5, h: 2.5, alpha: 0.36 },
    Particle { x: 0.37, y: -1.5, w: 4.5, h: 2.5, alpha: 0.46 },
    Particle { x: 0.53, y: 7.5, w: 2.5, h: 2.5, alpha: 0.34 },
    Particle { x: 0.68, y: -6.5, w: 3.8, h: 2.5, alpha: 0.42 },
    Particle { x: 0.84, y: 3.0, w: 2.8, h: 2.8, alpha: 0.38 },
];

const MAX_PARTICLES: &[Particle] = &[
    Particle { x: 0.05, y: -7.5, w: 5.0, h: 2.5, alpha: 0.60 },
    Particle { x: 0.16, y: 7.0, w: 3.0, h: 3.0, alpha: 0.50 },
    Particle { x: 0.28, y: -1.0, w: 5.5, h: 2.5, alpha: 0.66 },
    Particle { x: 0.40, y: -8.0, w: 2.8, h: 2.8, alpha: 0.48 },
    Particle { x: 0.52, y: 6.5, w: 4.8, h: 2.6, alpha: 0.58 },
    Particle { x: 0.64, y: -2.0, w: 4.0, h: 2.6, alpha: 0.54 },
    Particle { x: 0.76, y: 7.5, w: 3.0, h: 3.0, alpha: 0.52 },
    Particle { x: 0.88, y: -5.5, w: 5.0, h: 2.5, alpha: 0.62 },
];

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
    let span = (d.w - 2.0 * THUMB_R).max(1.0);
    ((d.x - THUMB_R) / span).clamp(0.0, 1.0)
}

fn pointer_stop(d: &Drag, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    (pointer_frac(d) * (len - 1) as f32).round() as usize
}

fn particle_tile(particles: &[Particle], tint: Color) -> El {
    let mut tile = el().w_frac(0.5).h_full().inert().a11y_hidden();
    for pt in particles {
        let dot = el()
            .size(pt.w, pt.h)
            .radius(pt.h * 0.5)
            .fill(tint.alpha(pt.alpha))
            .offset(0.0, pt.y);
        tile = tile.child(
            row()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center_y()
                .child(el().w_frac(pt.x).h(1.0))
                .child(dot),
        );
    }
    tile
}

/// Seamless double-width rightward particle stream rendered only above `high` (`xhigh`, `max`).
fn particles_layer(burn: Burn, bar_color: Color) -> Option<El> {
    if burn == Burn::Normal || opencode_ui::style::settled_software() {
        return None;
    }
    let (particles, period, tint, key) = match burn {
        Burn::High => (HIGH_PARTICLES, 1.9, Color::WHITE.mix(bar_color, 0.16), "effort-particles-high"),
        Burn::Max => (MAX_PARTICLES, 1.0, Color::WHITE.mix(bar_color, 0.08), "effort-particles-max"),
        Burn::Normal => return None,
    };
    let spec = LoopSpec::slide(period, [-0.5, 0.0], [0.0, 0.0])
        .easing(Easing::LINEAR)
        .fps(PARTICLE_FPS);
    let strip = row()
        .w_frac(2.0)
        .h_full()
        .inert()
        .a11y_hidden()
        .looping(spec)
        .child(particle_tile(particles, tint))
        .child(particle_tile(particles, tint));
    Some(
        el().key(key)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .clip_fade_x_edges(6.0, 0.0)
            .inert()
            .a11y_hidden()
            .child(strip),
    )
}

/// Colored fill ending strictly at the center of the white circular thumb (`15 + frac * (W - 30)`).
///
/// The middle span matches the thumb/dot travel span (`W - 2 * THUMB_R`) via matching left and
/// right `THUMB_R` slots, so the fill never overshoots past the thumb edge, and `clip_rounded(0.0)`
/// on `fill` prevents drifting particles from ever leaking onto the unfilled track.
fn fill_layer(frac: f32, burn: Burn, bar_color: Color, has_selection: bool, motion: Spring) -> El {
    let cap_color = if has_selection { bar_color } else { Color::TRANSPARENT };
    let mut fill = el()
        .key("effort-slider-fill")
        .w_frac(frac)
        .h_full()
        .fill(bar_color)
        .clip_rounded(0.0)
        .frame_motion(motion);
    if let Some(particles) = particles_layer(burn, bar_color) {
        fill = fill.child(particles);
    }
    row()
        .key("effort-slider-fill-row")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_rounded(TRACK_R)
        .inert()
        .a11y_hidden()
        .child(el().key("effort-slider-cap").w(THUMB_R).h_full().fill(cap_color))
        .child(el().grow(1.0).shrink().min_w(0.0).h_full().child(fill))
        .child(el().key("effort-slider-right-pad").w(THUMB_R).h_full())
}

/// Evenly spaced stop dots centered along the capsule caps (`[THUMB_R .. W - THUMB_R]`).
fn stop_dots(p: &Pal, len: usize, frac: f32, has_selection: bool) -> El {
    let mut layer = el()
        .key("effort-slider-dots")
        .pin(Some(THUMB_R), Some(0.0), Some(THUMB_R), Some(0.0))
        .inert()
        .a11y_hidden();
    if len == 0 {
        return layer;
    }
    for i in 0..len {
        let pos = if len == 1 { frac } else { i as f32 / (len - 1) as f32 };
        let inside = has_selection && pos < frac - 1e-4;
        let dot_color = if inside {
            Color::WHITE.alpha(0.42)
        } else if p.dark {
            Color::WHITE.alpha(0.24)
        } else {
            p.muted.alpha(0.48)
        };
        let dot = el()
            .size(DOT_D, DOT_D)
            .radius(DOT_R)
            .fill(dot_color)
            .offset(-DOT_R, 0.0)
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

/// Solid crisp white circular thumb aligned flush with the capsule height.
fn thumb_layer(p: &Pal, frac: f32, burn: Burn, bar_color: Color, has_selection: bool, motion: Spring) -> El {
    let shadow_color = if has_selection && burn != Burn::Normal {
        bar_color.alpha(if burn == Burn::Max { 0.45 } else { 0.28 })
    } else {
        Color::BLACK.alpha(if p.dark { 0.35 } else { 0.20 })
    };
    let thumb = el()
        .key("effort-slider-knob")
        .size(THUMB_D, THUMB_D)
        .radius(THUMB_R)
        .fill(Color::WHITE)
        .shadow(1.0, if has_selection && burn != Burn::Normal { 6.0 } else { 3.0 }, shadow_color)
        .offset(-THUMB_R, 0.0)
        .frame_motion(motion);

    row()
        .key("effort-slider-thumb-track")
        .pin(Some(THUMB_R), Some(0.0), Some(THUMB_R), Some(0.0))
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

fn header(p: &Pal, model_name: &str, active_level: Option<&str>, title_color: Color) -> El {
    let title = match active_level {
        Some(level) => text(effort_label(level))
            .key("effort-slider-value")
            .font(TITLE_STYLE)
            .color(title_color),
        None => text(opencode_i18n::t!("model.presets.effort"))
            .key("effort-slider-value")
            .font(TITLE_STYLE)
            .color(p.muted),
    };
    col()
        .key("effort-slider-header")
        .w_full()
        .items_center()
        .gap(2.0)
        .child(title)
        .child(
            text(model_name.to_owned())
                .key("effort-slider-model")
                .font(SUBTITLE_STYLE)
                .color(p.muted)
                .truncate_fade()
                .shrink()
                .min_w(0.0),
        )
}

/// Builds the chunky Codex-style effort slider for `levels` (ordered via `effort_scale`).
pub(super) fn effort_slider<S: PickerHost>(
    p: &Pal,
    model_name: &str,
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
        Color::WHITE.alpha(0.10)
    } else {
        p.layer2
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
        .child(fill_layer(frac, burn, bar_color, has_selection, motion))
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
        .gap(10.0)
        .child(header(p, model_name, active_level, title_color))
        .child(track)
}
