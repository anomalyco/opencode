//! `Images` and `ui.image`: images a plugin loads from a source or hands over, held by the
//! window's store (`plugin_host::images`), which reads and decodes them off the UI thread and
//! steps each one's load machine in the host's poll. A render only reads where one stands
//! (`Dep::Image`), so a surface at rest enters no VM; as an image lands or fails, the surfaces
//! that drew it run again.

use std::rc::Rc;

use rune::{El, SurfaceFit, Transition, el};
use rune_psychoscript::NodeArgs;

use super::{
    HostCtx, JsError, JsResult, Val, arg_str, arg_u64, arg_val, bytes_of, method, record, with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::images::load::{self, Load, Source};
use crate::plugin_host::sources::Origin;
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "Load", move |ctx, args| {
        let src = arg_str(ctx, args, 0)?;
        let max_size = decode_max_size(ctx, arg_val(args, 1))?;
        with_app("Images.Load", |app| {
            Ok(Val::from(load_src_scaled(app, &plugin, &src, max_size)))
        })
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "LoadWorkspace", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        let max_size = decode_max_size(ctx, arg_val(args, 1))?;
        with_app("Images.LoadWorkspace", |app| {
            Ok(match load_workspace_image(app, &plugin, &path, max_size) {
                Some(id) => Val::from(id),
                None => Val::NULL,
            })
        })
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "State", move |ctx, args| {
        let id = arg_u64(args, 0)? as u32;
        cx::read(Dep::Image(plugin.clone(), id));
        with_app("Images.State", |app| {
            let images = app.plugins.shared.images.borrow();
            let load = images.get(&plugin, id);
            Ok(record(ctx, 4, |o| match load {
                Some(Load::Loaded { size: [w, h], .. } | Load::Surface { size: [w, h], .. }) => {
                    o.str("status", "loaded");
                    o.num("width", f64::from(*w));
                    o.num("height", f64::from(*h));
                }
                Some(Load::Failed(why)) => {
                    o.str("status", "failed");
                    o.str("error", why);
                }
                Some(other) => {
                    o.str("status", other.status());
                }
                None => {
                    o.str("status", "failed");
                    o.str("error", "no such image");
                }
            }))
        })
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "VideoFailed", move |ctx, args| {
        let src = arg_str(ctx, args, 0)?;
        cx::read(Dep::Video(plugin.clone(), src.clone()));
        with_app("Images.VideoFailed", |app| {
            Ok(Val::bool(app.plugins.shared.videos.borrow().inline_failed(&plugin, &src)))
        })
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "FromEncoded", move |ctx, args| {
        let data = arg_val(args, 0);
        let bytes = bytes_of(ctx, data)
            .ok_or_else(|| JsError::runtime("Images.FromEncoded takes a Uint8Array or a string"))?;
        with_app("Images.FromEncoded", |app| {
            let id = handed(app.plugins.shared.images.borrow_mut().add(&plugin, &bytes, 0, 0));
            Ok(id.map_or(Val::NULL, Val::from))
        })
    });
    let plugin = vmx.half.id.clone();
    let vm = vmx.vm.clone();
    method(ctx, obj, "FromSvg", move |ctx, args| {
        let svg = arg_str(ctx, args, 0)?;
        let vm_id = Some(vm.get());
        with_app("Images.FromSvg", |app| {
            let id = handed(app.plugins.shared.images.borrow_mut().add_svg_with_vm(&plugin, vm_id, &svg));
            #[cfg(not(target_arch = "wasm32"))]
            if crate::headless() && !crate::realtime()
                && let Some(raw_id) = id
            {
                let pending = app.plugins.shared.images.borrow().pending_decode(raw_id);
                if let Some(img) = pending {
                    let deadline = rune::time::now() + std::time::Duration::from_millis(2500);
                    while !img.is_ready() && rune::time::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                app.plugins.shared.images.borrow_mut().settle_decoded(raw_id);
            }
            Ok(id.map_or(Val::NULL, Val::from))
        })
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "FromRgba", move |ctx, args| {
        let pixels = arg_val(args, 0);
        let width = arg_u64(args, 1)? as u32;
        let height = arg_u64(args, 2)? as u32;
        let bytes = bytes_of(ctx, pixels)
            .ok_or_else(|| JsError::runtime("Images.FromRgba takes a Uint8Array or a string"))?;
        if width == 0 || height == 0 {
            return Ok(Val::NULL);
        }
        with_app("Images.FromRgba", |app| {
            let id =
                handed(app.plugins.shared.images.borrow_mut().add(&plugin, &bytes, width, height));
            Ok(id.map_or(Val::NULL, Val::from))
        })
    });
    let plugin = vmx.half.id.clone();
    let vm = vmx.vm.clone();
    method(ctx, obj, "CreateSurface", move |_, args| {
        let width = arg_u64(args, 0)? as u32;
        let height = arg_u64(args, 1)? as u32;
        if width == 0 || height == 0 {
            return Ok(Val::NULL);
        }
        let vm_id = Some(vm.get());
        with_app("Images.CreateSurface", |app| {
            let id = handed(
                app.plugins.shared.images.borrow_mut().create_surface(&plugin, vm_id, width, height),
            );
            Ok(id.map_or(Val::NULL, Val::from))
        })
    });
    let plugin = vmx.half.id.clone();
    let vm = vmx.vm.clone();
    method(ctx, obj, "UpdateRgba", move |ctx, args| {
        let id = arg_u64(args, 0)? as u32;
        let pixels = arg_val(args, 1);
        let width = arg_u64(args, 2)? as u32;
        let height = arg_u64(args, 3)? as u32;
        let bytes = bytes_of(ctx, pixels)
            .ok_or_else(|| JsError::runtime("Images.UpdateRgba takes a Uint8Array or a string"))?;
        if width == 0 || height == 0 {
            return Ok(Val::bool(false));
        }
        let vm_id = Some(vm.get());
        with_app("Images.UpdateRgba", |app| {
            Ok(Val::bool(
                app.plugins
                    .shared
                    .images
                    .borrow_mut()
                    .update_rgba(&plugin, vm_id, id, bytes, width, height),
            ))
        })
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "Release", move |_, args| {
        let id = arg_u64(args, 0)? as u32;
        with_app("Images.Release", |app| {
            app.plugins.shared.images.borrow_mut().remove(&plugin, id);
            Ok(Val::UNDEFINED)
        })
    });
    Ok(())
}

/// An id the store handed back, None when it refused (0).
fn handed(id: u32) -> Option<u32> {
    (id != 0).then_some(id)
}

fn decode_max_size(ctx: &mut HostCtx<'_>, opts_val: Val) -> JsResult<Option<u32>> {
    if opts_val.is_nullish() {
        return Ok(None);
    }
    if !ctx.is_object(opts_val) {
        return Err(JsError::runtime("ImageLoadOptions: expected object"));
    }
    let k = ctx.key("maxSize");
    let max = ctx.obj_get_f64(opts_val, k).filter(|n| n.is_finite()).map(|n| n as i64);
    Ok(max.filter(|&n| n > 0).map(|n| u32::try_from(n).unwrap_or(8192)))
}

/// Plugin `plugin`'s image from `src` (`Images.Load`): the web, the window's server, a data URL
/// or a file of the plugin's folder.
pub fn load_src(app: &App, plugin: &str, src: &str) -> u32 {
    load_src_scaled(app, plugin, src, None)
}

fn load_src_scaled(app: &App, plugin: &str, src: &str, max_size: Option<u32>) -> u32 {
    let src = src.trim();
    let lower = src.get(..8).unwrap_or(src).to_ascii_lowercase();
    let (key, source): (String, Box<dyn FnOnce() -> Option<Source>>) =
        if lower.starts_with("https://") || lower.starts_with("http://") {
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
            (
                format!("server:{}:{src}", app.server_key().unwrap_or_default()),
                Box::new(move || Some(Source::Server { server: server?, path })),
            )
        } else {
            let origin =
                app.plugins.list.iter().find(|p| *p.half.id == *plugin).map(|p| p.origin.clone());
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
    let id = app.plugins.shared.images.borrow_mut().load_scaled(plugin, key, max_size, move || {
        Some(Source::WorkspaceFile { root, path: rel })
    });
    handed(id)
}

#[cfg(target_arch = "wasm32")]
fn load_workspace_image(
    _app: &App,
    _plugin: &str,
    _path: &str,
    _max_size: Option<u32>,
) -> Option<u32> {
    None
}

/// File `path` of a plugin's folder: relative, and inside it.
fn plugin_file(origin: Origin, path: &str) -> Option<Source> {
    let inside = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(':')
        && path.split('/').all(|part| !part.is_empty() && part != "..");
    if !inside {
        return None;
    }
    match origin {
        Origin::Dir { dir, .. } => Some(Source::File(dir.join(path))),
        Origin::Embedded { files, .. } => files
            .iter()
            .find(|(name, _)| name.replace('\\', "/") == path)
            .map(|(_, text)| Source::Embedded(text)),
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
            return Ok(if fallback.len() == 1 {
                fallback.remove(0)
            } else {
                el().children(fallback)
            });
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
                Some(pixels) => out.child(draw(
                    el().key("image").w_full().h_full().transition(Transition::none()),
                    pixels,
                )),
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
        let Some((image, bytes)) =
            state.and_then(crate::plugin_host::images::shown).filter(|_| loaded)
        else {
            return Ok(out);
        };
        let file = opencode_kit::model::Attachment {
            mime: load::mime(&bytes).into(),
            name: label.unwrap_or_else(|| "image".into()),
            bytes,
            media: None,
        };
        Ok(session_view::images::opens::<App>(
            app,
            out,
            el(),
            session_view::images::Strip::new(
                format!("plugin-image-{plugin}-{id}"),
                std::sync::Arc::from([file]),
                0,
            ),
            image,
            None,
        ))
    })
    .ok_or_else(|| "ui.image draws only in a window".to_owned())?
}
