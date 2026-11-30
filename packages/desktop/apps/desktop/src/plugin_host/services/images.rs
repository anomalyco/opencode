//! `Images` and `ui.image`: images a plugin loads from a source or hands over, held by the
//! window's store (`plugin_host::images`), which reads and decodes them off the UI thread and
//! steps each one's load machine in the host's poll. A render only reads where one stands
//! (`Dep::Image`), so a surface at rest enters no VM; as an image lands or fails, the surfaces
//! that drew it run again.

use std::rc::Rc;

use mlua::{Lua, Table, Value};
use rune::{El, SurfaceFit, Transition, el};
use rune_luau::NodeArgs;

use super::{method, record, with_app};
use crate::App;
use crate::plugin_host::images::load::{self, Load, Source};
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::sources::Origin;
use crate::plugin_host::vm::Vmx;

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    let plugin = vmx.half.id.clone();
    method(lua, t, "Load", move |_, (src, opts_val): (String, Option<Value>)| {
        let max_size = decode_max_size(opts_val)?;
        with_app("Images:Load", |app| Ok(load_src_scaled(app, &plugin, &src, max_size)))
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "LoadWorkspace", move |_, (path, opts_val): (String, Option<Value>)| {
        let max_size = decode_max_size(opts_val)?;
        with_app("Images:LoadWorkspace", |app| Ok(load_workspace_image(app, &plugin, &path, max_size)))
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "State", move |lua, id: u32| {
        cx::read(Dep::Image(plugin.clone(), id));
        with_app("Images:State", |app| {
            let images = app.plugins.shared.images.borrow();
            let load = images.get(&plugin, id);
            record(lua, 4, |o| match load {
                Some(Load::Loaded { size: [w, h], .. } | Load::Surface { size: [w, h], .. }) => {
                    o.str(c"status", "loaded");
                    o.num(c"width", f64::from(*w));
                    o.num(c"height", f64::from(*h));
                }
                Some(Load::Failed(why)) => {
                    o.str(c"status", "failed");
                    o.str(c"error", why);
                }
                Some(other) => o.str(c"status", other.status()),
                None => {
                    o.str(c"status", "failed");
                    o.str(c"error", "no such image");
                }
            })
        })
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "VideoFailed", move |_, src: String| {
        cx::read(Dep::Video(plugin.clone(), src.clone()));
        with_app("Images:VideoFailed", |app| Ok(app.plugins.shared.videos.borrow().inline_failed(&plugin, &src)))
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "FromEncoded", move |_, data: Value| {
        let bytes = bytes_of(&data).ok_or_else(|| mlua::Error::runtime("Images:FromEncoded takes a buffer or a string"))?;
        with_app("Images:FromEncoded", |app| Ok(handed(app.plugins.shared.images.borrow_mut().add(&plugin, &bytes, 0, 0))))
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "FromSvg", move |_, svg: String| with_app("Images:FromSvg", |app| Ok(handed(app.plugins.shared.images.borrow_mut().add_svg(&plugin, &svg)))))?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "FromRgba", move |_, (pixels, width, height): (Value, u32, u32)| {
        let bytes = bytes_of(&pixels).ok_or_else(|| mlua::Error::runtime("Images:FromRgba takes a buffer or a string"))?;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        with_app("Images:FromRgba", |app| Ok(handed(app.plugins.shared.images.borrow_mut().add(&plugin, &bytes, width, height))))
    })?;
    let plugin = vmx.half.id.clone();
    let vm = vmx.vm.clone();
    method(lua, t, "CreateSurface", move |_, (width, height): (u32, u32)| {
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let vm_id = Some(vm.get());
        with_app("Images:CreateSurface", |app| {
            Ok(handed(app.plugins.shared.images.borrow_mut().create_surface(&plugin, vm_id, width, height)))
        })
    })?;
    let plugin = vmx.half.id.clone();
    let vm = vmx.vm.clone();
    method(lua, t, "UpdateRgba", move |_, (id, pixels, width, height): (u32, Value, u32, u32)| {
        let bytes = bytes_of(&pixels).ok_or_else(|| mlua::Error::runtime("Images:UpdateRgba takes a buffer or a string"))?;
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let vm_id = Some(vm.get());
        with_app("Images:UpdateRgba", |app| {
            Ok(app.plugins.shared.images.borrow_mut().update_rgba(&plugin, vm_id, id, bytes, width, height))
        })
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "Release", move |_, id: u32| {
        with_app("Images:Release", |app| {
            app.plugins.shared.images.borrow_mut().remove(&plugin, id);
            Ok(())
        })
    })
}

/// An id the store handed back, nil when it refused (0).
fn handed(id: u32) -> Option<u32> {
    (id != 0).then_some(id)
}

fn bytes_of(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::String(s) => Some(s.as_bytes().to_vec()),
        Value::Buffer(b) => Some(b.to_vec()),
        _ => None,
    }
}

fn decode_max_size(opts_val: Option<Value>) -> mlua::Result<Option<u32>> {
    match opts_val {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::Table(t)) => {
            let max = t.raw_get::<Option<i64>>("maxSize")?;
            Ok(max.filter(|&n| n > 0).map(|n| u32::try_from(n).unwrap_or(8192)))
        }
        Some(_) => Err(mlua::Error::runtime("ImageLoadOptions: expected table")),
    }
}

/// Plugin `plugin`'s image from `src` (`Images:Load`): the web, the window's server, a data URL
/// or a file of the plugin's folder.
pub fn load_src(app: &App, plugin: &str, src: &str) -> u32 {
    load_src_scaled(app, plugin, src, None)
}

fn load_src_scaled(app: &App, plugin: &str, src: &str, max_size: Option<u32>) -> u32 {
    let src = src.trim();
    let lower = src.get(..8).unwrap_or(src).to_ascii_lowercase();
    let (key, source): (String, Box<dyn FnOnce() -> Option<Source>>) = if lower.starts_with("https://") || lower.starts_with("http://") {
        let url = src.to_owned();
        (format!("web:{src}"), Box::new(move || Some(Source::Web(url))))
    } else if lower.starts_with("data:") {
        use sha2::{Digest, Sha256};
        let url = src.to_owned();
        let digest = Sha256::digest(src.as_bytes());
        (format!("data:{digest:x}"), Box::new(move || Some(Source::Data(url))))
    } else if src.starts_with('/') && !src.starts_with("//") {
        let server = match &*app.source {
            crate::Source::Live { server, .. } => Some(server.clone()),
            _ => None,
        };
        let path = src.to_owned();
        (format!("server:{}:{src}", app.server_key().unwrap_or_default()), Box::new(move || Some(Source::Server { server: server?, path })))
    } else {
        let origin = app.plugins.list.iter().find(|p| *p.half.id == *plugin).map(|p| p.origin.clone());
        let path = src.replace('\\', "/");
        (format!("file:{path}"), Box::new(move || plugin_file(origin?, &path)))
    };
    app.plugins.shared.images.borrow_mut().load_scaled(plugin, key, max_size, source)
}

#[cfg(not(target_arch = "wasm32"))]
fn load_workspace_image(app: &App, plugin: &str, path: &str, max_size: Option<u32>) -> Option<u32> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let root = super::workspace::resolve_local_workspace_root().ok()?;
    let norm_path = trimmed.replace('\\', "/");
    let key = format!("ws:{root}:{norm_path}");
    let rel = trimmed.to_owned();
    let id = app
        .plugins
        .shared
        .images
        .borrow_mut()
        .load_scaled(plugin, key, max_size, move || {
            Some(Source::WorkspaceFile { root, path: rel })
        });
    handed(id)
}

#[cfg(target_arch = "wasm32")]
fn load_workspace_image(_app: &App, _plugin: &str, _path: &str, _max_size: Option<u32>) -> Option<u32> {
    None
}

/// File `path` of a plugin's folder: relative, and inside it.
fn plugin_file(origin: Origin, path: &str) -> Option<Source> {
    let inside = !path.is_empty() && !path.starts_with('/') && !path.contains(':') && path.split('/').all(|part| !part.is_empty() && part != "..");
    if !inside {
        return None;
    }
    match origin {
        Origin::Dir { dir, .. } => Some(Source::File(dir.join(path))),
        Origin::Embedded(files, _) => files.iter().find(|(name, _)| name.replace('\\', "/") == path).map(|(_, text)| Source::Embedded(text)),
    }
}



/// `ui.image(props, fallback?)`: the image fitted in its box over its placeholder, the fallback
/// in its place once it failed, and the image viewer on a press with `preview`.
pub fn node(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let plugin = cx::rendering().ok_or("ui.image draws only while a plugin renders")?;
        let id = match (a.number("image"), a.string("src").map(str::to_owned)) {
            (Some(id), _) => id as u32,
            (None, Some(src)) => load_src(app, &plugin, &src),
            (None, None) => return Err("give it an image or a src".into()),
        };
        cx::read(Dep::Image(plugin.clone(), id));
        let images = app.plugins.shared.images.borrow();
        let state = images.get(&plugin, id);
        if matches!(state, None | Some(Load::Failed(_))) && !a.children.is_empty() {
            let mut fallback = std::mem::take(&mut a.children);
            return Ok(if fallback.len() == 1 { fallback.remove(0) } else { el().children(fallback) });
        }
        let fit = a.string("fit").map(str::to_owned);
        let draw = |pic: El, pixels: &rune::Pixels| match fit.as_deref() {
            Some("cover") => pic.pixels_fit(pixels, SurfaceFit::Fill),
            Some("fill") => pic.pixels(pixels),
            _ => pic.pixels_fit(pixels, SurfaceFit::Fit),
        };
        let radius = a.number("radius").unwrap_or(0.0) as f32;
        let placeholder = a.color("placeholder");
        let label = a.string("label").map(str::to_owned);
        let loaded = matches!(state, Some(Load::Loaded { .. }));
        let mut out = el().role("img");
        if let Some(label) = &label {
            out = out.label(label.clone());
        }
        if radius > 0.0 {
            out = out.radius(radius).clip_rounded(radius);
        }
        if let Some(c) = placeholder {
            out = out.fill(c);
        }
        let pixels = state.and_then(Load::pixels);
        out = if placeholder.is_some() {
            // Transparent pixels still show the placeholder underneath. Decode completion is not input.
            match pixels {
                Some(pixels) => out.child(draw(el().key("image").w_full().h_full().transition(Transition::none()), pixels)),
                None => out,
            }
        } else {
            match pixels {
                Some(pixels) => draw(out, pixels),
                None => out,
            }
        };
        if !a.flag("preview") {
            return Ok(out);
        }
        let Some((image, bytes)) = state.and_then(crate::plugin_host::images::shown).filter(|_| loaded) else { return Ok(out) };
        let file = opencode_kit::model::Attachment { mime: load::mime(&bytes).into(), name: label.unwrap_or_else(|| "image".into()), bytes, media: None };
        Ok(session_view::images::opens::<App>(app, out, el(), session_view::images::Strip::new(format!("plugin-image-{plugin}-{id}"), std::sync::Arc::from([file]), 0), image, None))
    })
    .ok_or_else(|| "ui.image draws only in a window".to_owned())?
}
