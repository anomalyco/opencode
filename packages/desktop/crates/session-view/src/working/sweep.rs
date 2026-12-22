//! Shimmer sweep geometry, band timing, and counter-sliding sheen helpers for Working labels.

use rune::{Color, Easing, El, LoopSpec, TextStyle, el, text};

use crate::TimelineHost;
use crate::knobs::{
    WORKING_BAND, WORKING_DIRECTION, WORKING_INTENSITY, WORKING_PACE, WORKING_PAUSE,
    WORKING_PERIOD, WORKING_SOFTNESS, WORKING_SPEED, WORKING_UNIT, secs,
};
use crate::palette::Pal;
use crate::style::{UI, UI_MED};

/// A label's width at the row's 13 px Inter.
pub fn width(label: &str) -> f32 {
    rune::text::measure(label, &[], UI, None).0
}

/// Another running label in the Working label's light (Desktop's `TextShimmer`, as a running
/// tool's title has it). Its sweep starts as it mounts, as a CSS animation does: the first pass
/// comes in from the left at once rather than waiting out of sight for a shared rhythm. Still
/// in its weak ink when motion is reduced (Rune holds an endless slide at its midpoint, which
/// would park the light mid-word).
#[inline]
pub fn shimmer<S: TimelineHost>(s: &S, p: &Pal, words: &str, font: TextStyle) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { shimmer_impl(s, p, words, font) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::shimmer(s, p, words, font) }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn shimmer_impl<S: TimelineHost>(s: &S, p: &Pal, words: &str, font: TextStyle) -> El {
    let (weak, strong) = colors(p);
    if s.reduced_motion() || s.software_decorative_reduced() {
        let active_font = if font == UI { UI_MED } else { font };
        return rune::row().child(text(words.to_owned()).key("label").font(active_font).color(strong));
    }
    let base = text(words.to_owned()).key("label").font(font).color(weak);
    let lit = weak.mix(strong, s.knobs().get(&WORKING_INTENSITY));
    let w = rune::text::measure(words, &[], font, None).0;
    sweep(Run { since: 0.0, now: 0.0 }, words, font, base, lit, band(s, w))
}

/// Where a run is: when it started and the app clock now.
#[derive(Clone, Copy)]
pub struct Run {
    pub since: f64,
    pub now: f64,
}

impl Run {
    /// The delay that starts a loop mounting now in step with the run. A loop that mounts
    /// mid-pass waits for the next.
    pub fn delay(self, period: f64) -> f64 {
        let d = (-(self.now - self.since) / period).rem_euclid(1.0) * period;
        if d > period - 1e-6 { 0.0 } else { d }
    }
}

/// A sweep: a band `width` wide whose left edge goes from `x0` to `x1` once a `period`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub width: f32,
    /// The soft part of each edge.
    pub soft: f32,
    pub x0: f32,
    pub x1: f32,
    pub period: f64,
}

/// The sweep over a label `w` wide. The band leaves the label entirely before it comes round;
/// a pause is more travel past the end, out of sight.
#[inline]
pub fn band<S: TimelineHost>(s: &S, w: f32) -> Band {
    let k = s.knobs();
    band_for(k, w, k.get(&WORKING_SPEED))
}

#[inline(never)]
fn band_of_in(k: &rune_knobs::Knobs, words: &str) -> Band {
    let waiting = words == opencode_i18n::t!("session.timeline.status.waitingShell");
    band_for(k, width(words), if waiting { WAITING_SPEED } else { k.get(&WORKING_SPEED) })
}

/// The status line's sweep over `words`: "Waiting for shell" runs faster than the knob's speed.
/// Every reading of a label's rhythm (the sweep drawn, the pass a new label finishes, when that
/// pass ends) goes through here, so they agree.
#[inline]
pub(super) fn band_of<S: TimelineHost>(s: &S, words: &str) -> Band {
    band_of_in(s.knobs(), words)
}

/// "Waiting for shell"'s sweep speed, in points a second.
const WAITING_SPEED: f32 = 190.0;
/// Nominal sample rate for the text shimmer sweep (matches Soft Radar and `AnimRate::DEFAULT_ICON_FPS`).
const SHEEN_FPS: f32 = rune::AnimRate::DEFAULT_ICON_FPS;

#[inline(never)]
fn band_for(k: &rune_knobs::Knobs, w: f32, speed: f32) -> Band {
    let width = (if k.get(&WORKING_UNIT) > 0.5 { w * k.get(&WORKING_BAND) / 100.0 } else { k.get(&WORKING_BAND) }).max(4.0);
    let span = w + width;
    let pass = if k.get(&WORKING_PACE) > 0.5 { f64::from(span / speed.max(20.0)) } else { secs(k, &WORKING_PERIOD) };
    let period = pass + secs(k, &WORKING_PAUSE);
    let soft = k.get(&WORKING_SOFTNESS) * width / 2.0;
    let x0 = -width;
    let x1 = x0 + span * (period / pass) as f32;
    let (x0, x1) = if k.get(&WORKING_DIRECTION) > 0.5 { (w - x0 - width, w - x1 - width) } else { (x0, x1) };
    Band { width, soft, x0, x1, period }
}

/// The rest of the pass `was` was on when its words changed `at`, over words `w` wide (or the
/// `band` a later change set it to).
pub(super) fn finishing(was: Band, band: Option<Band>, w: f32, since: f64, at: f64) -> Band {
    band.unwrap_or_else(|| finish_pass(was, w, pass_phase(at, since, was.period)))
}

/// How far through its pass a sweep counted from `since` is at `t`, from 0 to 1.
pub(super) fn pass_phase(t: f64, since: f64, period: f64) -> f32 {
    ((t - since) / period).rem_euclid(1.0) as f32
}

/// First pass of `StatusLane` (packages/session-ui/src/timeline-next/status-line.tsx).
/// Uncover the letters at the speed of the highlight. The soft edge runs off the last
/// glyph without consuming any of the space reserved for the heading or hint.
#[inline]
pub(crate) fn reveal<S: TimelineHost>(s: &S, fades: Option<&super::Fades>, words: &str, word: El) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { reveal_impl(s, fades, words, word) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::reveal(s, fades, words, word) }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn reveal_impl<S: TimelineHost>(s: &S, fades: Option<&super::Fades>, words: &str, word: El) -> El {
    let edge = opencode_ui::roll::EDGE_X;
    let reverse = s.knobs().get(&WORKING_DIRECTION) > 0.5;
    // Keep the same padded slot through handoff. Its edge has to follow
    // the drum's width spring when a shorter label rolls in.
    let mut slot = rune::row().key("word-reveal").h(super::H).center_y().child(word);
    if s.smooth_timeline() && !s.reduced_motion() && !s.software_decorative_reduced() {
        slot = slot.motion(opencode_ui::roll::SLIDE).width_leads().animated_changes();
    }
    let slot = if reverse { slot.pl(edge).ml(-edge) } else { slot.pr(edge).mr(-edge) };
    let Some(fades) = fades else { return slot };
    let band = band_of(s, words);
    let velocity = (band.x1 - band.x0) / band.period as f32;
    let secs = ((width(words) + edge) / velocity.abs()).min(0.48);
    // Match `Drum`'s `clip_fade_linear` and `sheen_slide` so reveal + roll stays un-isolated on X.
    let mask = if reverse {
        slot.origin(1.0, 0.5).clip_fade_x_linear(edge, 0.0)
    } else {
        slot.origin(0.0, 0.5).clip_fade_x_linear(0.0, edge)
    };
    mask.live_w_frac(fades.pending_gate.smooth_with(rune::Curve::tween(secs, Easing::LINEAR)).rest_with(rune::Anim::INSTANT))
}

/// The rest of a pass a new label `w` wide interrupted `at` of the way through: the band
/// carries on from where it was, at its old size, speed and period. Only if that wouldn't
/// clear the new words before the pass ends does it speed up, just enough to: it never jumps,
/// and the next pass is the new label's, in the run's rhythm.
pub(super) fn finish_pass(was: Band, w: f32, at: f32) -> Band {
    let here = was.x0 + at * (was.x1 - was.x0);
    let speed = was.x1 - was.x0;
    let left = (1.0 - at).max(1e-3);
    let slope = if speed >= 0.0 { speed.max((w - here) / left) } else { speed.min((-was.width - here) / left) };
    Band { x0: here - at * slope, x1: here + (1.0 - at) * slope, ..was }
}

/// A soft-edged window of the lit `words` sliding over the weak label: the window travels, and
/// the lit copy inside it slides back so it stays on the label.
fn sweep(run: Run, words: &str, font: TextStyle, base: El, lit: Color, b: Band) -> El {
    rune::row().child(base).child(sheen(run, words, font, lit, b))
}

/// The sweep's window over a label laid out at its parent's start.
pub(super) fn sheen(run: Run, words: &str, font: TextStyle, lit: Color, b: Band) -> El {
    sheen_slide("sheen", words, font, lit, b, run.delay(b.period), None)
}

pub(super) fn sheen_slide(key: &str, words: &str, font: TextStyle, lit: Color, b: Band, delay: f64, times: Option<u32>) -> El {
    let w = b.width;
    let (a, c) = (b.x0 / w, b.x1 / w);
    let spec = |from: f32, to: f32| LoopSpec { delay, ..LoopSpec::slide(b.period, [from, 0.0], [to, 0.0]).easing(Easing::LINEAR).fps(SHEEN_FPS) };
    // Keep the counter-sliding child and its text leaf unkeyed under `.key(key)` so Rune's
    // `SlideKind::Counter` (`counter_has_rewind_target`) stays false and never rejects `loop_step`
    // under Rewind while positional identity preserves `LoopTrack::retime` across label updates.
    let mut copy = el().absolute(0.0, 0.0).w(w).h_full().transition(rune::Transition::none()).instant_changes().looping(spec(-a, -c))
        .child(text(words.to_owned()).font(font).color(lit).absolute(0.0, 0.0));
    // Match `Drum`'s `clip_fade_linear` on X so rolling never opens a mixed-fade isolation layer.
    let mut mask = el().key(key).absolute(0.0, 0.0).w(w).h_full().clip_fade_x_linear(b.soft, b.soft).transition(rune::Transition::none()).instant_changes().looping(spec(a, c)).a11y_hidden();
    if let Some(n) = times { copy = copy.loop_times(n); mask = mask.loop_times(n); }
    mask.child(copy)
}

/// Semantic resting and peak shimmer inks (`p.muted` sweeping to `p.text`), passing WCAG AA in
/// both light and dark mode across every theme.
pub fn colors(p: &Pal) -> (Color, Color) {
    (p.muted, p.text)
}
