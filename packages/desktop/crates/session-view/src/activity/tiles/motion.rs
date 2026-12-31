//! Monochrome running indicators and bottom-right corner status pips for timeline icon tiles.

use std::sync::OnceLock;

use opencode_ui::virtual_key::with_u64_key;
use rune::{Beat, Color, Cycle, Direction, Easing, El, LoopSpec, Sequence, el, icon};

use super::icons::{Cutout, DONE_CHECK, RUN_ARC, RUN_RING, UPDATE_RING};
use super::{RX, SIZE, TileKind, TileOpts, TileRunning, TileState, TileStatus};
use crate::palette::Pal;

const PIP: f32 = 8.0;
const PIP_CENTER: f32 = 20.0;

const SOFT_DOT: f32 = 5.0;
const GRID_DOT: f32 = 2.5;
const GRID_GAP: f32 = 1.25;
const GRID_STEP: f32 = GRID_DOT + GRID_GAP;
const GRID_BOX: f32 = GRID_DOT * 2.0 + GRID_GAP;
const GRID_CENTER: f32 = 19.75;

const SHEEN_PERIOD: f64 = 2.4;
const SHEEN_BAND: f32 = 14.0;
const SHEEN_STAGGER_S: f64 = 0.42;
/// Symmetric 9-stop smoothstep (`3u² - 2u³` for `u = 2t` on `[0, 0.5]`, mirrored on `[0.5, 1]`),
/// matching a 7 pt left/right soft fade across `SHEEN_BAND` without a `clip_fade` layer.
const SHEEN_STOPS: [(f32, f32); 9] = [
    (0.0, 0.0),
    (0.125, 0.15625),
    (0.25, 0.5),
    (0.375, 0.84375),
    (0.5, 1.0),
    (0.625, 0.84375),
    (0.75, 0.5),
    (0.875, 0.15625),
    (1.0, 0.0),
];
/// Smoothstep travel across the tile in the first 42% (~1.0 s) of `SHEEN_PERIOD`, then calm rest.
const SHEEN_TRAVEL: &[[f32; 2]] = &[
    [0.0, 0.0],
    [0.0525, 0.043],
    [0.105, 0.156],
    [0.1575, 0.316],
    [0.21, 0.5],
    [0.2625, 0.684],
    [0.315, 0.844],
    [0.3675, 0.957],
    [0.42, 1.0],
    [1.0, 1.0],
];

/// Nominal sample rate for running tile indicators (opacity cycles, 8 px corner arc, and sheen sweep).
const TILE_FPS: f32 = rune::AnimRate::DEFAULT_ICON_FPS;
const BREATH_PERIOD: f32 = 2.6;
const BREATH_STILL: f32 = 0.62;
const DOT_PERIOD: f32 = 2.2;
const DOT_STILL: f32 = 0.72;
const GRID_PERIOD: f64 = 1.15;

const TICK: f32 = 5.0;
const TICK_INSET: f32 = 2.0;
const TICK_RADIUS: f32 = RX - TICK_INSET;
const ORBIT_TRAIL_DELAY: f64 = 0.11;

/// `TL <-> BR`: one dot recedes from a corner, crosses, and settles into the opposite one, dimming
/// as it leaves so the eye reads a ping into the corner rather than a dot sliding along a rail.
const PING: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0).opacity(0.94),
    Beat::new(0.85).translate(GRID_STEP, GRID_STEP).opacity(0.94),
    Beat::new(1.15).translate(GRID_STEP, GRID_STEP).opacity(0.40),
    Beat::new(2.0).translate(0.0, 0.0).opacity(0.94),
];

/// `TL -> TR -> BR -> BL -> TL`: the head traces the square clockwise, one leg every 0.45 s.
const ORBIT: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0).opacity(0.92),
    Beat::new(0.45).translate(GRID_STEP, 0.0).opacity(0.92),
    Beat::new(0.9).translate(GRID_STEP, GRID_STEP).opacity(0.92),
    Beat::new(1.35).translate(0.0, GRID_STEP).opacity(0.92),
    Beat::new(1.8).translate(0.0, 0.0).opacity(0.92),
];

/// The head's own path a beat behind and much fainter: the afterglow that keeps the trace smooth.
const ORBIT_TRAIL: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0).opacity(0.28),
    Beat::new(0.45).translate(GRID_STEP, 0.0).opacity(0.28),
    Beat::new(0.9).translate(GRID_STEP, GRID_STEP).opacity(0.28),
    Beat::new(1.35).translate(0.0, GRID_STEP).opacity(0.28),
    Beat::new(1.8).translate(0.0, 0.0).opacity(0.28),
];

const CROSS_A: &[Beat] = &[
    Beat::new(0.0).opacity(0.95),
    Beat::new(1.2).opacity(0.16),
    Beat::new(2.4).opacity(0.95),
];

const CROSS_B: &[Beat] = &[
    Beat::new(0.0).opacity(0.16),
    Beat::new(1.2).opacity(0.95),
    Beat::new(2.4).opacity(0.16),
];

const TICK_BREATH: &[Beat] = &[
    Beat::new(0.0).opacity(0.32),
    Beat::new(1.3).opacity(0.92),
    Beat::new(2.6).opacity(0.32),
];

const fn grid2_ring() -> [[Beat; 5]; 4] {
    const PROFILE: [f32; 4] = [0.96, 0.20, 0.20, 0.20];
    const STEP: f64 = GRID_PERIOD / 4.0;
    let mut out = [[Beat::new(0.0); 5]; 4];
    let mut k = 0;
    while k < 4 {
        let mut j = 0;
        while j < 5 {
            let lag = (j + 4 - k) % 4;
            let t = if j == 4 { GRID_PERIOD } else { j as f64 * STEP };
            out[k][j] = Beat::new(t).opacity(PROFILE[lag]);
            j += 1;
        }
        k += 1;
    }
    out
}

const GRID2_RING: [[Beat; 5]; 4] = grid2_ring();

/// Raised-cosine pulse over `[0, width)` resting at `low` for `[width, 1]`; `width = 1.0` is a full cosine.
fn hump_stops(n: usize, width: f32, low: f32, high: f32) -> &'static [(f32, f32)] {
    let stops: Vec<(f32, f32)> = (0..=n)
        .map(|k| {
            let x = k as f32 / n as f32;
            let hump = if x < width {
                0.5 - 0.5 * (std::f32::consts::TAU * x / width).cos()
            } else {
                0.0
            };
            (x, low + (high - low) * hump)
        })
        .collect();
    Box::leak(stops.into_boxed_slice())
}

fn with_cycle(node: El, cycle: Cycle, still: f32, reduced_motion: bool) -> El {
    if reduced_motion { node.opacity(still) } else { node.cycle(cycle) }
}

fn with_sequence(node: El, beats: &'static [Beat], delay: f64, still: f32, reduced_motion: bool) -> El {
    if reduced_motion {
        node.opacity(still)
    } else {
        let mut spec = LoopSpec::sequence(Sequence::new(beats).repeating().fps(TILE_FPS));
        spec.delay = delay;
        node.looping(spec)
    }
}

fn breath_cycle(stagger: usize) -> Cycle {
    static STOPS: OnceLock<&'static [(f32, f32)]> = OnceLock::new();
    let stops = *STOPS.get_or_init(|| hump_stops(36, 1.0, 0.14, 1.0));
    Cycle {
        period: BREATH_PERIOD,
        phase: ((stagger % 4) as f32) * 0.22,
        stops,
        still: BREATH_STILL,
        fps: TILE_FPS,
    }
}

fn dot_cycle(stagger: usize) -> Cycle {
    static STOPS: OnceLock<&'static [(f32, f32)]> = OnceLock::new();
    let stops = *STOPS.get_or_init(|| hump_stops(36, 1.0, 0.26, 0.96));
    Cycle {
        period: DOT_PERIOD,
        phase: ((stagger % 4) as f32) * 0.20,
        stops,
        still: DOT_STILL,
        fps: TILE_FPS,
    }
}

/// A physical `2.5 pt` micro-grid dot at `(x, y)` inside an LTR corner box, in the tile's own icon ink.
fn grid_pip(p: &Pal, key: String, x: f32, y: f32) -> El {
    el().key(key)
        .absolute(x, y)
        .unmirrored()
        .size(GRID_DOT, GRID_DOT)
        .radius(0.6)
        .fill(p.icon)
        .a11y_hidden()
}

/// `Micro grid` (2×2): 4 stationary corner dots pulse clockwise in a circle (`TL -> TR -> BR -> BL`).
fn micro_grid(p: &Pal, stagger: usize, reduced_motion: bool) -> El {
    const CLOCKWISE: [(f32, f32, f32); 4] = [
        (0.0, 0.0, 0.82),
        (GRID_STEP, 0.0, 0.56),
        (GRID_STEP, GRID_STEP, 0.36),
        (0.0, GRID_STEP, 0.22),
    ];
    let delay = (stagger % 4) as f64 * 0.22;
    let mut g = el().key("micro-grid").dir(Direction::Ltr).size(GRID_BOX, GRID_BOX).pixel_snap(false);
    for (k, (x, y, still)) in CLOCKWISE.into_iter().enumerate() {
        let dot = grid_pip(p, format!("g{k}"), x, y);
        g = g.child(with_sequence(dot, &GRID2_RING[k], delay, still, reduced_motion));
    }
    g
}

/// `Corner ping`: one dot settles into opposite corners of the micro grid in turn.
fn corner_ping(p: &Pal, stagger: usize, reduced_motion: bool) -> El {
    let g = el().key("corner-ping").dir(Direction::Ltr).size(GRID_BOX, GRID_BOX).pixel_snap(false);
    if reduced_motion {
        return g
            .child(grid_pip(p, "ping-tl".to_owned(), 0.0, 0.0).opacity(0.82))
            .child(grid_pip(p, "ping-br".to_owned(), GRID_STEP, GRID_STEP).opacity(0.34));
    }
    let mut spec = LoopSpec::sequence(Sequence::new(PING).repeating().fps(TILE_FPS));
    spec.delay = (stagger % 4) as f64 * 0.25;
    g.child(grid_pip(p, "ping".to_owned(), 0.0, 0.0).looping(spec))
}

/// `Corner orbit`: a crisp clockwise trace of the four grid corners with a faint afterglow behind it.
fn corner_orbit(p: &Pal, stagger: usize, reduced_motion: bool) -> El {
    let mut g = el().key("corner-orbit").dir(Direction::Ltr).size(GRID_BOX, GRID_BOX).pixel_snap(false);
    if reduced_motion {
        const STILL: [(f32, f32, f32); 4] = [
            (0.0, 0.0, 0.86),
            (GRID_STEP, 0.0, 0.58),
            (GRID_STEP, GRID_STEP, 0.36),
            (0.0, GRID_STEP, 0.20),
        ];
        for (k, (x, y, alpha)) in STILL.into_iter().enumerate() {
            g = g.child(grid_pip(p, format!("co{k}"), x, y).opacity(alpha));
        }
        return g;
    }
    let head_delay = (stagger % 4) as f64 * 0.2;
    let mut h = LoopSpec::sequence(Sequence::new(ORBIT).repeating().fps(TILE_FPS));
    h.delay = head_delay;
    let mut t = LoopSpec::sequence(Sequence::new(ORBIT_TRAIL).repeating().fps(TILE_FPS));
    t.delay = head_delay + ORBIT_TRAIL_DELAY;
    g.child(grid_pip(p, "orbit-trail".to_owned(), 0.0, 0.0).looping(t))
        .child(grid_pip(p, "orbit-head".to_owned(), 0.0, 0.0).looping(h))
}

/// `Corner cross`: the TL+BR diagonal and the TR+BL diagonal trade brightness, breathing against
/// each other rather than travelling.
fn corner_cross(p: &Pal, stagger: usize, reduced_motion: bool) -> El {
    const DOTS: [(usize, f32, f32, f32); 4] = [
        (0, 0.0, 0.0, 0.62),
        (1, GRID_STEP, 0.0, 0.26),
        (1, 0.0, GRID_STEP, 0.26),
        (0, GRID_STEP, GRID_STEP, 0.62),
    ];
    let delay = (stagger % 4) as f64 * 0.22;
    let mut g = el().key("corner-cross").dir(Direction::Ltr).size(GRID_BOX, GRID_BOX).pixel_snap(false);
    for (k, (pair, x, y, still)) in DOTS.into_iter().enumerate() {
        let beats = if pair == 0 { CROSS_A } else { CROSS_B };
        let dot = grid_pip(p, format!("cc{k}"), x, y);
        g = g.child(with_sequence(dot, beats, delay, still, reduced_motion));
    }
    g
}

/// `Four corners`: four hairline ticks on the tile's own corners breathe inward together, framing
/// the tile instead of holding a badge in its pip.
pub(super) fn corner_ticks_layer(p: &Pal, opts: TileOpts) -> El {
    let ink = if p.forced {
        p.border
    } else {
        p.text.alpha(if p.dark { 0.42 } else { 0.34 })
    };
    let delay = (opts.stagger % 4) as f64 * 0.24;
    let far = SIZE - TICK - TICK_INSET;
    // (x, y, per-corner radii, per-side widths [top, right, bottom, left]) for TL, TR, BR, BL.
    let ticks = [
        (TICK_INSET, TICK_INSET, [TICK_RADIUS, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 1.0]),
        (far, TICK_INSET, [0.0, TICK_RADIUS, 0.0, 0.0], [1.0, 1.0, 0.0, 0.0]),
        (far, far, [0.0, 0.0, TICK_RADIUS, 0.0], [0.0, 1.0, 1.0, 0.0]),
        (TICK_INSET, far, [0.0, 0.0, 0.0, TICK_RADIUS], [0.0, 0.0, 1.0, 1.0]),
    ];
    let mut g = el()
        .key("corner-ticks")
        .dir(Direction::Ltr)
        .absolute(0.0, 0.0)
        .size(SIZE, SIZE)
        .inert()
        .a11y_hidden();
    for (k, (x, y, corners, sides)) in ticks.into_iter().enumerate() {
        let tick = with_u64_key("ct", k as u64, |key| el().key(key))
            .absolute(x, y)
            .unmirrored()
            .size(TICK, TICK)
            .corners(corners)
            .border_sides(sides, ink);
        g = g.child(with_sequence(tick, TICK_BREATH, delay, 0.52, opts.reduced_motion));
    }
    g
}

fn badge_wrap(top: f32, cx: f32, size: f32, inner: El) -> El {
    let half = size * 0.5;
    el().key("pip")
        .dir(Direction::Ltr)
        .pin(Some(cx - half), Some(top + cx - half), None, None)
        .size(size, size)
        .inert()
        .a11y_hidden()
        .child(inner)
}

pub(super) fn corner_badge(
    p: &Pal,
    opts: TileOpts,
    kind: TileKind,
    state: TileState,
    top: f32,
) -> Option<(Cutout, El)> {
    let pip_wrap = |inner: El| (Cutout::Pip, badge_wrap(top, PIP_CENTER, PIP, inner));
    let grid_wrap = |inner: El| (Cutout::Grid2, badge_wrap(top, GRID_CENTER, GRID_BOX, inner));
    let dot = |c: Color| pip_wrap(el().size(PIP, PIP).radius(PIP / 2.0).fill(c));
    match state {
        TileState::Waiting => Some(dot(p.warning)),
        TileState::Failed => Some(dot(p.danger)),
        TileState::Running => match opts.running {
            TileRunning::CornerSpinner => {
                let mut arc = icon(&RUN_ARC, PIP).key("arc").absolute(0.0, 0.0).color(p.icon);
                if !opts.reduced_motion {
                    arc = arc.looping(LoopSpec::rotation(0.9).fps(TILE_FPS));
                }
                let inner = el()
                    .size(PIP, PIP)
                    .child(icon(&RUN_RING, PIP).key("ring").absolute(0.0, 0.0).color(p.icon).opacity(0.28))
                    .child(arc);
                Some(pip_wrap(inner))
            }
            TileRunning::SoftDot => {
                // Hoist `.key("soft-dot")` onto a static wrapper so the cycling leaf stays unkeyed
                // for `loop_step` while keeping distinct identity from `Waiting`/`Failed` dots.
                let dot = with_cycle(
                    el().size(SOFT_DOT, SOFT_DOT).radius(SOFT_DOT / 2.0).fill(p.icon).a11y_hidden(),
                    dot_cycle(opts.stagger),
                    DOT_STILL,
                    opts.reduced_motion,
                );
                let wrap = el().key("soft-dot").size(SOFT_DOT, SOFT_DOT).child(dot);
                Some((Cutout::Dot, badge_wrap(top, PIP_CENTER, SOFT_DOT, wrap)))
            }
            TileRunning::MicroGrid => Some(grid_wrap(micro_grid(p, opts.stagger, opts.reduced_motion))),
            TileRunning::CornerPing => Some(grid_wrap(corner_ping(p, opts.stagger, opts.reduced_motion))),
            TileRunning::CornerOrbit => Some(grid_wrap(corner_orbit(p, opts.stagger, opts.reduced_motion))),
            TileRunning::CornerCross => Some(grid_wrap(corner_cross(p, opts.stagger, opts.reduced_motion))),
            TileRunning::SheenSweep
            | TileRunning::BorderBreath
            | TileRunning::FourCorners
            | TileRunning::Calm => None,
        },
        TileState::Done if opts.status == TileStatus::CheckPip && matches!(kind, TileKind::Subagent | TileKind::Script) => {
            Some(pip_wrap(icon(&DONE_CHECK, PIP).key("done-check").color(p.icon).opacity(0.78)))
        }
        TileState::Updated if opts.status == TileStatus::CheckPip && kind == TileKind::Subagent => {
            Some(pip_wrap(icon(&UPDATE_RING, PIP).key("upd-ring").color(p.icon).opacity(0.78)))
        }
        TileState::Stopped if opts.status == TileStatus::CheckPip => {
            let sq = el().key("stop-sq").size(5.0, 5.0).radius(1.1).fill(p.icon_muted);
            Some((Cutout::Stop, badge_wrap(top, PIP_CENTER, 5.0, sq)))
        }
        TileState::Idle | TileState::Updated | TileState::Done | TileState::Stopped => None,
    }
}

pub(super) fn sheen_layer(p: &Pal, opts: TileOpts) -> El {
    if opts.reduced_motion {
        let rim = p.text.alpha(if p.dark { 0.16 } else { 0.14 });
        return el().key("sheen-static").absolute(0.0, 0.0).size(SIZE, SIZE).radius(RX).border(1.0, rim).inert().a11y_hidden();
    }
    // Monochrome band: soft white in dark mode; soft neutral ink in light mode so it reads on both
    // Whisper and transparent Border tiles without washing out against white `bg_base`.
    let light = if p.dark {
        Color::WHITE.alpha(0.18)
    } else {
        p.text.alpha(0.11)
    };
    let mut spec = LoopSpec::slide(SHEEN_PERIOD, [-1.0, 0.0], [SIZE / SHEEN_BAND, 0.0])
        .easing(Easing::Piecewise(SHEEN_TRAVEL))
        .fps(TILE_FPS);
    spec.delay = (opts.stagger % 4) as f64 * SHEEN_STAGGER_S;
    let stops = SHEEN_STOPS.map(|(t, a)| (t, light.alpha(light.a * a)));
    el().key("sheen")
        .absolute(0.0, 0.0)
        .w(SHEEN_BAND)
        .h(SIZE)
        .linear_gradient(std::f32::consts::FRAC_PI_2, stops)
        .unmirrored()
        .inert()
        .a11y_hidden()
        .looping(spec)
}

pub(super) fn breath_layer(p: &Pal, opts: TileOpts) -> El {
    let peak = p.text.alpha(if p.dark { 0.44 } else { 0.34 });
    // Hoist `.key("breath")` onto a static wrapper so the cycling leaf stays unkeyed for `loop_step`.
    let ring = with_cycle(
        el().size(SIZE, SIZE).radius(RX).border(1.0, peak).inert().a11y_hidden(),
        breath_cycle(opts.stagger),
        BREATH_STILL,
        opts.reduced_motion,
    );
    el().key("breath").absolute(0.0, 0.0).size(SIZE, SIZE).inert().a11y_hidden().child(ring)
}
