//! Settled composer ⇄ dock morph constants matching Desktop's `docks.morph`.

use rune::{Anim, Spring};
use rune_knobs::Knobs;

/// The morph's perceptual spring duration in seconds.
pub const MORPH_DURATION: f32 = 0.4;
/// The morph spring's bounce.
pub const MORPH_BOUNCE: f32 = 0.0;
/// The arriving dock face's fade and rise spring duration in seconds.
pub const FACE_IN: f32 = 0.4;
/// How far the arriving dock face rises, in points.
pub const FACE_RISE: f32 = 6.0;
/// The leaving dock face's fade spring duration in seconds.
pub const FADE_OUT: f32 = 0.15;
/// A new question's text and answers sliding in, as a spring's duration.
pub const ARRIVE: f32 = 0.3;
/// How far a new question's options slide, in points.
pub const ARRIVE_SLIDE: f32 = 12.0;
/// Tallest a long question gets, as a share of the pane; its answers scroll inside (p273).
pub const QUESTION_MAX: f32 = 0.6;

/// Compatibility accessor for callers passing `&FACE_RISE`.
pub(super) const fn value(_k: &Knobs, v: &f32) -> f32 {
    *v
}

/// The composer ⇄ question morph curve.
pub fn morph(_k: &Knobs) -> Anim {
    Spring::new(MORPH_DURATION, MORPH_BOUNCE).into()
}

/// Zero-bounce spring for `secs`.
pub const fn spring(_k: &Knobs, secs: &f32) -> Spring {
    Spring::new(*secs, 0.0)
}
