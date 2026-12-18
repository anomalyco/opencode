//! OKLCH and sRGB color math matching `packages/ui/src/theme/color.ts` so runtime-resolved
//! custom and plugin themes match Desktop's pre-resolved `assets/themes.json` tokens.

use std::f64::consts::PI;

pub(super) type Rgb = [u8; 3];
pub(super) type Rgba = [u8; 4];

#[derive(Clone, Copy, Debug)]
pub(super) struct Oklch {
    pub(super) l: f64,
    pub(super) c: f64,
    pub(super) h: f64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Shift {
    pub(super) l: f64,
    pub(super) c: f64,
    pub(super) h: f64,
}

impl Shift {
    pub(super) const fn new(l: f64, c: f64, h: f64) -> Self {
        Self { l, c, h }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContrastDir {
    Lighter,
    Darker,
}

/// JavaScript-compatible clamp (`Math.max(min, Math.min(max, v))`) that never panics if `min > max`.
#[inline]
pub(super) fn clamp(v: f64, min: f64, max: f64) -> f64 {
    let hi = if v > max { max } else { v };
    if hi < min { min } else { hi }
}

#[inline]
pub(super) fn hue(v: f64) -> f64 {
    let r = v.rem_euclid(360.0);
    if r == 360.0 { 0.0 } else { r }
}

#[inline]
pub(super) fn hue_distance(a: f64, b: f64) -> f64 {
    let diff = (hue(a) - hue(b)).abs();
    if diff > 180.0 { 360.0 - diff } else { diff }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?)
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa` into sRGB RGBA bytes.
fn parse_hex_rgba(s: &str) -> Option<Rgba> {
    let bytes = s.trim().strip_prefix('#')?.as_bytes();
    match bytes {
        &[r, g, b] => Some([hex_nibble(r)? * 17, hex_nibble(g)? * 17, hex_nibble(b)? * 17, 255]),
        &[r, g, b, a] => Some([
            hex_nibble(r)? * 17,
            hex_nibble(g)? * 17,
            hex_nibble(b)? * 17,
            hex_nibble(a)? * 17,
        ]),
        &[r1, r2, g1, g2, b1, b2] => {
            Some([hex_byte(r1, r2)?, hex_byte(g1, g2)?, hex_byte(b1, b2)?, 255])
        }
        &[r1, r2, g1, g2, b1, b2, a1, a2] => {
            Some([hex_byte(r1, r2)?, hex_byte(g1, g2)?, hex_byte(b1, b2)?, hex_byte(a1, a2)?])
        }
        _ => None,
    }
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa`, discarding alpha (matching `hexToRgb`).
pub(super) fn parse_hex_rgb(s: &str) -> Option<Rgb> {
    let [r, g, b, _] = parse_hex_rgba(s)?;
    Some([r, g, b])
}

/// Parses opaque `#rgb` or `#rrggbb` only (matching `opaqueHex` in `v2/foreground.ts`).
pub(super) fn parse_opaque_hex_rgb(s: &str) -> Option<Rgb> {
    let bytes = s.strip_prefix('#')?.as_bytes();
    match bytes {
        &[r, g, b] => Some([hex_nibble(r)? * 17, hex_nibble(g)? * 17, hex_nibble(b)? * 17]),
        &[r1, r2, g1, g2, b1, b2] => {
            Some([hex_byte(r1, r2)?, hex_byte(g1, g2)?, hex_byte(b1, b2)?])
        }
        _ => None,
    }
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`, or `rgba(...)`.
pub(super) fn parse_css_color(s: &str) -> Option<Rgba> {
    let trimmed = s.trim();
    if trimmed.starts_with('#') {
        return parse_hex_rgba(trimmed);
    }
    let strip_ci = |prefix: &str| {
        trimmed.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix))?;
        trimmed.get(prefix.len()..)
    };
    let inner = strip_ci("rgba(").or_else(|| strip_ci("rgb("))?.strip_suffix(')')?;
    let mut parts = inner.split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace()).filter(|p| !p.is_empty());
    let channel = |p: &str| -> Option<u8> {
        let v: f64 = p.parse().ok()?;
        v.is_finite().then_some(clamp(v, 0.0, 255.0).round() as u8)
    };
    let r = channel(parts.next()?)?;
    let g = channel(parts.next()?)?;
    let b = channel(parts.next()?)?;
    let a = match parts.next() {
        None => 255,
        Some(raw) => {
            if parts.next().is_some() {
                return None;
            }
            let frac = if let Some(pct) = raw.strip_suffix('%') {
                pct.parse::<f64>().ok()? / 100.0
            } else {
                raw.parse::<f64>().ok()?
            };
            if !frac.is_finite() {
                return None;
            }
            (clamp(frac, 0.0, 1.0) * 255.0).round() as u8
        }
    };
    Some([r, g, b, a])
}

/// Formats sRGB RGBA bytes as lowercase `#rrggbbaa`.
pub(super) fn format_rgba_hex(rgba: Rgba) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(9);
    out.push('#');
    for byte in rgba {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Resolves a static `alpha-{dark|light}-<step>` ramp token matching `assets/theme.json`.
pub(super) fn alpha_ramp_rgba(name: &str) -> Option<Rgba> {
    let (rgb, rest) = if let Some(r) = name.strip_prefix("alpha-dark-") {
        ([0u8, 0, 0], r)
    } else if let Some(r) = name.strip_prefix("alpha-light-") {
        ([255u8, 255, 255], r)
    } else {
        return None;
    };
    let alpha = match rest {
        "0" => 0x00,
        "2" => 0x05,
        "4" => 0x0a,
        "6" => 0x0f,
        "8" => 0x14,
        "10" => 0x1a,
        "12" => 0x1f,
        "14" => 0x24,
        "16" => 0x29,
        "20" => 0x33,
        "24" => 0x3d,
        "30" => 0x4d,
        "40" => 0x66,
        "50" => 0x80,
        "60" => 0x99,
        "70" => 0xb2,
        "80" => 0xcc,
        "90" => 0xe5,
        "100" => 0xff,
        other => {
            let pct: u8 = other.parse().ok()?;
            if pct > 100 {
                return None;
            }
            (f64::from(pct) * 2.55).round() as u8
        }
    };
    Some([rgb[0], rgb[1], rgb[2], alpha])
}

#[inline]
pub(super) fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

#[inline]
fn linear_to_srgb(c: f64) -> f64 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

pub(super) fn rgb_to_oklch(rgb: Rgb) -> Oklch {
    let lr = srgb_to_linear(f64::from(rgb[0]) / 255.0);
    let lg = srgb_to_linear(f64::from(rgb[1]) / 255.0);
    let lb = srgb_to_linear(f64::from(rgb[2]) / 255.0);

    let l = (0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb).cbrt();
    let m = (0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb).cbrt();
    let s = (0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb).cbrt();

    let ok_l = 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s;
    let ok_a = 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s;
    let ok_b = 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s;

    let c = (ok_a * ok_a + ok_b * ok_b).sqrt();
    let mut h = ok_b.atan2(ok_a) * (180.0 / PI);
    if h < 0.0 {
        h += 360.0;
    }
    Oklch { l: ok_l, c, h }
}

fn oklch_to_rgb_f64(oklch: Oklch) -> [f64; 3] {
    let rad = oklch.h * PI / 180.0;
    let a = oklch.c * rad.cos();
    let b = oklch.c * rad.sin();

    let l = oklch.l + 0.3963377774 * a + 0.2158037573 * b;
    let m = oklch.l - 0.1055613458 * a - 0.0638541728 * b;
    let s = oklch.l - 0.0894841775 * a - 1.291485548 * b;

    let l3 = l * l * l;
    let m3 = m * m * m;
    let s3 = s * s * s;

    let lr = 4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3;
    let lg = -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3;
    let lb = -0.0041960863 * l3 - 0.7034186147 * m3 + 1.707614701 * s3;
    [linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb)]
}

#[inline]
fn in_srgb_gamut(rgb: [f64; 3]) -> bool {
    (0.0..=1.0).contains(&rgb[0]) && (0.0..=1.0).contains(&rgb[1]) && (0.0..=1.0).contains(&rgb[2])
}

#[inline]
fn quantize_rgb(rgb: [f64; 3]) -> Rgb {
    [
        (clamp(rgb[0], 0.0, 1.0) * 255.0).round() as u8,
        (clamp(rgb[1], 0.0, 1.0) * 255.0).round() as u8,
        (clamp(rgb[2], 0.0, 1.0) * 255.0).round() as u8,
    ]
}

pub(super) fn oklch_to_rgb(oklch: Oklch) -> Rgb {
    let base = Oklch { l: clamp(oklch.l, 0.0, 1.0), c: oklch.c.max(0.0), h: hue(oklch.h) };
    let initial = oklch_to_rgb_f64(base);
    if in_srgb_gamut(initial) {
        return quantize_rgb(initial);
    }
    let mut c = base.c;
    for _ in 0..24 {
        c *= 0.9;
        let next = oklch_to_rgb_f64(Oklch { c, ..base });
        if in_srgb_gamut(next) {
            return quantize_rgb(next);
        }
    }
    quantize_rgb(oklch_to_rgb_f64(Oklch { c: 0.0, ..base }))
}

pub(super) fn oklch_to_rgb_exact(oklch: Oklch) -> Rgb {
    let base = Oklch { l: clamp(oklch.l, 0.0, 1.0), c: oklch.c.max(0.0), h: hue(oklch.h) };
    let initial = oklch_to_rgb_f64(base);
    if in_srgb_gamut(initial) {
        return quantize_rgb(initial);
    }
    let mut lo = 0.0;
    let mut hi = base.c;
    for _ in 0..18 {
        let mid = (lo + hi) * 0.5;
        if in_srgb_gamut(oklch_to_rgb_f64(Oklch { c: mid, ..base })) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    quantize_rgb(oklch_to_rgb_f64(Oklch { c: lo, ..base }))
}

/// WCAG contrast ratio matching `contrastRatio` in `packages/ui/src/theme/color.ts`.
pub(super) fn contrast_ratio(fg: Rgb, bg: Rgb) -> f64 {
    let lin = |u: u8| {
        let c = f64::from(u) / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let lum = |rgb: Rgb| 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
    let f = lum(fg);
    let b = lum(bg);
    (f.max(b) + 0.05) / (f.min(b) + 0.05)
}

pub(super) fn ensure_contrast(color: Rgb, bg: Rgb, min_contrast: f64, dir: ContrastDir) -> Rgb {
    if contrast_ratio(color, bg) >= min_contrast {
        return color;
    }
    let base = rgb_to_oklch(color);
    let go_lighter = dir == ContrastDir::Lighter;
    let extreme = oklch_to_rgb_exact(Oklch { l: if go_lighter { 1.0 } else { 0.0 }, c: 0.0, h: base.h });
    if contrast_ratio(extreme, bg) < min_contrast {
        return extreme;
    }
    let (mut lo, mut hi) = if go_lighter { (base.l, 1.0) } else { (0.0, base.l) };
    for _ in 0..18 {
        let mid = (lo + hi) * 0.5;
        let passes = contrast_ratio(oklch_to_rgb_exact(Oklch { l: mid, ..base }), bg) >= min_contrast;
        if go_lighter {
            if passes {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if passes {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    oklch_to_rgb_exact(Oklch { l: if go_lighter { hi } else { lo }, ..base })
}

pub(super) fn mix_colors(c1: Rgb, c2: Rgb, amount: f64) -> Rgb {
    let a = rgb_to_oklch(c1);
    let b = rgb_to_oklch(c2);
    let delta = (b.h - a.h + 180.0).rem_euclid(360.0) - 180.0;
    oklch_to_rgb(Oklch {
        l: a.l + (b.l - a.l) * amount,
        c: a.c + (b.c - a.c) * amount,
        h: a.h + delta * amount,
    })
}

pub(super) fn shift(color: Rgb, delta: Shift) -> Rgb {
    let base = rgb_to_oklch(color);
    oklch_to_rgb(Oklch { l: base.l + delta.l, c: base.c * delta.c, h: base.h + delta.h })
}

pub(super) fn blend(fg: Rgb, bg: Rgb, alpha: f64) -> Rgb {
    let inv = 1.0 - alpha;
    quantize_rgb([
        (f64::from(fg[0]) / 255.0) * alpha + (f64::from(bg[0]) / 255.0) * inv,
        (f64::from(fg[1]) / 255.0) * alpha + (f64::from(bg[1]) / 255.0) * inv,
        (f64::from(fg[2]) / 255.0) * alpha + (f64::from(bg[2]) / 255.0) * inv,
    ])
}

pub(super) fn generate_scale(seed: Rgb, dark: bool) -> [Rgb; 12] {
    let base = rgb_to_oklch(seed);
    let light_steps = if dark {
        [
            0.118,
            0.138,
            0.167,
            0.202,
            0.246,
            0.304,
            0.378,
            0.468,
            clamp(base.l * 0.825, 0.53, 0.705),
            clamp(base.l * 0.89, 0.61, 0.79),
            clamp(base.l + 0.033, 0.868, 0.943),
            0.984,
        ]
    } else {
        [
            0.993,
            0.983,
            0.962,
            0.936,
            0.906,
            0.866,
            0.811,
            0.74,
            base.l,
            (base.l - 0.036).max(0.0),
            0.49,
            0.27,
        ]
    };
    let chroma = if dark {
        [0.52, 0.68, 0.86, 1.02, 1.14, 1.24, 1.36, 1.48, 1.56, 1.64, 1.62, 1.15]
    } else {
        [0.12, 0.24, 0.46, 0.68, 0.84, 0.98, 1.08, 1.16, 1.22, 1.26, 1.18, 0.98]
    };
    std::array::from_fn(|i| oklch_to_rgb(Oklch { l: light_steps[i], c: base.c * chroma[i], h: base.h }))
}

pub(super) fn generate_neutral_scale(seed: Rgb, dark: bool, ink: Option<Rgb>) -> [Rgb; 12] {
    let base = rgb_to_oklch(seed);
    if let Some(ink) = ink {
        let lift = |tone: f64| {
            oklch_to_rgb(Oklch {
                l: base.l + (1.0 - base.l) * tone,
                c: base.c * (1.0 - tone).max(0.0),
                h: base.h,
            })
        };
        let sink = |tone: f64| {
            oklch_to_rgb(Oklch {
                l: base.l * (1.0 - tone),
                c: base.c * (1.0 - tone * if dark { 0.12 } else { 0.3 }).max(0.0),
                h: base.h,
            })
        };
        let bg = if dark {
            sink(clamp(0.19 + (base.l - 0.12).max(0.0) * 0.33 + base.c * 1.95, 0.17, 0.27))
        } else if base.l < 0.82 {
            lift(0.86)
        } else {
            lift(clamp(0.1 + base.c * 3.2 + (0.95 - base.l).max(0.0) * 0.35, 0.1, 0.28))
        };
        let steps = if dark {
            [0.0, 0.018, 0.039, 0.064, 0.097, 0.143, 0.212, 0.31, 0.46, 0.649, 0.845, 0.984]
        } else {
            [0.0, 0.022, 0.042, 0.068, 0.102, 0.146, 0.208, 0.296, 0.432, 0.61, 0.81, 0.965]
        };
        return std::array::from_fn(|i| mix_colors(bg, ink, steps[i]));
    }
    let neutral_c = base.c.min(if dark { 0.068 } else { 0.04 });
    let light_steps = if dark {
        [
            0.138,
            0.156,
            0.178,
            0.202,
            0.232,
            0.272,
            0.326,
            0.404,
            clamp(base.l * 0.83, 0.43, 0.55),
            0.596,
            0.719,
            0.956,
        ]
    } else {
        [0.991, 0.979, 0.964, 0.946, 0.931, 0.913, 0.891, 0.83, base.l, 0.617, 0.542, 0.205]
    };
    std::array::from_fn(|i| oklch_to_rgb(Oklch { l: light_steps[i], c: neutral_c, h: base.h }))
}

pub(super) fn generate_neutral_alpha_scale(neutral: &[Rgb; 12], dark: bool) -> [Rgb; 12] {
    let alphas = if dark {
        [0.038, 0.066, 0.1, 0.142, 0.19, 0.252, 0.334, 0.446, 0.58, 0.718, 0.854, 0.985]
    } else {
        [0.03, 0.06, 0.1, 0.145, 0.2, 0.265, 0.35, 0.47, 0.61, 0.74, 0.86, 0.97]
    };
    std::array::from_fn(|i| blend(neutral[11], neutral[0], alphas[i]))
}