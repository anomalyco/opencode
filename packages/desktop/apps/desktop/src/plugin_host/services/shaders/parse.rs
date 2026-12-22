//! Parsing, validation, and indexed texture resolution helpers split from `services/shaders.rs`.

#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use opencode_plugin_spec as spec;
use rune::ColorMatrix;
#[cfg(not(target_arch = "wasm32"))]
use rune::{MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_FLOATS, Pixels, ShaderPending, SurfaceFit};
use rune_psychoscript::Data;

use super::super::{JsError, JsResult};
#[cfg(not(target_arch = "wasm32"))]
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::cx::{self, Dep};
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::images::load::Load;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub(crate) struct TextureSlotRef {
    pub image_id: u32,
    pub fit: Option<SurfaceFit>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct ResolvedTexture {
    pub pixels: Pixels,
    pub fit: Option<SurfaceFit>,
}

#[inline]
pub(crate) fn sanitize_f32(v: f64) -> f32 {
    let f = v as f32;
    if f.is_finite() { f } else { 0.0 }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn valid_entry_point(name: &str, max_len: usize) -> bool {
    !name.is_empty()
        && name.len() <= max_len
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.strip_prefix("./").unwrap_or(&trimmed);
    if stripped.is_empty() || stripped.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|&p| p == "." || p == "..") {
        return None;
    }
    Some(parts.join("/"))
}

fn finite_f32(v: f64) -> Option<f32> {
    let f = v as f32;
    f.is_finite().then_some(f)
}

/// Parses a `ColorFilterSpec` into a composed `ColorMatrix`.
/// When `matrix` is provided, it must contain **exactly 20 finite `f32` values** (otherwise an
/// error is returned rather than silently ignoring malformed entries or truncating extra values).
pub(crate) fn parse_color_filter(d: &Data) -> Result<Option<ColorMatrix>, String> {
    if !matches!(d, Data::Map(_)) {
        return Ok(None);
    }
    let f = |key: &str| {
        d.get(key)
            .as_f64()
            .or_else(|| d.get(key).as_i64().map(|n| n as f64))
            .and_then(finite_f32)
    };
    let mut m = ColorMatrix::IDENTITY;
    if let Some(v) = f("grayscale") {
        m = m.then(ColorMatrix::grayscale(v.clamp(0.0, 1.0)));
    }
    if let Some(v) = f("sepia") {
        m = m.then(ColorMatrix::sepia(v.clamp(0.0, 1.0)));
    }
    if let Some(v) = f("saturate") {
        m = m.then(ColorMatrix::saturate(v.max(0.0)));
    }
    if let Some(v) = f("contrast") {
        m = m.then(ColorMatrix::contrast(v.max(0.0)));
    }
    if let Some(v) = f("brightness") {
        m = m.then(ColorMatrix::brightness(v.max(0.0)));
    }
    if let Some(v) = f("invert") {
        m = m.then(ColorMatrix::invert(v.clamp(0.0, 1.0)));
    }
    if let Some(v) = f("hueRotate") {
        m = m.then(ColorMatrix::hue_rotate_deg(v));
    }
    if let Some(v) = f("opacity") {
        m = m.then(ColorMatrix::opacity(v.clamp(0.0, 1.0)));
    }
    match d.get("matrix") {
        Data::Nil => {}
        Data::List(arr) => {
            if arr.len() != 20 {
                return Err(format!("ColorFilterSpec.matrix must contain exactly 20 finite numbers, got {}", arr.len()));
            }
            let mut raw = [0.0_f32; 20];
            for (dst, item) in raw.iter_mut().zip(arr.iter()) {
                let Some(val) = item
                    .as_f64()
                    .or_else(|| item.as_i64().map(|x| x as f64))
                    .and_then(finite_f32)
                else {
                    return Err("ColorFilterSpec.matrix must contain only finite numbers".to_owned());
                };
                *dst = val;
            }
            let mat = ColorMatrix::from_array(raw);
            if !mat.is_finite() {
                return Err("ColorFilterSpec.matrix must be finite".to_owned());
            }
            m = m.then(mat);
        }
        _ => return Err("ColorFilterSpec.matrix must be an array of 20 finite numbers".to_owned()),
    }
    Ok((!m.is_identity()).then_some(m.canonicalize()))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parse_pending(d: &Data) -> ShaderPending {
    if d.as_str() == Some("hidden") {
        ShaderPending::Hidden
    } else {
        ShaderPending::Unshaded
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parse_uniform_vec(d: &Data) -> Option<Vec<f32>> {
    let Data::List(items) = d else { return None };
    let out: Vec<f32> = items
        .iter()
        .take(MAX_SHADER_UNIFORM_FLOATS)
        .map(|v| {
            v.as_f64()
                .or_else(|| v.as_i64().map(|n| n as f64))
                .map_or(0.0, sanitize_f32)
        })
        .collect();
    Some(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_image_id(d: &Data) -> Option<u32> {
    d.as_i64()
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| {
            d.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u32)
        })
        .or_else(|| d.as_str().and_then(|s| s.parse::<u32>().ok()))
}

/// Parses up to 4 indexed texture references without collapsing gaps so `t_tex0..t_tex3` indices
/// remain stable even when an earlier slot is pending or omitted.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parse_texture_refs(d: &Data) -> Vec<Option<TextureSlotRef>> {
    let Data::List(items) = d else { return Vec::new() };
    items
        .iter()
        .take(MAX_SHADER_TEXTURES)
        .map(|item| match item {
            Data::Map(_) => {
                let image_id = parse_image_id(item.get("image"))?;
                let fit = match item.get("fit").as_str() {
                    Some("fit") => Some(SurfaceFit::Fit),
                    Some("fill") => Some(SurfaceFit::Fill),
                    Some("stretch") => Some(SurfaceFit::Stretch),
                    _ => None,
                };
                Some(TextureSlotRef { image_id, fit })
            }
            other => Some(TextureSlotRef { image_id: parse_image_id(other)?, fit: None }),
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn empty_tex_pixels() -> Pixels {
    static EMPTY: OnceLock<Pixels> = OnceLock::new();
    EMPTY.get_or_init(|| Pixels::from_rgba(1, 1, vec![0u8, 0, 0, 0])).clone()
}

/// Resolves indexed texture references for `plugin`, preserving exact `t_tex0..t_tex3` slot
/// positions by inserting a shared 1×1 transparent placeholder when an earlier slot is not yet ready.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resolve_texture_refs(
    app: &App,
    plugin: &Rc<str>,
    refs: &[Option<TextureSlotRef>],
    track_dep: bool,
) -> Vec<ResolvedTexture> {
    if refs.is_empty() {
        return Vec::new();
    }
    let mut images = app.plugins.shared.images.borrow_mut();
    let mut resolved: Vec<Option<ResolvedTexture>> = Vec::with_capacity(refs.len());
    let mut last_ready = None;
    for (idx, slot) in refs.iter().enumerate() {
        let Some(r) = slot else {
            resolved.push(None);
            continue;
        };
        if track_dep {
            cx::read(Dep::Image(Rc::clone(plugin), r.image_id));
        }
        if let Some(pixels) = images.get(plugin, r.image_id).and_then(Load::pixels).cloned() {
            resolved.push(Some(ResolvedTexture { pixels, fit: r.fit }));
            last_ready = Some(idx);
        } else {
            resolved.push(None);
        }
    }
    let Some(end) = last_ready else { return Vec::new() };
    resolved
        .into_iter()
        .take(end + 1)
        .map(|o| o.unwrap_or_else(|| ResolvedTexture { pixels: empty_tex_pixels(), fit: None }))
        .collect()
}

pub(crate) fn parse_target(raw: &str) -> JsResult<spec::ShaderTarget> {
    match raw {
        "window" => Ok(spec::ShaderTarget::Window),
        "content" => Ok(spec::ShaderTarget::Content),
        "sidebar" => Ok(spec::ShaderTarget::Sidebar),
        "timeline" => Ok(spec::ShaderTarget::Timeline),
        other => Err(JsError::runtime(format!("Shaders: invalid target {other:?}"))),
    }
}