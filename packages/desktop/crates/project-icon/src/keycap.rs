//! Soft candy dome project tiles (`Finish::Dome`): a whisper neutral keycap face, a curved oval
//! top glaze over both monograms and custom icons so every project tile reads as one set, a
//! top-lit `0.5 pt` fading rim, and a subtle light-mode drop shadow, with a clean solid fallback
//! under system high-contrast / forced-colors themes.

use rune::{Color, El, Shadow, TextStyle, el, text};

use crate::Palette;
use crate::pixels::enc;
use crate::styles::{RADIUS, lerp, round_box};

/// What a tile holds at rest.
pub(crate) enum Body {
    /// A monogram's uppercase letter and an optional explicitly chosen non-gray avatar colour (`0..8`).
    Letter(String, Option<usize>),
    /// A full-bleed custom image (raster or vector) filling the rounded squircle.
    Full(El),
    /// A transparent logo mark centred at 75% of the tile.
    Mark(El),
}

fn w(a: f32) -> Color {
    Color::WHITE.alpha(a)
}

fn b(a: f32) -> Color {
    Color::BLACK.alpha(a)
}

/// Neutral tile face fill (`white 7%` dark, `black 4.5%` light).
fn face_fill(dark: bool) -> Color {
    if dark { w(0.07) } else { b(0.045) }
}

/// Monogram letter ink (`white 80%` dark, `black 66%` light; `pal.fg` on a chosen avatar colour).
pub(crate) fn letter_ink(pal: &Palette, chosen: Option<usize>) -> Color {
    if pal.forced {
        return if chosen.is_some() { pal.fg } else { pal.ink };
    }
    if chosen.is_some() {
        return pal.fg;
    }
    if pal.dark { w(0.80) } else { b(0.66) }
}

/// Soft light-mode drop shadow (`y 0.5, blur 1, black 8%` at 16 pt).
pub(crate) fn lift(pal: &Palette, tile: El, size: f32) -> El {
    if pal.dark || pal.forced {
        return tile;
    }
    let k = size / 16.0;
    tile.box_shadow(Shadow { y: 0.5 * k, blur: 1.0 * k, color: b(0.08), ..Shadow::default() })
}

fn dome_layer(size: f32, radius: f32, peak: Color) -> El {
    el().key("dome")
        .absolute(0.0, 0.0)
        .size(size, size)
        .radius(radius)
        .radial_gradient(
            [0.5, -0.15],
            [size * 0.95, size * 0.62],
            [(0.0, peak), (0.55, peak.alpha(peak.a * 0.35)), (1.0, peak.alpha(0.0))],
        )
}

/// A resting project tile (`Body::Letter`, `Body::Full`, or `Body::Mark`).
pub(crate) fn tile(pal: &Palette, body: Body, size: f32) -> El {
    let radius = size * RADIUS;
    if pal.forced {
        let (fill, border, content) = match body {
            Body::Letter(l, Some(v)) => {
                let font = TextStyle::new(size * 11.0 / 16.0, 560.0).lh(size);
                (pal.avatars[v].0, pal.avatars[v].1, text(l).key("avatar-initial").font(font).color(pal.fg))
            }
            Body::Letter(l, None) => {
                let font = TextStyle::new(size * 11.0 / 16.0, 560.0).lh(size);
                (pal.bg, pal.ring, text(l).key("avatar-initial").font(font).color(pal.ink))
            }
            Body::Full(pic) => (pal.bg, pal.ring, pic.size(size, size).radius(radius)),
            Body::Mark(pic) => (pal.tile, pal.ring, pic.size(size * 0.75, size * 0.75)),
        };
        let top = el()
            .key("ring")
            .absolute(0.0, 0.0)
            .size(size, size)
            .radius(radius)
            .box_shadow(Shadow { spread: 0.5, color: border, inset: true, ..Shadow::default() });
        return el().size(size, size).radius(radius).center().fill(fill).child(content).child(top);
    }

    let dark = pal.dark;
    let icon = !matches!(body, Body::Letter(..));
    let chosen = match &body {
        Body::Letter(_, c) => *c,
        _ => None,
    };
    let fill = match chosen {
        Some(v) => pal.avatars[v].0,
        None => face_fill(dark),
    };
    let content = match body {
        Body::Letter(l, c) => {
            let font = TextStyle::new(size * 11.0 / 16.0, 560.0).lh(size);
            text(l).key("avatar-initial").font(font).color(letter_ink(pal, c))
        }
        Body::Full(pic) => pic.size(size, size).radius(radius),
        Body::Mark(pic) => pic.size(size * 0.75, size * 0.75),
    };
    let dome_peak = match (dark, icon, chosen.is_some()) {
        (true, true, _) => w(0.20),
        (true, false, true) => w(0.24),
        (true, false, false) => w(0.30),
        (false, true, _) | (false, false, true) => w(0.26),
        (false, false, false) => w(0.90),
    };
    let (rim_hi, rim_lo) = match (dark, chosen.is_some()) {
        (true, true) => (w(0.22), w(0.05)),
        (true, false) => (w(0.18), w(0.04)),
        (false, true) => (b(0.09), b(0.17)),
        (false, false) => (b(0.09), b(0.16)),
    };
    let ring = el().key("ring").absolute(0.0, 0.0).size(size, size).radius(radius).border_gradient(0.5, rim_hi, rim_lo);
    let surface = el()
        .size(size, size)
        .radius(radius)
        .center()
        .fill(fill)
        .child(content)
        .child(dome_layer(size, radius, dome_peak))
        .child(ring);
    lift(pal, surface, size)
}

/// Crisp `1..=9` soft-candy keycap shown immediately while Mod is held.
pub fn shortcut(pal: &Palette, label: &str, size: f32) -> El {
    let radius = size * RADIUS;
    let font = TextStyle::new(size * 11.0 / 16.0, 600.0).lh(size).features("\"tnum\"");
    if pal.forced {
        return el()
            .size(size, size)
            .radius(radius)
            .center()
            .fill(pal.bg)
            .box_shadow(Shadow { spread: 1.0, color: pal.ring, inset: true, ..Shadow::default() })
            .child(text(label).key("avatar-label").font(font).color(pal.ink).a11y_hidden());
    }
    let dark = pal.dark;
    let fill = if dark { w(0.10) } else { b(0.045) };
    let dome_peak = if dark { w(0.32) } else { w(0.92) };
    let (rim_hi, rim_lo) = if dark { (w(0.24), w(0.06)) } else { (b(0.09), b(0.18)) };
    let digit_ink = if dark { w(0.94) } else { b(0.80) };
    let ring = el().key("ring").absolute(0.0, 0.0).size(size, size).radius(radius).border_gradient(0.5, rim_hi, rim_lo);
    let mut surface = el()
        .size(size, size)
        .radius(radius)
        .center()
        .fill(fill)
        .child(dome_layer(size, radius, dome_peak))
        .child(text(label).key("avatar-label").font(font).color(digit_ink).a11y_hidden())
        .child(ring);
    if !dark {
        let k = size / 16.0;
        surface = surface.box_shadow(Shadow { y: 0.5 * k, blur: 1.0 * k, color: b(0.10), ..Shadow::default() });
    }
    surface
}

/// `a` at `aa` over `b` at `ba` in straight-alpha sRGB.
fn over(a: [f32; 3], aa: f32, b: [f32; 3], ba: f32) -> ([f32; 3], f32) {
    let out = aa + ba * (1.0 - aa);
    if out <= 0.0 {
        return ([0.0; 3], 0.0);
    }
    (std::array::from_fn(|i| (a[i] * aa + b[i] * ba * (1.0 - aa)) / out), out)
}

/// Re-inks a transparent monochrome icon whose ink would vanish into the neutral whisper tile
/// (pure-white glyphs in light mode, or pure-black glyphs in dark mode), leaving opaque plates
/// and colourful icons untouched.
pub(crate) fn adapt_monochrome(src: &crate::pixels::RgbaImage, dark: bool) -> Option<Vec<u8>> {
    let (w, h) = src.dimensions();
    if w < 4 || h < 4 {
        return None;
    }
    let corners = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)];
    if corners.into_iter().any(|(x, y)| src.get_pixel(x, y).0[3] >= 16) {
        return None;
    }
    let (mut opaque_w, mut lum_sum, mut max_spread, mut clear) = (0.0f32, 0.0f32, 0.0f32, 0usize);
    for p in src.pixels() {
        let [r, g, b, a] = p.0.map(|v| f32::from(v) / 255.0);
        if a < 0.06 {
            clear += 1;
            continue;
        }
        let hi = r.max(g).max(b);
        let lo = r.min(g).min(b);
        max_spread = max_spread.max(hi - lo);
        lum_sum += (0.2126 * r + 0.7152 * g + 0.0722 * b) * a;
        opaque_w += a;
    }
    let total = (w * h) as usize;
    if opaque_w < 4.0 || clear * 10 < total * 3 || max_spread > 0.12 {
        return None;
    }
    let mean_lum = lum_sum / opaque_w;
    let vanishes = if dark { mean_lum < 0.18 } else { mean_lum > 0.82 };
    if !vanishes {
        return None;
    }
    let ink = if dark { 214u8 } else { 76u8 };
    let mut out = Vec::with_capacity(total * 4);
    for p in src.pixels() {
        let a = p.0[3];
        if a == 0 {
            out.extend([0, 0, 0, 0]);
        } else {
            out.extend([ink, ink, ink, a]);
        }
    }
    Some(out)
}

/// CPU-rasterized straight-alpha sRGB bytes for `Icons::unread_face` under `Finish::Dome`.
pub(crate) fn unread_rgba(
    pal: &Palette,
    chosen: Option<usize>,
    logo: Option<(&[u8], u32, u32)>,
    mark: bool,
    pt: f32,
    size: u32,
) -> Vec<u8> {
    let srgb = |c: Color| [c.r, c.g, c.b].map(enc);
    let ring_w = 0.5 / pt;
    let n = 4u32;
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut out = Vec::with_capacity((size * size * 4) as usize);

    let (base_rgb, base_a) = if pal.forced {
        match (logo.is_some(), mark, chosen) {
            (true, true, _) => (srgb(pal.tile), pal.tile.a),
            (true, false, _) | (false, _, None) => (srgb(pal.bg), pal.bg.a),
            (false, _, Some(v)) => (srgb(pal.avatars[v].0), pal.avatars[v].0.a),
        }
    } else if let (false, Some(v)) = (logo.is_some(), chosen) {
        (srgb(pal.avatars[v].0), pal.avatars[v].0.a)
    } else if pal.dark {
        ([1.0; 3], 0.07)
    } else {
        ([0.0; 3], 0.045)
    };

    let dome_peak = match (pal.dark, logo.is_some(), chosen.is_some()) {
        (true, true, _) => 0.20,
        (true, false, true) => 0.24,
        (true, false, false) => 0.30,
        (false, true, _) | (false, false, true) => 0.26,
        (false, false, false) => 0.90,
    };
    let (rim_rgb, rim_hi, rim_lo) = if pal.dark {
        ([1.0; 3], if chosen.is_some() && logo.is_none() { 0.22 } else { 0.18 }, if chosen.is_some() && logo.is_none() { 0.05 } else { 0.04 })
    } else {
        ([0.0; 3], 0.09, if chosen.is_some() && logo.is_none() { 0.17 } else { 0.16 })
    };
    let forced_ring = match (logo.is_some(), chosen) {
        (false, Some(v)) => (srgb(pal.avatars[v].1), pal.avatars[v].1.a),
        _ => (srgb(pal.ring), pal.ring.a),
    };

    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            let sample = logo.and_then(|(bytes, side, off)| {
                (px >= off && py >= off && px < off + side && py < off + side).then(|| {
                    let idx = (((py - off) * side + (px - off)) * 4) as usize;
                    ([f32::from(bytes[idx]) / 255.0, f32::from(bytes[idx + 1]) / 255.0, f32::from(bytes[idx + 2]) / 255.0], f32::from(bytes[idx + 3]) / 255.0)
                })
            });
            for sy in 0..n {
                for sx in 0..n {
                    let u = (px as f32 + (sx as f32 + 0.5) / n as f32) / size as f32;
                    let v = (py as f32 + (sy as f32 + 0.5) / n as f32) / size as f32;
                    let d = round_box(u - 0.5, v - 0.5, 0.5, RADIUS);
                    if d > 0.0 {
                        continue;
                    }
                    let (mut col, mut a) = (base_rgb, base_a);
                    if let Some((s_rgb, s_a)) = sample {
                        (col, a) = over(s_rgb, s_a, col, a);
                    }
                    if pal.forced {
                        if d > -ring_w {
                            (col, a) = over(forced_ring.0, forced_ring.1, col, a);
                        }
                    } else {
                        let t = ((u - 0.5) / 0.95).hypot((v + 0.15) / 0.62);
                        let da = if t <= 0.55 {
                            lerp([dome_peak; 3], [dome_peak * 0.35; 3], t / 0.55)[0]
                        } else if t < 1.0 {
                            lerp([dome_peak * 0.35; 3], [0.0; 3], (t - 0.55) / 0.45)[0]
                        } else {
                            0.0
                        };
                        if da > 0.0 {
                            (col, a) = over([1.0; 3], da, col, a);
                        }
                        if d > -ring_w {
                            let ra = rim_hi + (rim_lo - rim_hi) * v;
                            (col, a) = over(rim_rgb, ra, col, a);
                        }
                    }
                    acc = [acc[0] + col[0] * a, acc[1] + col[1] * a, acc[2] + col[2] * a, acc[3] + a];
                }
            }
            if acc[3] <= 0.0 {
                out.extend([0; 4]);
                continue;
            }
            out.extend([q(acc[0] / acc[3]), q(acc[1] / acc[3]), q(acc[2] / acc[3]), q(acc[3] / (n * n) as f32)]);
        }
    }
    out
}
