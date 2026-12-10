//! Monochrome running indicators and bottom-right corner status pips for timeline icon tiles.

use std::sync::OnceLock;

use rune::{Color, Cycle, Easing, El, LoopSpec, el, icon};

use super::icons::{DONE_CHECK, RUN_ARC, RUN_RING, UPDATE_RING};
use super::{RX, SIZE, TileKind, TileOpts, TileRunning, TileState, TileStatus};
use crate::palette::Pal;

const PIP: f32 = 8.0;
const PIP_CENTER: f32 = 20.0;
const HALO: f32 = 1.5;

const SOFT_DOT: f32 = 5.0;
const GRID_DOT: f32 = 2.5;
const GRID_GAP: f32 = 1.25;
const GRID_BOX: f32 = GRID_DOT * 2.0 + GRID_GAP;
const GRID_CENTER: f32 = 19.75;

const SHEEN_PERIOD: f64 = 2.4;
const SHEEN_BAND: f32 = 14.0;
const SHEEN_SOFT: f32 = 7.0;
const SHEEN_STAGGER_S: f64 = 0.42;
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
const GRID_PERIOD: f32 = 1.6;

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

fn micro_grid(p: &Pal, stagger: usize, reduced_motion: bool) -> El {
    // Non-rotational diagonal/raster step order (TL -> BR -> TR -> BL) so 4 stacked rows never swirl.
    const ORDER: [(usize, f32, f32, f32); 4] = [
        (0, 0.0, 0.0, 0.78),
        (2, GRID_DOT + GRID_GAP, 0.0, 0.26),
        (3, 0.0, GRID_DOT + GRID_GAP, 0.26),
        (1, GRID_DOT + GRID_GAP, GRID_DOT + GRID_GAP, 0.78),
    ];
    static STOPS: OnceLock<&'static [(f32, f32)]> = OnceLock::new();
    let stops = *STOPS.get_or_init(|| hump_stops(40, 0.42, 0.20, 0.96));
    let base_phase = ((stagger % 4) as f32) * 0.22;
    // Keep cycling dot leaves unkeyed under the keyed container so `CyclePaint::has_keyed_cycle`
    // stays false and `loop_step` can patch GPU instances without rewinding.
    let mut g = el().key("micro-grid").size(GRID_BOX, GRID_BOX).pixel_snap(false);
    for (step, x, y, still) in ORDER {
        let px = el()
            .absolute(x, y)
            .size(GRID_DOT, GRID_DOT)
            .radius(0.6)
            .fill(p.icon)
            .a11y_hidden();
        let cycle = Cycle {
            period: GRID_PERIOD,
            phase: (base_phase + step as f32 * 0.25).rem_euclid(1.0),
            stops,
            still,
            fps: TILE_FPS,
        };
        g = g.child(with_cycle(px, cycle, still, reduced_motion));
    }
    g
}

fn badge_wrap(p: &Pal, top: f32, cx: f32, size: f32, radius: f32, inner: El) -> El {
    let outer = size + HALO * 2.0;
    let half = outer / 2.0;
    el().key("pip")
        .pin(Some(cx - half), Some(top + cx - half), None, None)
        .size(outer, outer)
        .radius(radius)
        .fill(p.bg_base)
        .center()
        .child(inner)
}

pub(super) fn corner_badge(p: &Pal, opts: TileOpts, kind: TileKind, state: TileState, top: f32) -> Option<El> {
    let pip_wrap = |inner: El| badge_wrap(p, top, PIP_CENTER, PIP, PIP / 2.0 + HALO, inner);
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
                Some(badge_wrap(p, top, PIP_CENTER, SOFT_DOT, SOFT_DOT / 2.0 + HALO, wrap))
            }
            TileRunning::MicroGrid => Some(badge_wrap(
                p,
                top,
                GRID_CENTER,
                GRID_BOX,
                2.6,
                micro_grid(p, opts.stagger, opts.reduced_motion),
            )),
            TileRunning::SheenSweep | TileRunning::BorderBreath | TileRunning::Calm => None,
        },
        TileState::Done if opts.status == TileStatus::CheckPip && matches!(kind, TileKind::Subagent | TileKind::Script) => {
            Some(pip_wrap(icon(&DONE_CHECK, PIP).key("done-check").color(p.icon).opacity(0.78)))
        }
        TileState::Updated if opts.status == TileStatus::CheckPip && kind == TileKind::Subagent => {
            Some(pip_wrap(icon(&UPDATE_RING, PIP).key("upd-ring").color(p.icon).opacity(0.78)))
        }
        TileState::Stopped if opts.status == TileStatus::CheckPip && matches!(kind, TileKind::Subagent | TileKind::Script) => {
            let sq = el().key("stop-sq").size(5.0, 5.0).radius(1.1).fill(p.icon_muted);
            Some(badge_wrap(p, top, PIP_CENTER, 5.0, 2.2, sq))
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
    el().key("sheen")
        .absolute(0.0, 0.0)
        .w(SHEEN_BAND)
        .h(SIZE)
        .clip_fade(SHEEN_SOFT, 0.0, SHEEN_SOFT, 0.0)
        .unmirrored()
        .inert()
        .a11y_hidden()
        .looping(spec)
        .child(el().w_full().h_full().fill(light))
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
