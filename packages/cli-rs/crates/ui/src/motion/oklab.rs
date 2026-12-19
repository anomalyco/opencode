//! Foreground-only Oklch ramp for Quiet Ink. Shares Ottosson's matrices with the theme resolver.

use super::activity::unit;
use crate::theme::{Oklch, contrast, linear_to_srgb, oklab_to_linear, to_oklch};
use opentui::style::Color;

const MIN_CONTRAST: f64 = 4.5;

/// Compresses chroma toward neutral while keeping lightness and hue fixed at the edge of sRGB.
fn rgb(color: Oklch) -> Color {
    let l = unit(color.l);
    let c = if color.c.is_finite() { color.c.max(0.0) } else { 0.0 };
    let h = if color.h.is_finite() { color.h } else { 0.0 };
    let (sin, cos) = h.to_radians().sin_cos();
    let linear = |chroma: f64| oklab_to_linear(l, cos * chroma, sin * chroma);
    let valid = |channels: [f64; 3]| channels.into_iter().all(|v| (-1e-7..=1.0000001).contains(&v));
    let mut channels = linear(c);
    if !valid(channels) {
        let (mut lo, mut hi) = (0.0, c);
        for _ in 0..8 {
            let mid = (lo + hi) / 2.0;
            if valid(linear(mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        channels = linear(lo);
    }
    let [r, g, b] = channels.map(|v| (unit(linear_to_srgb(v)) * 255.0).round() as u8);
    Color::rgb(r, g, b)
}

/// Checks the rounded sRGB bytes so even mid-gray backgrounds hit the 4.5:1 floor; L moves only as far as needed.
fn readable(color: Oklch, background: Color, endpoint: f64) -> (Oklch, Color) {
    let fg = rgb(color);
    if contrast(fg, background) >= MIN_CONTRAST {
        return (color, fg);
    }
    let (mut near, mut far) = (unit(color.l), endpoint);
    for _ in 0..10 {
        let mid = (near + far) / 2.0;
        if contrast(rgb(Oklch { l: mid, ..color }), background) >= MIN_CONTRAST {
            far = mid;
        } else {
            near = mid;
        }
    }
    let adjusted = Oklch { l: far, ..color };
    (adjusted, rgb(adjusted))
}

fn blend(a: Oklch, b: Oklch, amount: f64) -> Oklch {
    let lerp = |x: f64, y: f64| x + amount * (y - x);
    Oklch { l: lerp(a.l, b.l), c: lerp(a.c, b.c), h: lerp(a.h, b.h) }
}

fn endpoint(background: Color) -> f64 {
    if contrast(Color::rgb(255, 255, 255), background) > contrast(Color::rgb(0, 0, 0), background) { 1.0 } else { 0.0 }
}

pub(super) struct Ramp {
    base: Oklch,
    resting: Color,
    crest: Oklch,
    background: Color,
    endpoint: f64,
}

impl Ramp {
    /// Quiet Ink ramp against `background` (neutral for working states, amber when `warning` is `Some`).
    pub fn quiet(ink: Color, text: Color, background: Color, warning: Option<Color>) -> Self {
        let endpoint = endpoint(background);
        let (base, resting, crest) = match warning {
            Some(color) => {
                let (base, resting) = readable(to_oklch(color), background, endpoint);
                let crest = Oklch { l: unit(base.l + (endpoint - 0.5) * 0.16), ..base };
                (base, resting, crest)
            }
            None => {
                const MIN_TRAVEL: f64 = 0.30;
                let direction = if endpoint == 1.0 { 1.0 } else { -1.0 };
                let gray = |color| Oklch { l: to_oklch(color).l, c: 0.0, h: 0.0 };
                let (mut base, mut resting) = readable(gray(text), background, endpoint);
                let mut crest = gray(ink);
                // On an opposite-theme transparent surface the usual foreground can sit closer to the background.
                if (endpoint - crest.l).abs() >= (endpoint - base.l).abs() {
                    crest.l = endpoint;
                }
                // Themes such as `system` place `text.muted` almost on top of `text.base` (e.g. ΔL ≈ 0.03 vs 0.35 in
                // the built-in `opencode` theme). Widen toward the 4.5:1 WCAG floor first, then toward `endpoint`, so
                // the 3×3 mark and Quiet Ink label keep the workshop's contrast without altering themes with wide spans.
                let travel = (crest.l - base.l) * direction;
                if travel < MIN_TRAVEL {
                    let floor = readable(gray(background), background, endpoint).0.l;
                    let slack = ((base.l - floor) * direction).max(0.0);
                    base.l -= direction * (MIN_TRAVEL - travel).min(slack);
                    (base, resting) = readable(base, background, endpoint);
                    let remaining = (MIN_TRAVEL - (crest.l - base.l) * direction).max(0.0);
                    crest.l = unit(crest.l + direction * remaining);
                }
                (base, resting, crest)
            }
        };
        Self { base, resting, crest, background, endpoint }
    }

    /// Reduces the label's lightness travel by 20% before the per-glyph contrast check; marks keep full ink.
    pub fn quiet_label(self) -> Self {
        Self { crest: blend(self.base, self.crest, 0.8), ..self }
    }

    pub fn light(&self) -> bool {
        self.endpoint == 0.0
    }

    pub fn at(&self, amount: f64) -> Color {
        let amount = unit(amount);
        if amount == 0.0 {
            return self.resting;
        }
        readable(blend(self.base, self.crest, amount), self.background, self.endpoint).1
    }
}
