//! Shared image aspect-ratio and resolution-tier sizing math.
//!
//! Exact port of `packages/ai/src/protocols/utils/image-sizing.ts`.

use crate::error::Result;
use crate::media::protocol::{MediaIdentity, is_unsigned_decimal};

pub(crate) use crate::media::protocol::parse_aspect;

const SEARCH_RADIUS: u32 = 256;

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
    if !is_unsigned_decimal(stripped) {
        return None;
    }
    let value = stripped.parse::<f64>().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let pixels = (value * 1024.0).powi(2);
    (pixels.is_finite() && pixels > 0.0).then_some(value)
}

/// Free width and height: the tier sets pixel count (`1K` ~ `1024^2`), the aspect sets proportions.
pub fn fit(shape: Shape<'_>, limits: Limits) -> Size {
    let multiple = limits.multiple.max(1);
    let max_units = u32::MAX / multiple;
    let max_ratio = match limits.max_ratio {
        Some(r) if r.is_finite() && r >= 1.0 => r,
        _ => f64::INFINITY,
    };
    let ratio = aspect_ratio(shape).clamp(1.0 / max_ratio, max_ratio);
    let side = shape.resolution.and_then(tier).unwrap_or(1.0) * 1024.0;
    let area = side * side;
    let sqrt_ratio = ratio.sqrt();
    let width = side * sqrt_ratio;
    let height = side / sqrt_ratio;

    let min_edge_up = match limits.min_edge {
        Some(v) if v > 0 => (v as f64) / width.min(height),
        _ => 0.0,
    };
    let min_pixels_up = match limits.min_pixels {
        Some(v) if v > 0 => ((v as f64) / area).sqrt(),
        _ => 0.0,
    };
    let up = min_edge_up.max(min_pixels_up);
    let scaled = up.max(1.0);

    let max_edge_cap = match limits.max_edge {
        Some(v) => (v as f64) / width.max(height),
        None => f64::INFINITY,
    };
    let max_pixels_cap = match limits.max_pixels {
        Some(v) => ((v as f64) / area).sqrt(),
        None => f64::INFINITY,
    };
    let cap = max_edge_cap.min(max_pixels_cap);

    let factor = scaled.min(cap);
    let tw = width * factor;
    let th = height * factor;
    let mult = multiple as f64;
    let snap = |edge: f64| -> u32 {
        let raw = edge / mult;
        let fixed: f64 = format!("{raw:.6}").parse().unwrap_or(raw);
        let units = if cap <= scaled {
            fixed.floor()
        } else if up >= 1.0 {
            fixed.ceil()
        } else {
            (fixed + 0.5).floor()
        };
        (units as u32).clamp(1, max_units) * multiple
    };

    let size = Size {
        width: snap(tw),
        height: snap(th),
    };
    let actual_ratio = (size.width.max(size.height) as f64) / (size.width.min(size.height) as f64);
    if max_ratio.is_finite() && actual_ratio > max_ratio {
        let repaired = repair_ratio(tw, th, limits, multiple, max_ratio);
        return repaired.unwrap_or(size);
    }
    size
}

fn repair_ratio(
    target_width: f64,
    target_height: f64,
    limits: Limits,
    multiple: u32,
    max_ratio: f64,
) -> Option<Size> {
    let landscape = target_width >= target_height;
    let mult = multiple as f64;
    let ts = target_width.min(target_height) / mult;
    let tl = target_width.max(target_height) / mult;
    if !ts.is_finite() || !tl.is_finite() {
        return None;
    }

    let max_units = u32::MAX / multiple;
    let m_sq = (multiple as u128) * (multiple as u128);

    let min_edge_units = match limits.min_edge {
        Some(v) if v > 0 => v.div_ceil(multiple),
        _ => 1,
    };
    let max_edge_units = limits.max_edge.map(|v| v / multiple);
    let min_area_units = match limits.min_pixels {
        Some(v) if v > 0 => Some((v as u128).div_ceil(m_sq)),
        _ => None,
    };
    let max_area_units = limits.max_pixels.map(|v| (v as u128) / m_sq);

    let mut u_lo = min_edge_units.max(1);
    if let Some(min_area) = min_area_units {
        let from_ratio = ((min_area as f64) / max_ratio).sqrt().floor();
        if from_ratio > max_units as f64 {
            return None;
        }
        u_lo = u_lo.max(from_ratio as u32);
        if let Some(max_edge) = max_edge_units {
            if max_edge == 0 {
                return None;
            }
            let from_edge = min_area.div_ceil(max_edge as u128);
            if from_edge > max_units as u128 {
                return None;
            }
            u_lo = u_lo.max(from_edge as u32);
        }
    }

    let mut u_hi = max_units;
    if let Some(max_edge) = max_edge_units {
        u_hi = u_hi.min(max_edge);
    }
    if let Some(max_area) = max_area_units {
        if max_area == 0 {
            return None;
        }
        let max_u = max_area.isqrt().min(max_units as u128) as u32;
        u_hi = u_hi.min(max_u);
    }
    if u_lo > u_hi {
        return None;
    }

    let u0 = (ts.round() as u32).clamp(u_lo, u_hi);
    let mut best: Option<(u32, u32, f64)> = None;

    let evaluate = |u: u32, best: &mut Option<(u32, u32, f64)>| {
        let mut v_lo = u;
        if let Some(min_area) = min_area_units {
            let needed = min_area.div_ceil(u as u128);
            if needed > max_units as u128 {
                return;
            }
            v_lo = v_lo.max(needed as u32);
        }

        let raw_hi = ((u as f64) * max_ratio).floor();
        let mut v_hi = if raw_hi >= max_units as f64 {
            max_units
        } else {
            raw_hi as u32
        };
        let short_px = (u * multiple) as f64;
        while v_hi < max_units && (((v_hi + 1) * multiple) as f64) / short_px <= max_ratio {
            v_hi += 1;
        }
        while v_hi > 0 && ((v_hi * multiple) as f64) / short_px > max_ratio {
            v_hi -= 1;
        }
        if let Some(max_edge) = max_edge_units {
            v_hi = v_hi.min(max_edge);
        }
        if let Some(max_area) = max_area_units {
            let cap = (max_area / (u as u128)).min(max_units as u128) as u32;
            v_hi = v_hi.min(cap);
        }
        if v_lo > v_hi {
            return;
        }

        let v = (tl.round() as u32).clamp(v_lo, v_hi);
        let dist = ((u as f64) - ts).abs() + ((v as f64) - tl).abs();
        if best.is_none_or(|(_, _, best_dist)| dist < best_dist) {
            *best = Some((u, v, dist));
        }
    };

    for delta in 0..=SEARCH_RADIUS {
        if delta == 0 {
            evaluate(u0, &mut best);
            continue;
        }
        let lo = u0.checked_sub(delta).filter(|&u| u >= u_lo);
        let hi = u0.checked_add(delta).filter(|&u| u <= u_hi);
        let floor_dist = match (lo, hi) {
            (Some(l), Some(h)) => ((l as f64) - ts).abs().min(((h as f64) - ts).abs()),
            (Some(l), None) => ((l as f64) - ts).abs(),
            (None, Some(h)) => ((h as f64) - ts).abs(),
            (None, None) => break,
        };
        if best.is_some_and(|(_, _, best_dist)| floor_dist >= best_dist) {
            break;
        }
        if let Some(u) = lo {
            evaluate(u, &mut best);
        }
        if let Some(u) = hi {
            evaluate(u, &mut best);
        }
    }

    let (u, v, _) = best?;
    let short = u * multiple;
    let long = v * multiple;
    Some(if landscape {
        Size {
            width: long,
            height: short,
        }
    } else {
        Size {
            width: short,
            height: long,
        }
    })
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
    let requested_aspect = shape.aspect.and_then(parse_aspect);
    let aspect_missed = shape.aspect.is_some()
        && match requested_aspect {
            None => true,
            Some(ratio) => {
                let actual = (size.width as f64) / (size.height as f64);
                (actual / ratio).ln().abs() > 0.02
            }
        };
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
    shape.aspect.and_then(parse_aspect).unwrap_or(1.0)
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
