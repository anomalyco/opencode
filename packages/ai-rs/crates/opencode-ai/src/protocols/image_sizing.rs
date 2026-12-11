//! Shared image aspect-ratio and resolution-tier sizing math.
//!
//! Exact port of `packages/ai/src/protocols/utils/image-sizing.ts`.

use crate::error::Result;
use crate::media::protocol::MediaIdentity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Shape<'a> {
    pub aspect: Option<&'a str>,
    pub resolution: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub multiple: u32,
    pub min_edge: Option<u32>,
    pub max_edge: Option<u32>,
    pub min_pixels: Option<u64>,
    pub max_pixels: Option<u64>,
    /// Long edge over short edge.
    pub max_ratio: Option<f64>,
}

impl Limits {
    pub const fn multiple(multiple: u32) -> Self {
        Self {
            multiple,
            min_edge: None,
            max_edge: None,
            min_pixels: None,
            max_pixels: None,
            max_ratio: None,
        }
    }
}

pub fn is_requested(shape: Shape<'_>) -> bool {
    shape.aspect.is_some() || shape.resolution.is_some()
}

/// `1K` is `1.0`, `2K` is `2.0`, `0.5K` is `0.5`; anything else is `None`.
pub fn tier(resolution: &str) -> Option<f64> {
    let stripped = resolution
        .strip_suffix('k')
        .or_else(|| resolution.strip_suffix('K'))?;
    if stripped.is_empty() {
        return None;
    }
    let mut parts = stripped.split('.');
    let int_part = parts.next()?;
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(frac) = parts.next() {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) || parts.next().is_some() {
            return None;
        }
    }
    stripped.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Free width and height: the tier sets pixel count (`1K` ~ `1024^2`), the aspect sets proportions.
pub fn fit(shape: Shape<'_>, limits: Limits) -> Size {
    let max_ratio = limits.max_ratio.unwrap_or(f64::INFINITY);
    let ratio = aspect_ratio(shape).clamp(1.0 / max_ratio, max_ratio);
    let area = target_pixels(shape);
    let width = (area * ratio).sqrt();
    let height = (area / ratio).sqrt();

    let min_edge = limits.min_edge.unwrap_or(0) as f64;
    let min_pixels = limits.min_pixels.unwrap_or(0) as f64;
    let up = (min_edge / width.min(height)).max((min_pixels / area).sqrt());
    let scaled = up.max(1.0);

    let max_edge = limits.max_edge.map(|v| v as f64).unwrap_or(f64::INFINITY);
    let max_pixels = limits.max_pixels.map(|v| v as f64).unwrap_or(f64::INFINITY);
    let down = (max_edge / (width.max(height) * scaled)).min((max_pixels / area).sqrt() / scaled);

    let mult = limits.multiple as f64;
    let snap = |edge: f64| -> u32 {
        let raw = (edge * scaled * down.min(1.0)) / mult;
        let fixed: f64 = format!("{raw:.6}").parse().unwrap_or(raw);
        let units = if down <= 1.0 {
            fixed.floor()
        } else if up >= 1.0 {
            fixed.ceil()
        } else {
            (fixed + 0.5).floor()
        };
        ((units as i64).max(1) as u32) * limits.multiple
    };

    Size {
        width: snap(width),
        height: snap(height),
    }
}

/// The listed size closest to the shape: nearest aspect ratio first, then nearest pixel count.
pub fn nearest(shape: Shape<'_>, sizes: &[Size]) -> Size {
    let Some((&first, rest)) = sizes.split_first() else {
        return Size {
            width: 1024,
            height: 1024,
        };
    };
    let ratio = aspect_ratio(shape).ln();
    let area = target_pixels(shape).ln();
    let distance = |size: Size| -> (f64, f64) {
        let r = ((size.width as f64) / (size.height as f64)).ln();
        let a = ((size.width as f64) * (size.height as f64)).ln();
        ((r - ratio).abs(), (a - area).abs())
    };
    rest.iter().copied().fold(first, |best, size| {
        let (sr, sa) = distance(size);
        let (br, ba) = distance(best);
        if (sr - br).abs() > 1e-9 {
            if sr < br { size } else { best }
        } else if sa < ba {
            size
        } else {
            best
        }
    })
}

/// Free width and height that must honor the requested shape; fails with `Unsupported` if missed.
pub fn exact(route: MediaIdentity, shape: Shape<'_>, limits: Limits) -> Result<Option<Size>> {
    if !is_requested(shape) {
        return Ok(None);
    }
    let size = fit(shape, limits);
    if let Some(requested) = missed(shape, size) {
        let op = if shape.resolution.is_none() {
            "media.aspect"
        } else {
            "media.resolution"
        };
        return Err(route.unsupported(
            op,
            format!(
                "{} can't render {requested}; the closest size it takes is {}. Change aspect or resolution, or set the size in native",
                route.name,
                describe(size)
            ),
        ));
    }
    Ok(Some(size))
}

fn missed(shape: Shape<'_>, size: Size) -> Option<String> {
    let aspect_missed = shape.aspect.is_some()
        && (((size.width as f64) / (size.height as f64)) / aspect_ratio(shape))
            .ln()
            .abs()
            > 0.02;
    let requested_tier = shape.resolution.and_then(tier);
    let resolution_missed = shape.resolution.is_some()
        && match requested_tier {
            None => true,
            Some(t) => {
                ((((size.width as f64) * (size.height as f64)).sqrt()) / (t * 1024.0))
                    .log2()
                    .abs()
                    > 0.5
            }
        };
    if !aspect_missed && !resolution_missed {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(a) = shape.aspect {
        parts.push(a);
    }
    if let Some(r) = shape.resolution {
        parts.push(r);
    }
    Some(parts.join(" at "))
}

fn aspect_ratio(shape: Shape<'_>) -> f64 {
    let raw = shape.aspect.unwrap_or("1:1");
    let Some((w, h)) = raw.split_once(':') else {
        return 1.0;
    };
    let w: f64 = w.parse().unwrap_or(1.0);
    let h: f64 = h.parse().unwrap_or(1.0);
    if h == 0.0 { 1.0 } else { w / h }
}

fn target_pixels(shape: Shape<'_>) -> f64 {
    let t = shape.resolution.and_then(tier).unwrap_or(1.0);
    (t * 1024.0).powi(2)
}

pub fn describe(size: Size) -> String {
    let divisor = gcd(size.width, size.height);
    let w = size.width / divisor;
    let h = size.height / divisor;
    let ratio = if w <= 32 && h <= 32 {
        format!("{w}:{h}")
    } else {
        format!("{:.2}:1", (size.width as f64) / (size.height as f64))
    };
    format!("{}x{} ({ratio})", size.width, size.height)
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}
