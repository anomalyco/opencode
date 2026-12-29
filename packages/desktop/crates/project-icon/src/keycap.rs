//! Soft candy dome project tiles (`Finish::Dome`): a whisper neutral keycap face, a curved oval
//! top glaze over both monograms and custom icons so every project tile reads as one set, a
//! top-lit `0.5 pt` fading rim, and a subtle light-mode drop shadow, with a clean solid fallback
//! under system high-contrast / forced-colors themes.

use rune::{Color, El, Shadow, TextStyle, el, text};

use crate::Palette;
use crate::pixels::enc;
use crate::styles::{RADIUS, lerp, round_box};

/// What a tile holds at rest.
pub(crate) enum Body<'a> {
    /// A monogram's uppercase letter and an optional explicitly chosen non-gray avatar colour (`0..8`).
    Letter(&'a str, Option<usize>),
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
pub(crate) fn tile(pal: &Palette, body: Body<'_>, size: f32) -> El {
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
        return el().size(size, size).radius(radius).center().fill(fill).child(content).child(top).a11y_hidden();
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
    lift(pal, surface, size).a11y_hidden()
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
            .child(text(label).key("avatar-label").font(font).color(pal.ink).a11y_hidden())
            .a11y_hidden();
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
    surface.a11y_hidden()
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

/// Uppercased monogram initial stored inline on the stack (zero heap allocation for `None`,
/// ASCII, and Unicode `to_uppercase()` expansions up to 12 UTF-8 bytes), falling back to an owned
/// `String` only if a future Unicode expansion exceeds 12 bytes.
pub(crate) enum InitialLetter {
    Inline([u8; 12], u8),
    Owned(String),
}

impl InitialLetter {
    pub(crate) fn from_opt(first: Option<char>) -> Self {
        let c = first.unwrap_or('?');
        let mut buf = [0u8; 12];
        if c.is_ascii() {
            buf[0] = c.to_ascii_uppercase() as u8;
            return Self::Inline(buf, 1);
        }
        let mut len = 0;
        for ch in c.to_uppercase() {
            let n = ch.len_utf8();
            if len + n > buf.len() {
                return Self::Owned(c.to_uppercase().to_string());
            }
            len += ch.encode_utf8(&mut buf[len..]).len();
        }
        Self::Inline(buf, len as u8)
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Inline(buf, len) => {
                std::str::from_utf8(&buf[..usize::from(*len).min(buf.len())]).unwrap_or("?")
            }
            Self::Owned(s) => s.as_str(),
        }
    }
}

/// Single-character ASCII monogram supported by the pre-baked `Style::Desktop` raster path.
/// Maps `None` to `'?'` and folds ASCII lowercase to uppercase without allocating a `String`.
pub(crate) fn desktop_monogram_char(first: Option<char>) -> Option<char> {
    let ch = first.unwrap_or('?').to_ascii_uppercase();
    (ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '?').then_some(ch)
}

/// Symmetric shadow apron in device pixels for light-mode `Style::Desktop` tiles (`0` in dark mode).
/// `lift` uses `y = 0.5 * k, blur = 1.0 * k` (`sigma = 0.5 * k`, `3 * sigma = 1.5 * k`), whose
/// bottom reach is `2.0 * k` pt; rounding up to whole device pixels keeps both the tile origin
/// (`-pad_px / scale`) and canvas size (`(px + 2 * pad_px) / scale`) 1:1 device-pixel-aligned.
pub(crate) fn desktop_pad_px(dark: bool, pt: f32, scale: f32) -> u32 {
    if dark {
        return 0;
    }
    (2.0 * (pt / 16.0) * scale).ceil().clamp(1.0, 256.0) as u32
}

/// Inter Variable (`wght = 560, opsz = 14`) glyph outlines in a `16×16` viewBox, centred on the
/// exact line box of `TextStyle::new(11.0, 560.0).lh(16.0)` (`baseline = 12.0015 pt`).
const DESKTOP_GLYPHS: [&str; 37] = [
    r#"<path d="M4.31 12L7.13 4L8.82 4L11.69 12L10.22 12L8.74 7.73Q8.54 7.12 8.32 6.34Q8.1 5.56 7.82 4.52L8.1 4.52Q7.83 5.57 7.61 6.36Q7.39 7.15 7.21 7.73L5.78 12ZM5.9 9.97L5.9 8.87L10.1 8.87L10.1 9.97Z" fill="currentColor"/>"#, // A
    r#"<path d="M5.22 12L5.22 4L8.24 4Q9.09 4 9.66 4.27Q10.23 4.55 10.51 5.02Q10.79 5.49 10.79 6.08Q10.79 6.58 10.61 6.92Q10.42 7.27 10.11 7.48Q9.8 7.69 9.41 7.79L9.41 7.86Q9.83 7.88 10.22 8.12Q10.6 8.36 10.85 8.79Q11.1 9.22 11.1 9.83Q11.1 10.45 10.81 10.94Q10.51 11.43 9.91 11.72Q9.31 12 8.39 12ZM6.57 10.86L8.2 10.86Q9.02 10.86 9.38 10.54Q9.74 10.23 9.74 9.74Q9.74 9.37 9.56 9.08Q9.38 8.78 9.04 8.6Q8.71 8.43 8.25 8.43L6.57 8.43ZM6.57 7.43L8.08 7.43Q8.47 7.43 8.78 7.28Q9.09 7.14 9.27 6.87Q9.45 6.6 9.45 6.24Q9.45 5.76 9.12 5.45Q8.78 5.13 8.11 5.13L6.57 5.13Z" fill="currentColor"/>"#, // B
    r#"<path d="M8.17 12.11Q7.12 12.11 6.3 11.62Q5.48 11.13 5 10.21Q4.53 9.29 4.53 8.01Q4.53 6.71 5.01 5.79Q5.48 4.87 6.3 4.38Q7.13 3.89 8.17 3.89Q8.82 3.89 9.38 4.08Q9.95 4.26 10.39 4.61Q10.84 4.97 11.12 5.48Q11.41 5.98 11.51 6.63L10.15 6.63Q10.08 6.26 9.9 5.98Q9.73 5.7 9.46 5.5Q9.2 5.31 8.88 5.21Q8.55 5.11 8.19 5.11Q7.52 5.11 7 5.45Q6.47 5.78 6.18 6.43Q5.88 7.07 5.88 8.01Q5.88 8.94 6.18 9.59Q6.48 10.23 7 10.56Q7.52 10.89 8.18 10.89Q8.55 10.89 8.87 10.79Q9.2 10.69 9.46 10.49Q9.73 10.3 9.9 10.02Q10.08 9.73 10.15 9.37L11.52 9.37Q11.43 9.95 11.16 10.45Q10.88 10.94 10.45 11.32Q10.01 11.69 9.43 11.9Q8.86 12.11 8.17 12.11Z" fill="currentColor"/>"#, // C
    r#"<path d="M7.53 12L5.52 12L5.52 10.83L7.46 10.83Q8.33 10.83 8.91 10.51Q9.49 10.19 9.78 9.55Q10.06 8.92 10.06 7.99Q10.06 7.06 9.78 6.44Q9.49 5.81 8.92 5.49Q8.35 5.17 7.51 5.17L5.48 5.17L5.48 4L7.6 4Q8.79 4 9.63 4.48Q10.48 4.96 10.94 5.85Q11.4 6.75 11.4 7.99Q11.4 9.24 10.94 10.14Q10.48 11.04 9.62 11.52Q8.75 12 7.53 12ZM6.22 4L6.22 12L4.87 12L4.87 4Z" fill="currentColor"/>"#, // D
    r#"<path d="M5.51 12L5.51 4L10.65 4L10.65 5.15L6.86 5.15L6.86 7.39L10.37 7.39L10.37 8.53L6.86 8.53L6.86 10.85L10.67 10.85L10.67 12Z" fill="currentColor"/>"#, // E
    r#"<path d="M5.6 12L5.6 4L10.67 4L10.67 5.15L6.95 5.15L6.95 7.62L10.31 7.62L10.31 8.75L6.95 8.75L6.95 12Z" fill="currentColor"/>"#, // F
    r#"<path d="M8.14 12.11Q7.04 12.11 6.21 11.61Q5.39 11.11 4.92 10.19Q4.46 9.27 4.46 8.01Q4.46 6.72 4.93 5.8Q5.41 4.88 6.23 4.39Q7.05 3.89 8.09 3.89Q8.74 3.89 9.31 4.08Q9.88 4.27 10.33 4.63Q10.77 4.99 11.06 5.47Q11.35 5.96 11.44 6.55L10.06 6.55Q9.96 6.21 9.78 5.95Q9.6 5.68 9.36 5.49Q9.11 5.31 8.8 5.21Q8.48 5.11 8.11 5.11Q7.45 5.11 6.93 5.44Q6.41 5.77 6.11 6.42Q5.81 7.07 5.81 8Q5.81 8.93 6.11 9.57Q6.41 10.22 6.93 10.55Q7.46 10.89 8.14 10.89Q8.77 10.89 9.23 10.64Q9.69 10.4 9.94 9.95Q10.2 9.49 10.2 8.88L10.52 8.93L8.3 8.93L8.3 7.85L11.51 7.85L11.51 8.79Q11.51 9.82 11.08 10.56Q10.64 11.3 9.88 11.71Q9.12 12.11 8.14 12.11Z" fill="currentColor"/>"#, // G
    r#"<path d="M4.74 12L4.74 4L6.09 4L6.09 7.34L9.91 7.34L9.91 4L11.26 4L11.26 12L9.91 12L9.91 8.48L6.09 8.48L6.09 12Z" fill="currentColor"/>"#, // H
    r#"<path d="M8.68 4L8.68 12L7.32 12L7.32 4Z" fill="currentColor"/>"#, // I
    r#"<path d="M7.81 12.11Q6.65 12.11 5.96 11.47Q5.27 10.83 5.27 9.65L5.27 9.2L6.62 9.2L6.62 9.66Q6.62 10.31 6.94 10.65Q7.27 10.98 7.81 10.98Q8.35 10.98 8.68 10.65Q9 10.31 9 9.66L9 4L10.34 4L10.34 9.65Q10.34 10.83 9.65 11.47Q8.97 12.11 7.81 12.11Z" fill="currentColor"/>"#, // J
    r#"<path d="M5.98 9.97L5.98 8.66Q6.23 8.25 6.49 7.89Q6.74 7.53 7.02 7.17Q7.31 6.82 7.64 6.43L9.8 4L11.5 4L8.1 7.79L8 7.76ZM5 12L5 4L6.35 4L6.35 6.44L6.33 8.34L6.35 9L6.35 12ZM9.95 12L7.33 8.18L8.18 7.15L11.54 12Z" fill="currentColor"/>"#, // K
    r#"<path d="M5.73 12L5.73 4L7.08 4L7.08 10.85L10.65 10.85L10.65 12Z" fill="currentColor"/>"#, // L
    r#"<path d="M3.79 12L3.79 4L5.8 4L7.42 8.31Q7.49 8.53 7.59 8.88Q7.69 9.22 7.79 9.62Q7.89 10.01 7.99 10.39Q8.08 10.78 8.14 11.07L7.87 11.07Q7.94 10.79 8.03 10.41Q8.12 10.03 8.23 9.63Q8.33 9.23 8.43 8.89Q8.53 8.54 8.6 8.31L10.19 4L12.21 4L12.21 12L10.87 12L10.87 7.86Q10.87 7.6 10.87 7.24Q10.88 6.89 10.89 6.48Q10.9 6.08 10.91 5.66Q10.92 5.25 10.92 4.88L11.02 4.88Q10.91 5.29 10.79 5.72Q10.66 6.15 10.54 6.56Q10.42 6.96 10.3 7.3Q10.19 7.63 10.12 7.86L8.57 12L7.42 12L5.86 7.86Q5.78 7.64 5.67 7.31Q5.57 6.98 5.44 6.58Q5.32 6.17 5.19 5.74Q5.06 5.3 4.94 4.88L5.05 4.88Q5.06 5.22 5.07 5.63Q5.08 6.04 5.08 6.45Q5.09 6.86 5.1 7.22Q5.11 7.59 5.11 7.86L5.11 12Z" fill="currentColor"/>"#, // M
    r#"<path d="M4.67 12L4.67 4L6.2 4L9.07 8.55Q9.23 8.81 9.43 9.15Q9.62 9.49 9.83 9.91Q10.04 10.33 10.24 10.83L10.08 10.83Q10.04 10.38 10.02 9.91Q9.99 9.45 9.98 9.04Q9.96 8.62 9.96 8.34L9.96 4L11.33 4L11.33 12L9.79 12L7.21 7.92Q6.98 7.55 6.77 7.18Q6.56 6.82 6.32 6.35Q6.07 5.89 5.72 5.22L5.92 5.22Q5.95 5.81 5.98 6.33Q6.01 6.85 6.02 7.26Q6.04 7.66 6.04 7.91L6.04 12Z" fill="currentColor"/>"#, // N
    r#"<path d="M8 12.11Q6.96 12.11 6.13 11.62Q5.31 11.13 4.83 10.21Q4.35 9.29 4.35 8.01Q4.35 6.71 4.83 5.79Q5.31 4.87 6.13 4.38Q6.96 3.89 8 3.89Q9.05 3.89 9.87 4.38Q10.7 4.87 11.17 5.79Q11.65 6.71 11.65 8.01Q11.65 9.29 11.17 10.21Q10.7 11.13 9.87 11.62Q9.05 12.11 8 12.11ZM8 10.89Q8.67 10.89 9.19 10.56Q9.7 10.23 10 9.58Q10.3 8.94 10.3 8.01Q10.3 7.06 10 6.42Q9.7 5.77 9.19 5.44Q8.67 5.11 8 5.11Q7.34 5.11 6.82 5.44Q6.3 5.78 6 6.42Q5.7 7.07 5.7 8.01Q5.7 8.94 6 9.58Q6.3 10.22 6.82 10.56Q7.34 10.89 8 10.89Z" fill="currentColor"/>"#, // O
    r#"<path d="M5.3 12L5.3 4L8.24 4Q9.16 4 9.78 4.34Q10.41 4.69 10.72 5.28Q11.04 5.87 11.04 6.63Q11.04 7.38 10.72 7.98Q10.4 8.57 9.78 8.91Q9.15 9.26 8.22 9.26L6.25 9.26L6.25 8.13L8.06 8.13Q8.62 8.13 8.98 7.94Q9.33 7.74 9.5 7.4Q9.66 7.06 9.66 6.63Q9.66 6.19 9.5 5.85Q9.33 5.52 8.98 5.33Q8.62 5.14 8.05 5.14L6.65 5.14L6.65 12Z" fill="currentColor"/>"#, // P
    r#"<path d="M7.56 9.37L8.8 9.37L9.61 10.42L10.07 10.98L11.41 12.71L10.1 12.71L9.2 11.55L8.86 11.07ZM7.99 12.11Q6.94 12.11 6.11 11.62Q5.29 11.13 4.81 10.21Q4.33 9.29 4.33 8.01Q4.33 6.71 4.81 5.79Q5.29 4.87 6.11 4.38Q6.94 3.89 7.99 3.89Q9.03 3.89 9.85 4.38Q10.68 4.87 11.15 5.79Q11.63 6.71 11.63 8.01Q11.63 9.29 11.15 10.21Q10.68 11.13 9.85 11.62Q9.03 12.11 7.99 12.11ZM7.99 10.89Q8.65 10.89 9.17 10.56Q9.68 10.23 9.98 9.58Q10.28 8.94 10.28 8.01Q10.28 7.06 9.98 6.42Q9.68 5.77 9.17 5.44Q8.65 5.11 7.99 5.11Q7.32 5.11 6.8 5.44Q6.28 5.78 5.98 6.42Q5.68 7.07 5.68 8.01Q5.68 8.94 5.98 9.58Q6.28 10.22 6.8 10.56Q7.32 10.89 7.99 10.89Z" fill="currentColor"/>"#, // Q
    r#"<path d="M5.26 12L5.26 4L8.2 4Q9.12 4 9.75 4.32Q10.37 4.64 10.69 5.21Q11 5.79 11 6.54Q11 7.3 10.68 7.86Q10.37 8.42 9.74 8.72Q9.11 9.03 8.18 9.03L6.04 9.03L6.04 7.9L8.02 7.9Q8.59 7.9 8.94 7.74Q9.29 7.58 9.46 7.28Q9.63 6.97 9.63 6.54Q9.63 6.1 9.46 5.79Q9.29 5.48 8.94 5.31Q8.58 5.14 8.02 5.14L6.61 5.14L6.61 12ZM9.78 12L7.84 8.38L9.32 8.38L11.3 12Z" fill="currentColor"/>"#, // R
    r#"<path d="M8.03 12.13Q7.12 12.13 6.44 11.84Q5.76 11.55 5.38 11.01Q5 10.47 4.97 9.7L6.31 9.7Q6.34 10.13 6.58 10.41Q6.81 10.69 7.19 10.83Q7.57 10.97 8.02 10.97Q8.51 10.97 8.88 10.81Q9.26 10.66 9.47 10.39Q9.69 10.12 9.69 9.76Q9.69 9.43 9.5 9.22Q9.31 9.01 8.98 8.86Q8.65 8.72 8.21 8.61L7.29 8.36Q6.3 8.1 5.74 7.58Q5.19 7.06 5.19 6.23Q5.19 5.53 5.56 5Q5.94 4.47 6.6 4.18Q7.25 3.89 8.07 3.89Q8.92 3.89 9.55 4.18Q10.19 4.48 10.55 4.99Q10.91 5.5 10.93 6.16L9.62 6.16Q9.56 5.63 9.13 5.34Q8.71 5.05 8.05 5.05Q7.59 5.05 7.25 5.19Q6.91 5.33 6.73 5.58Q6.55 5.83 6.55 6.15Q6.55 6.5 6.76 6.72Q6.98 6.95 7.3 7.08Q7.63 7.21 7.94 7.29L8.7 7.49Q9.12 7.59 9.53 7.76Q9.95 7.94 10.29 8.2Q10.63 8.47 10.83 8.85Q11.03 9.24 11.03 9.77Q11.03 10.46 10.68 11Q10.32 11.53 9.65 11.83Q8.98 12.13 8.03 12.13Z" fill="currentColor"/>"#, // S
    r#"<path d="M4.85 5.15L4.85 4L11.15 4L11.15 5.15L8.68 5.15L8.68 12L7.33 12L7.33 5.15Z" fill="currentColor"/>"#, // T
    r#"<path d="M8 12.12Q7.03 12.12 6.31 11.75Q5.58 11.38 5.18 10.73Q4.78 10.08 4.78 9.23L4.78 4L6.13 4L6.13 9.12Q6.13 9.64 6.36 10.04Q6.59 10.45 7.01 10.68Q7.43 10.91 8 10.91Q8.58 10.91 9 10.68Q9.41 10.45 9.64 10.04Q9.87 9.64 9.87 9.12L9.87 4L11.22 4L11.22 9.23Q11.22 10.08 10.82 10.73Q10.42 11.38 9.7 11.75Q8.97 12.12 8 12.12Z" fill="currentColor"/>"#, // U
    r#"<path d="M7.18 12L4.31 4L5.78 4L7.25 8.27Q7.44 8.85 7.67 9.64Q7.9 10.43 8.17 11.45L7.89 11.45Q8.16 10.41 8.39 9.63Q8.61 8.85 8.79 8.27L10.22 4L11.69 4L8.87 12Z" fill="currentColor"/>"#, // V
    r#"<path d="M4.86 12L2.7 4L4.14 4L5.23 8.39Q5.33 8.84 5.43 9.32Q5.52 9.81 5.61 10.31Q5.7 10.81 5.78 11.29L5.57 11.29Q5.66 10.81 5.75 10.31Q5.84 9.81 5.94 9.32Q6.04 8.84 6.15 8.39L7.27 4L8.73 4L9.84 8.39Q9.96 8.84 10.06 9.32Q10.16 9.81 10.25 10.31Q10.34 10.81 10.43 11.29L10.21 11.29Q10.3 10.81 10.38 10.31Q10.47 9.81 10.57 9.32Q10.67 8.84 10.77 8.39L11.85 4L13.3 4L11.13 12L9.58 12L8.37 7.45Q8.22 6.86 8.09 6.16Q7.97 5.46 7.84 4.66L8.15 4.66Q8.01 5.43 7.9 6.12Q7.79 6.8 7.62 7.45L6.42 12Z" fill="currentColor"/>"#, // W
    r#"<path d="M4.37 12L7.6 7.41L7.6 8.42L4.59 4L6.16 4L7.16 5.51Q7.42 5.88 7.58 6.17Q7.74 6.45 7.87 6.72Q8.01 6.98 8.17 7.3L7.86 7.3Q8.03 6.98 8.16 6.72Q8.29 6.46 8.46 6.17Q8.63 5.88 8.88 5.51L9.9 4L11.43 4L8.46 8.36L8.46 7.37L11.63 12L10.04 12L8.79 10.16Q8.57 9.82 8.43 9.59Q8.28 9.35 8.16 9.12Q8.04 8.9 7.88 8.6L8.12 8.6Q7.97 8.89 7.85 9.11Q7.72 9.34 7.58 9.58Q7.43 9.82 7.2 10.16L5.93 12Z" fill="currentColor"/>"#, // X
    r#"<path d="M7.34 12L7.34 8.87L4.38 4L5.96 4L7.42 6.53Q7.66 6.94 7.84 7.32Q8.02 7.7 8.22 8.26L7.83 8.26Q8.03 7.69 8.21 7.31Q8.39 6.92 8.61 6.53L10.05 4L11.62 4L8.69 8.87L8.69 12Z" fill="currentColor"/>"#, // Y
    r#"<path d="M5.09 12L5.09 11.14L8.49 6.21Q8.77 5.82 9.09 5.43Q9.4 5.03 9.73 4.65L9.85 5.09Q9.33 5.13 8.81 5.14Q8.29 5.15 7.77 5.15L5.06 5.15L5.06 4L10.91 4L10.91 4.87L7.56 9.71Q7.27 10.12 6.94 10.54Q6.61 10.95 6.27 11.35L6.15 10.91Q6.68 10.87 7.21 10.86Q7.74 10.85 8.27 10.85L10.94 10.85L10.94 12Z" fill="currentColor"/>"#, // Z
    r#"<path d="M8 12.11Q7.04 12.11 6.37 11.62Q5.7 11.14 5.34 10.22Q4.98 9.31 4.98 8Q4.98 6.71 5.34 5.79Q5.7 4.87 6.37 4.38Q7.05 3.89 8 3.89Q8.95 3.89 9.63 4.38Q10.31 4.87 10.66 5.79Q11.02 6.71 11.02 8.01Q11.02 9.3 10.67 10.22Q10.31 11.14 9.64 11.62Q8.96 12.11 8 12.11ZM8 10.97Q8.54 10.97 8.91 10.62Q9.28 10.27 9.48 9.61Q9.67 8.95 9.67 8.01Q9.67 7.06 9.48 6.39Q9.28 5.73 8.91 5.38Q8.54 5.03 8 5.03Q7.47 5.03 7.09 5.38Q6.72 5.73 6.52 6.4Q6.33 7.06 6.33 8.01Q6.33 8.95 6.52 9.61Q6.72 10.27 7.09 10.62Q7.46 10.97 8 10.97Z" fill="currentColor"/>"#, // 0
    r#"<path d="M9.47 4L9.47 12L8.13 12L8.13 5.21L8.08 5.21L6.2 6.57L6.2 5.26L7.95 4Z" fill="currentColor"/>"#, // 1
    r#"<path d="M5.33 12L5.33 11.03L8.08 8.26Q8.48 7.85 8.76 7.53Q9.03 7.2 9.17 6.9Q9.31 6.6 9.31 6.25Q9.31 5.87 9.13 5.59Q8.95 5.31 8.64 5.16Q8.34 5 7.94 5Q7.53 5 7.23 5.17Q6.92 5.34 6.76 5.64Q6.59 5.95 6.59 6.37L5.3 6.37Q5.3 5.62 5.64 5.06Q5.98 4.51 6.59 4.2Q7.19 3.89 7.96 3.89Q8.75 3.89 9.34 4.19Q9.94 4.49 10.27 5.01Q10.61 5.53 10.61 6.19Q10.61 6.64 10.44 7.06Q10.28 7.48 9.85 8.01Q9.43 8.54 8.66 9.3L7.2 10.8L7.2 10.86L10.73 10.86L10.73 12Z" fill="currentColor"/>"#, // 2
    r#"<path d="M8 12.11Q7.17 12.11 6.53 11.82Q5.88 11.54 5.51 11.03Q5.14 10.53 5.12 9.86L6.48 9.86Q6.5 10.2 6.71 10.45Q6.91 10.7 7.24 10.83Q7.58 10.97 8 10.97Q8.44 10.97 8.79 10.81Q9.13 10.66 9.33 10.38Q9.52 10.1 9.52 9.73Q9.52 9.35 9.33 9.06Q9.13 8.77 8.76 8.61Q8.39 8.44 7.86 8.44L7.16 8.44L7.16 7.38L7.86 7.38Q8.28 7.38 8.61 7.23Q8.94 7.08 9.12 6.81Q9.3 6.53 9.3 6.17Q9.3 5.82 9.14 5.56Q8.98 5.3 8.69 5.15Q8.4 5 8.02 5Q7.64 5 7.32 5.14Q7 5.28 6.79 5.52Q6.59 5.77 6.58 6.12L5.28 6.12Q5.3 5.46 5.67 4.96Q6.03 4.46 6.65 4.17Q7.27 3.89 8.03 3.89Q8.82 3.89 9.4 4.19Q9.98 4.49 10.3 4.99Q10.61 5.49 10.61 6.09Q10.61 6.77 10.23 7.23Q9.84 7.69 9.2 7.84L9.2 7.9Q9.74 7.98 10.13 8.24Q10.51 8.5 10.71 8.89Q10.9 9.29 10.9 9.79Q10.9 10.46 10.53 10.98Q10.15 11.51 9.5 11.81Q8.84 12.11 8 12.11Z" fill="currentColor"/>"#, // 3
    r#"<path d="M4.95 10.48L4.95 9.41L8.37 4L9.25 4L9.25 5.56L8.7 5.56L6.34 9.3L6.34 9.36L11.08 9.36L11.08 10.48ZM8.75 12L8.75 10.16L8.77 9.67L8.77 4L10.04 4L10.04 12Z" fill="currentColor"/>"#, // 4
    r#"<path d="M7.95 12.11Q7.18 12.11 6.58 11.82Q5.97 11.53 5.62 11.02Q5.26 10.51 5.24 9.86L6.55 9.86Q6.58 10.19 6.77 10.45Q6.96 10.71 7.27 10.85Q7.58 11 7.95 11Q8.39 11 8.73 10.8Q9.07 10.59 9.26 10.24Q9.46 9.88 9.46 9.42Q9.46 8.95 9.26 8.58Q9.05 8.22 8.71 8.01Q8.36 7.8 7.9 7.8Q7.54 7.8 7.18 7.94Q6.83 8.07 6.62 8.28L5.39 8.09L5.81 4L10.36 4L10.36 5.14L6.94 5.14L6.7 7.31L6.74 7.31Q6.97 7.06 7.38 6.9Q7.78 6.74 8.25 6.74Q8.79 6.74 9.25 6.93Q9.71 7.13 10.05 7.48Q10.39 7.84 10.58 8.33Q10.77 8.81 10.77 9.39Q10.77 10.18 10.41 10.79Q10.05 11.41 9.41 11.76Q8.78 12.11 7.95 12.11Z" fill="currentColor"/>"#, // 5
    r#"<path d="M8.08 12.11Q7.52 12.11 6.99 11.92Q6.45 11.72 6.02 11.28Q5.59 10.83 5.33 10.09Q5.08 9.35 5.08 8.24Q5.08 7.21 5.29 6.4Q5.51 5.6 5.91 5.04Q6.32 4.48 6.89 4.18Q7.46 3.89 8.17 3.89Q8.91 3.89 9.48 4.18Q10.05 4.47 10.41 4.97Q10.76 5.48 10.85 6.12L9.52 6.12Q9.41 5.65 9.06 5.36Q8.71 5.07 8.17 5.07Q7.6 5.07 7.2 5.4Q6.8 5.73 6.6 6.36Q6.39 6.98 6.39 7.85L6.45 7.85Q6.64 7.51 6.95 7.26Q7.25 7.01 7.63 6.88Q8.01 6.75 8.44 6.75Q9.14 6.75 9.7 7.09Q10.26 7.43 10.59 8.02Q10.92 8.61 10.92 9.37Q10.92 10.15 10.57 10.77Q10.21 11.39 9.57 11.75Q8.93 12.11 8.08 12.11ZM8.07 11Q8.51 11 8.86 10.78Q9.21 10.57 9.41 10.2Q9.61 9.84 9.61 9.39Q9.61 8.95 9.42 8.59Q9.22 8.23 8.88 8.02Q8.53 7.81 8.09 7.81Q7.77 7.81 7.48 7.94Q7.2 8.06 6.99 8.28Q6.78 8.51 6.66 8.79Q6.54 9.08 6.54 9.4Q6.54 9.83 6.74 10.19Q6.94 10.56 7.29 10.78Q7.64 11 8.07 11Z" fill="currentColor"/>"#, // 6
    r#"<path d="M5.85 12L9.29 5.2L9.29 5.14L5.3 5.14L5.3 4L10.7 4L10.7 5.18L7.26 12Z" fill="currentColor"/>"#, // 7
    r#"<path d="M8 12.11Q7.14 12.11 6.48 11.82Q5.82 11.53 5.45 11.02Q5.08 10.51 5.08 9.86Q5.08 9.36 5.29 8.93Q5.51 8.51 5.88 8.22Q6.26 7.94 6.73 7.86L6.73 7.81Q6.11 7.67 5.74 7.17Q5.37 6.67 5.37 6.03Q5.37 5.41 5.71 4.93Q6.05 4.45 6.64 4.17Q7.23 3.89 8 3.89Q8.75 3.89 9.35 4.17Q9.94 4.45 10.28 4.93Q10.63 5.42 10.63 6.03Q10.63 6.68 10.25 7.17Q9.87 7.67 9.27 7.81L9.27 7.86Q9.73 7.94 10.11 8.22Q10.48 8.51 10.7 8.93Q10.92 9.36 10.92 9.86Q10.92 10.51 10.55 11.02Q10.17 11.53 9.51 11.82Q8.85 12.11 8 12.11ZM8 11.05Q8.46 11.05 8.81 10.89Q9.15 10.73 9.34 10.44Q9.53 10.15 9.53 9.77Q9.53 9.37 9.33 9.07Q9.13 8.76 8.79 8.59Q8.44 8.41 8 8.41Q7.55 8.41 7.2 8.59Q6.85 8.76 6.65 9.07Q6.45 9.37 6.45 9.77Q6.45 10.15 6.64 10.44Q6.83 10.73 7.18 10.89Q7.53 11.05 8 11.05ZM8 7.37Q8.38 7.37 8.67 7.22Q8.97 7.07 9.14 6.79Q9.31 6.52 9.31 6.16Q9.31 5.8 9.14 5.53Q8.98 5.27 8.68 5.12Q8.39 4.97 8 4.97Q7.61 4.97 7.31 5.12Q7.01 5.27 6.85 5.53Q6.68 5.8 6.68 6.16Q6.68 6.52 6.85 6.79Q7.02 7.07 7.32 7.22Q7.61 7.37 8 7.37Z" fill="currentColor"/>"#, // 8
    r#"<path d="M7.84 12.12Q7.1 12.12 6.52 11.82Q5.95 11.53 5.6 11.02Q5.24 10.51 5.15 9.86L6.49 9.86Q6.6 10.34 6.94 10.64Q7.29 10.94 7.84 10.94Q8.4 10.94 8.8 10.61Q9.2 10.27 9.41 9.64Q9.62 9.02 9.62 8.14L9.56 8.14Q9.37 8.48 9.06 8.73Q8.76 8.97 8.38 9.11Q8 9.24 7.57 9.24Q6.87 9.24 6.31 8.9Q5.74 8.57 5.41 7.98Q5.08 7.38 5.08 6.63Q5.08 5.85 5.44 5.22Q5.79 4.6 6.44 4.24Q7.08 3.87 7.93 3.88Q8.49 3.89 9.02 4.08Q9.55 4.28 9.98 4.72Q10.41 5.16 10.67 5.9Q10.92 6.65 10.92 7.75Q10.92 8.79 10.71 9.59Q10.49 10.4 10.09 10.97Q9.69 11.53 9.11 11.82Q8.54 12.12 7.84 12.12ZM7.91 8.18Q8.24 8.18 8.52 8.05Q8.8 7.93 9.01 7.71Q9.22 7.48 9.34 7.2Q9.46 6.91 9.46 6.59Q9.46 6.16 9.26 5.8Q9.06 5.44 8.72 5.22Q8.37 5 7.93 5Q7.49 5 7.15 5.22Q6.8 5.43 6.6 5.79Q6.4 6.15 6.4 6.6Q6.4 7.04 6.59 7.4Q6.79 7.76 7.13 7.97Q7.47 8.18 7.91 8.18Z" fill="currentColor"/>"#, // 9
    r#"<path d="M7.12 9.56L7.12 9.47Q7.12 8.76 7.25 8.36Q7.39 7.97 7.63 7.74Q7.88 7.5 8.23 7.29Q8.59 7.07 8.83 6.77Q9.08 6.47 9.08 6.04Q9.08 5.71 8.93 5.48Q8.77 5.24 8.52 5.11Q8.26 4.98 7.95 4.98Q7.66 4.98 7.4 5.1Q7.14 5.22 6.97 5.47Q6.8 5.72 6.78 6.1L5.48 6.1Q5.5 5.37 5.83 4.88Q6.17 4.39 6.73 4.14Q7.28 3.89 7.95 3.89Q8.69 3.89 9.24 4.15Q9.8 4.42 10.11 4.9Q10.42 5.38 10.42 6.03Q10.42 6.7 10.12 7.16Q9.81 7.62 9.27 7.94Q8.95 8.13 8.74 8.32Q8.53 8.51 8.44 8.78Q8.35 9.04 8.35 9.47L8.35 9.56ZM7.74 12.09Q7.38 12.09 7.14 11.85Q6.9 11.62 6.9 11.27Q6.9 10.91 7.14 10.68Q7.38 10.44 7.74 10.44Q8.11 10.44 8.35 10.68Q8.59 10.91 8.59 11.27Q8.59 11.62 8.35 11.85Q8.11 12.09 7.74 12.09Z" fill="currentColor"/>"#, // ?
];

#[cfg(debug_assertions)]
fn desktop_glyph_body(idx: usize) -> Option<&'static str> {
    DESKTOP_GLYPHS.get(idx).copied()
}

#[cfg(not(debug_assertions))]
mod glyph_pack {
    use std::sync::OnceLock;

    use super::DESKTOP_GLYPHS;

    const COUNT: usize = DESKTOP_GLYPHS.len();

    const POOL_LEN: usize = {
        let mut total = 0;
        let mut i = 0;
        while i < COUNT {
            total += DESKTOP_GLYPHS[i].len();
            i += 1;
        }
        total
    };

    const _: () = assert!(POOL_LEN <= u16::MAX as usize);

    static OFFS: [u16; COUNT + 1] = {
        let mut offs = [0u16; COUNT + 1];
        let mut off = 0;
        let mut i = 0;
        while i < COUNT {
            offs[i] = off as u16;
            off += DESKTOP_GLYPHS[i].len();
            i += 1;
        }
        offs[COUNT] = off as u16;
        offs
    };

    const POOL: [u8; POOL_LEN] = {
        let mut buf = [0u8; POOL_LEN];
        let mut off = 0;
        let mut i = 0;
        while i < COUNT {
            let bytes = DESKTOP_GLYPHS[i].as_bytes();
            let (_, tail) = buf.split_at_mut(off);
            let (dst, _) = tail.split_at_mut(bytes.len());
            dst.copy_from_slice(bytes);
            off += bytes.len();
            i += 1;
        }
        assert!(off == POOL_LEN);
        buf
    };

    opencode_kit::pack_raw_deflate!(packed, &super::POOL);

    #[cold]
    #[inline(never)]
    fn inflate() -> Option<Box<str>> {
        opencode_kit::json::decompress_raw_utf8_exact(&packed::DATA, packed::RAW_LEN)
            .map(String::into_boxed_str)
    }

    pub(super) fn body(idx: usize) -> Option<&'static str> {
        static CACHE: OnceLock<Option<Box<str>>> = OnceLock::new();
        let pool = CACHE.get_or_init(inflate).as_deref()?;
        let start = usize::from(*OFFS.get(idx)?);
        let end = usize::from(*OFFS.get(idx.checked_add(1)?)?);
        pool.get(start..end)
    }
}

#[cfg(not(debug_assertions))]
fn desktop_glyph_body(idx: usize) -> Option<&'static str> {
    glyph_pack::body(idx)
}

fn desktop_glyph_icon(ch: char) -> Option<rune::Icon> {
    let idx = match ch {
        'A'..='Z' => (ch as u8 - b'A') as usize,
        '0'..='9' => 26 + (ch as u8 - b'0') as usize,
        '?' => 36,
        _ => return None,
    };
    Some(rune::Icon { name: "keycap-initial", view: 16.0, body: desktop_glyph_body(idx)? })
}

fn gaussian(x: f32, sigma: f32) -> f32 {
    (-(x * x) / (2.0 * sigma * sigma)).exp() / ((2.0 * std::f32::consts::PI).sqrt() * sigma)
}

fn erf_approx(x: f32) -> f32 {
    let s = x.signum();
    let a = x.abs();
    let r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    let r2 = r * r;
    s - s / (r2 * r2)
}

fn shadow_x(x: f32, y: f32, sigma: f32, radius: f32, half: f32) -> f32 {
    let delta = (half - radius - y.abs()).min(0.0);
    let curved = half - radius + (radius * radius - delta * delta).max(0.0).sqrt();
    let scale = std::f32::consts::FRAC_1_SQRT_2 / sigma;
    let hi = 0.5 + 0.5 * erf_approx((x + curved) * scale);
    let lo = 0.5 + 0.5 * erf_approx((x - curved) * scale);
    hi - lo
}

/// Evan Wallace's analytic rounded-box shadow (matching Rune's `shader.wgsl`), evaluated in
/// normalized tile units (`half = 0.5`, `radius = RADIUS`).
fn rounded_box_shadow(px: f32, py: f32, half: f32, sigma: f32, radius: f32) -> f32 {
    const SHADOW_INSIDE: f32 = 0.99863125;
    if px.abs() <= half - 6.0 * sigma && py.abs() <= half - radius - 6.0 * sigma {
        return SHADOW_INSIDE;
    }
    let lo = py - half;
    let hi = py + half;
    let start = (-3.0 * sigma).clamp(lo, hi);
    let end = (3.0 * sigma).clamp(lo, hi);
    let step = (end - start) * 0.25;
    if step <= 0.0 {
        return 0.0;
    }
    let mut y = start + step * 0.5;
    let mut v = 0.0;
    for _ in 0..4 {
        v += shadow_x(px, py - y, sigma, radius, half) * gaussian(y, sigma) * step;
        y += step;
    }
    v
}

/// CPU-rasterized straight-alpha sRGB bytes for a single-quad `Style::Desktop` monogram keycap
/// (rounded surface fill + centred Inter 560 initial + curved top radial dome sheen + fading
/// `0.5 pt` rim + optional light-mode `lift` shadow apron).
pub(crate) fn desktop_rgba(
    pal: &Palette,
    ch: char,
    chosen: Option<usize>,
    pt: f32,
    px: u32,
    pad_px: u32,
) -> Option<Vec<u8>> {
    const LIFT_DY: f32 = 0.5 / 16.0;
    const LIFT_SIGMA: f32 = 0.5 / 16.0;
    const LIFT_ALPHA: f32 = 0.08;

    let icon = desktop_glyph_icon(ch)?;
    let glyph = rune::text::icon_coverage(&icon, px);
    let expected = (px as usize).checked_mul(px as usize)?;
    if glyph.len() != expected {
        return None;
    }
    let canvas = px.checked_add(pad_px.checked_mul(2)?)?;
    let total_bytes = (canvas as usize).checked_mul(canvas as usize)?.checked_mul(4)?;

    let srgb = |c: Color| [c.r, c.g, c.b].map(enc);
    let (base_rgb, base_a) = match chosen {
        Some(v) => (srgb(pal.avatars[v].0), pal.avatars[v].0.a),
        None if pal.dark => ([1.0; 3], 0.07),
        None => ([0.0; 3], 0.045),
    };
    let (ink_rgb, ink_a) = match chosen {
        Some(_) => (srgb(pal.fg), pal.fg.a),
        None if pal.dark => ([1.0; 3], 0.80),
        None => ([0.0; 3], 0.66),
    };
    let dome_peak = match (pal.dark, chosen.is_some()) {
        (true, true) => 0.24,
        (true, false) => 0.30,
        (false, true) => 0.26,
        (false, false) => 0.90,
    };
    let (rim_rgb, rim_hi, rim_lo) = if pal.dark {
        ([1.0; 3], if chosen.is_some() { 0.22 } else { 0.18 }, if chosen.is_some() { 0.05 } else { 0.04 })
    } else {
        ([0.0; 3], 0.09, if chosen.is_some() { 0.17 } else { 0.16 })
    };

    let ring_w = 0.5 / pt;
    let has_shadow = !pal.dark && pad_px > 0;
    let n = if px <= 48 { 4u32 } else { 2u32 };
    let samples = (n * n) as f32;
    let pxf = px as f32;
    let padf = pad_px as f32;
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut out = Vec::with_capacity(total_bytes);

    for cy in 0..canvas {
        let in_y = cy >= pad_px && cy < pad_px + px;
        let vc = (cy as f32 - padf + 0.5) / pxf;
        for cx in 0..canvas {
            let in_tile = in_y && cx >= pad_px && cx < pad_px + px;
            let uc = (cx as f32 - padf + 0.5) / pxf;
            let sh_a = if has_shadow {
                LIFT_ALPHA * rounded_box_shadow(uc - 0.5, vc - 0.5 - LIFT_DY, 0.5, LIFT_SIGMA, RADIUS)
            } else {
                0.0
            };
            if !in_tile {
                let a = q(sh_a);
                out.extend([0, 0, 0, a]);
                continue;
            }
            let glyph_a = f32::from(glyph[((cy - pad_px) * px + (cx - pad_px)) as usize]) / 255.0;
            let mut acc = [0.0f32; 4];
            for sy in 0..n {
                let v = (cy as f32 - padf + (sy as f32 + 0.5) / n as f32) / pxf;
                for sx in 0..n {
                    let u = (cx as f32 - padf + (sx as f32 + 0.5) / n as f32) / pxf;
                    let d = round_box(u - 0.5, v - 0.5, 0.5, RADIUS);
                    // Outer box-shadow only draws outside the tile (never darkening the
                    // translucent light-mode face interior).
                    let (mut col, mut a) = if d <= 0.0 { (base_rgb, base_a) } else { ([0.0; 3], sh_a) };
                    if d <= 0.0 {
                        if glyph_a > 0.0 {
                            (col, a) = over(ink_rgb, ink_a * glyph_a, col, a);
                        }
                        let t = ((u - 0.5) / 0.95).hypot((v + 0.15) / 0.62);
                        let da = if t <= 0.55 {
                            dome_peak * (1.0 - 0.65 * (t / 0.55))
                        } else if t < 1.0 {
                            dome_peak * 0.35 * (1.0 - (t - 0.55) / 0.45)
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
            } else {
                out.extend([q(acc[0] / acc[3]), q(acc[1] / acc[3]), q(acc[2] / acc[3]), q(acc[3] / samples)]);
            }
        }
    }
    Some(out)
}

/// `content` centred on `tile`, or `held` (`1..=9`) swapped immediately into its place while Mod is held.
pub(crate) fn swap(pal: &Palette, tile: El, content: Vec<El>, held: Option<&str>, label_bg: Option<Color>, size_pt: f32) -> El {
    let Some(num) = held else {
        return content.into_iter().fold(tile.center(), |t, c| t.child(c)).a11y_hidden();
    };
    let font = TextStyle::new(size_pt * 11.0 / 16.0, 600.0).lh(size_pt).features("\"tnum\"");
    let mut layer = el().key("avatar-label").absolute(0.0, 0.0).size(size_pt, size_pt).center().a11y_hidden();
    if let Some(bg) = label_bg {
        layer = layer.fill(bg).radius(size_pt * RADIUS);
    }
    tile.child(layer.child(text(num).font(font).color(pal.fg))).a11y_hidden()
}
