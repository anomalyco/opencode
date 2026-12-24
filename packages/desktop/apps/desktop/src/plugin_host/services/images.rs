//! `Images` and `ui.image`: images a plugin loads from a source or hands over, held by the
//! window's store (`plugin_host::images`), which reads and decodes them off the UI thread and
//! steps each one's load machine in the host's poll. A render only reads where one stands
//! (`Dep::Image`), so a surface at rest enters no VM; as an image lands or fails, the surfaces
//! that drew it run again.

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, services::images as binding};
use opencode_plugin_spec as spec;
use rune::{El, SurfaceFit, Transition, el};
use rune_psychoscript::NodeArgs;

use super::{HostCtx, JsError, JsResult, Val, spec_half, with_app};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::images::load::{self, Load, Source};
use crate::plugin_host::sources::Origin;
use crate::plugin_host::vm::Vmx;

struct ImagesHost {
    vmx: Rc<Vmx>,
}

impl binding::Service for ImagesHost {
    fn load(
        &self,
        _ctx: &mut HostCtx<'_>,
        src: String,
        opts: Option<spec::ImageLoadOptions>,
    ) -> JsResult<spec::ImageId> {
        let origin = self.vmx.half.server.as_deref();
        let trimmed = src.trim();
        let is_web_or_data = starts_with_ignore_ascii_case(trimmed, "https://")
            || starts_with_ignore_ascii_case(trimmed, "http://")
            || starts_with_ignore_ascii_case(trimmed, "data:");
        if trimmed.starts_with('/')
            || (!is_web_or_data && self.vmx.half.kind == crate::plugin_host::plugin::Kind::App)
        {
            super::require_active_server(origin, "Images.Load")?;
        }
        let max_size = max_size_from_opts(opts);
        with_app("Images.Load", |app| {
            Ok(spec::ImageId(load_src_scoped(app, &self.vmx.half.id, origin, &src, max_size)))
        })
    }

    fn load_workspace(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        opts: Option<spec::ImageLoadOptions>,
    ) -> JsResult<Option<spec::ImageId>> {
        super::require_active_server(self.vmx.half.server.as_deref(), "Images.LoadWorkspace")?;
        let max_size = max_size_from_opts(opts);
        with_app("Images.LoadWorkspace", |app| {
            Ok(load_workspace_image(app, &self.vmx.half.id, &path, max_size).map(spec::ImageId))
        })
    }

    fn state(
        &self,
        _ctx: &mut HostCtx<'_>,
        image: spec::ImageId,
    ) -> JsResult<Encoded<spec::ImageState>> {
        let plugin = &self.vmx.half.id;
        cx::read(Dep::Image(plugin.clone(), image.0));
        with_app("Images.State", |app| {
            let mut images = app.plugins.shared.images.borrow_mut();
            let state = match images.get(plugin, image.0) {
                Some(Load::Loaded { size: [w, h], .. } | Load::Surface { size: [w, h], .. }) => {
                    spec::ImageState {
                        status: spec::ImageStatus::Loaded,
                        width: Some(f64::from(*w)),
                        height: Some(f64::from(*h)),
                        error: None,
                    }
                }
                Some(Load::Failed(why)) => spec::ImageState {
                    status: spec::ImageStatus::Failed,
                    width: None,
                    height: None,
                    error: Some(why.clone()),
                },
                Some(Load::Decoding { size: Some([w, h]), .. } | Load::Dehydrated { size: [w, h], .. }) => {
                    spec::ImageState {
                        status: spec::ImageStatus::Loading,
                        width: Some(f64::from(*w)),
                        height: Some(f64::from(*h)),
                        error: None,
                    }
                }
                Some(Load::Fetching | Load::Decoding { size: None, .. }) => spec::ImageState {
                    status: spec::ImageStatus::Loading,
                    width: None,
                    height: None,
                    error: None,
                },
                None => spec::ImageState {
                    status: spec::ImageStatus::Failed,
                    width: None,
                    height: None,
                    error: Some("no such image".to_owned()),
                },
            };
            Ok(state.into())
        })
    }

    fn video_failed(&self, _ctx: &mut HostCtx<'_>, src: String) -> JsResult<bool> {
        let plugin = &self.vmx.half.id;
        cx::read(Dep::Video(plugin.clone(), src.clone()));
        with_app("Images.VideoFailed", |app| {
            Ok(app.plugins.shared.videos.borrow().inline_failed(plugin, &src))
        })
    }

    fn from_encoded(
        &self,
        _ctx: &mut HostCtx<'_>,
        data: Vec<u8>,
    ) -> JsResult<Option<spec::ImageId>> {
        with_app("Images.FromEncoded", |app| {
            let id = handed(
                app.plugins.shared.images.borrow_mut().add(&self.vmx.half.id, &data, 0, 0),
            );
            Ok(id.map(spec::ImageId))
        })
    }

    fn from_svg(&self, _ctx: &mut HostCtx<'_>, svg: String) -> JsResult<Option<spec::ImageId>> {
        let vm_id = Some(self.vmx.vm.get());
        with_app("Images.FromSvg", |app| {
            let id = handed(
                app.plugins
                    .shared
                    .images
                    .borrow_mut()
                    .add_svg_with_vm(&self.vmx.half.id, vm_id, &svg),
            );
            #[cfg(not(target_arch = "wasm32"))]
            if crate::headless()
                && !crate::realtime()
                && let Some(raw_id) = id
            {
                let pending = app.plugins.shared.images.borrow().pending_decode(raw_id);
                if let Some(img) = pending {
                    wait_for_decodes(&[img]);
                }
                app.plugins.shared.images.borrow_mut().settle_decoded(raw_id);
            }
            Ok(id.map(spec::ImageId))
        })
    }

    fn from_rgba(
        &self,
        _ctx: &mut HostCtx<'_>,
        pixels: Vec<u8>,
        width: f64,
        height: f64,
    ) -> JsResult<Option<spec::ImageId>> {
        let width = non_neg_u32_f64(width, 2)?;
        let height = non_neg_u32_f64(height, 3)?;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        with_app("Images.FromRgba", |app| {
            let id = handed(
                app.plugins.shared.images.borrow_mut().add(&self.vmx.half.id, &pixels, width, height),
            );
            Ok(id.map(spec::ImageId))
        })
    }

    fn create_surface(
        &self,
        _ctx: &mut HostCtx<'_>,
        width: i64,
        height: i64,
    ) -> JsResult<Option<spec::ImageId>> {
        let width = non_neg_u32_i64(width, 1)?;
        let height = non_neg_u32_i64(height, 2)?;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let vm_id = Some(self.vmx.vm.get());
        with_app("Images.CreateSurface", |app| {
            let id = handed(app.plugins.shared.images.borrow_mut().create_surface(
                &self.vmx.half.id,
                vm_id,
                width,
                height,
            ));
            Ok(id.map(spec::ImageId))
        })
    }

    fn update_rgba(
        &self,
        _ctx: &mut HostCtx<'_>,
        image: spec::ImageId,
        pixels: Vec<u8>,
        width: i64,
        height: i64,
    ) -> JsResult<bool> {
        let width = non_neg_u32_i64(width, 3)?;
        let height = non_neg_u32_i64(height, 4)?;
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let vm_id = Some(self.vmx.vm.get());
        with_app("Images.UpdateRgba", |app| {
            Ok(app.plugins.shared.images.borrow_mut().update_rgba(
                &self.vmx.half.id,
                vm_id,
                image.0,
                pixels,
                width,
                height,
            ))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn update_rgba_rect(
        &self,
        _ctx: &mut HostCtx<'_>,
        image: spec::ImageId,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
        bytes: Vec<u8>,
    ) -> JsResult<bool> {
        let x = non_neg_u32_i64(x, 2)?;
        let y = non_neg_u32_i64(y, 3)?;
        let width = non_neg_u32_i64(width, 4)?;
        let height = non_neg_u32_i64(height, 5)?;
        with_app("Images.UpdateRgbaRect", |app| {
            Ok(app.plugins.shared.images.borrow_mut().update_rgba_rect(
                &self.vmx.half.id,
                image.0,
                x,
                y,
                width,
                height,
                &bytes,
            ))
        })
    }

    fn update_encoded_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        image: spec::ImageId,
        bytes: Vec<u8>,
        done: opencode_plugin_runtime::bindings::TypedCompleter<bool>,
    ) -> JsResult<()> {
        let vm_id = Some(self.vmx.vm.get());
        with_app("Images.UpdateEncodedAsync", |app| {
            app.plugins.shared.images.borrow_mut().update_encoded_async(
                &self.vmx.half.id,
                vm_id,
                image.0,
                bytes,
                done.into_raw(),
            );
            Ok(())
        })
    }

    fn release(&self, _ctx: &mut HostCtx<'_>, image: spec::ImageId) -> JsResult<()> {
        with_app("Images.Release", |app| {
            app.plugins.shared.images.borrow_mut().remove(&self.vmx.half.id, image.0);
            Ok(())
        })
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(ImagesHost { vmx: vmx.clone() }))
}

/// An id the store handed back, None when it refused (0).
fn handed(id: u32) -> Option<u32> {
    (id != 0).then_some(id)
}

fn non_neg_u32_f64(n: f64, arg: usize) -> JsResult<u32> {
    if !n.is_finite() || n < 0.0 {
        return Err(JsError::type_error(format!("argument {arg} must be a non-negative integer")));
    }
    Ok(n as u64 as u32)
}

fn non_neg_u32_i64(n: i64, arg: usize) -> JsResult<u32> {
    if n < 0 {
        return Err(JsError::type_error(format!("argument {arg} must be a non-negative integer")));
    }
    Ok(n as u64 as u32)
}

/// Waits up to 2,500 ms for `images` to finish decoding during non-realtime headless snapshots.
///
/// Pinned `rune::Image::wait` takes no timeout and exposes no readiness callback, so this uses
/// synchronous bounded exponential backoff (`1..=50 ms`, at most 55 sleeps over 2,500 ms) instead
/// of spawning an untimed worker that would stay detached on a stalled decode.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn wait_for_decodes(images: &[rune::Image]) {
    const TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2500);
    const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(50);
    if images.is_empty() || images.iter().all(rune::Image::is_ready) {
        return;
    }
    let deadline = rune::time::now() + TIMEOUT;
    let mut delay = std::time::Duration::from_millis(1);
    while !images.iter().all(rune::Image::is_ready) {
        let remaining = deadline.saturating_duration_since(rune::time::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(delay.min(remaining));
        delay = (delay * 2).min(MAX_BACKOFF);
    }
}

fn max_size_from_opts(opts: Option<spec::ImageLoadOptions>) -> Option<u32> {
    opts.and_then(|o| o.max_size)
        .filter(|&n| n > 0)
        .map(|n| u32::try_from(n).unwrap_or(8192))
}

/// Plugin `plugin`'s image from `src` (`Images.Load`): the web, the window's server, a data URL
/// or a file of the plugin's folder.
pub fn load_src(app: &App, plugin: &str, src: &str) -> u32 {
    load_src_scoped(app, plugin, super::window_plugin_origin(app, plugin), src, None)
}

/// ASCII case-insensitive prefix test on bytes (same result as lowercasing `s` first).
#[inline]
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn load_src_scoped(app: &App, plugin: &str, origin: Option<&str>, src: &str, max_size: Option<u32>) -> u32 {
    let src = src.trim();
    // Scheme checks compare ASCII bytes in place: no lowercased prefix `String` per render.
    let (key, source): (String, Box<dyn FnOnce() -> Option<Source>>) =
        if starts_with_ignore_ascii_case(src, "https://") || starts_with_ignore_ascii_case(src, "http://") {
            let url = src.to_owned();
            (format!("web:{src}"), Box::new(move || Some(Source::Web(url))))
        } else if starts_with_ignore_ascii_case(src, "data:") {
            use rune_sha::Sha256;
            let url = src.to_owned();
            let digest = rune_sha::hex_lower(&Sha256::digest(src.as_bytes()));
            (format!("data:{digest}"), Box::new(move || Some(Source::Data(url))))
        } else if src.starts_with('/') && !src.starts_with("//") {
            if !super::origin_matches_app(origin, app) {
                (format!("denied:server:{src}"), Box::new(|| None))
            } else {
                let server = match &*app.source {
                    crate::Source::Live { server, .. } => Some(server.clone()),
                    _ => None,
                };
                let path = src.to_owned();
                (
                    format!("server:{}:{src}", app.server_key().unwrap_or_default()),
                    Box::new(move || Some(Source::Server { server: server?, path })),
                )
            }
        } else {
            let pkg_origin = app
                .plugins
                .list
                .iter()
                .find(|p| *p.half.id == *plugin && p.half.server.as_deref() == origin)
                .map(|p| p.origin.clone());
            let path = src.replace('\\', "/");
            let key = match (origin, pkg_origin.is_some()) {
                (Some(_), false) => format!("denied:file:{path}"),
                (Some(orig), true) => format!("file:{orig}:{path}"),
                (None, _) => format!("file:{path}"),
            };
            (key, Box::new(move || plugin_file(pkg_origin?, &path)))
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
    // One exact-size buffer: `ws:{root}:{path}` with `\` normalized to `/` in place (same byte
    // length), instead of a `replace` string plus a `format!` string.
    let mut key = String::with_capacity(4 + root.len() + trimmed.len());
    key.push_str("ws:");
    key.push_str(&root);
    key.push(':');
    key.extend(trimmed.chars().map(|c| if c == '\\' { '/' } else { c }));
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
        let mut images = app.plugins.shared.images.borrow_mut();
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
        let in_dialog = crate::plugin_host::ui::tooltip::with_current_surface(|surface| {
            surface.starts_with("dialog:")
        });
        let strip = session_view::images::Strip::new(
            format!("plugin-image-{plugin}-{id}"),
            std::sync::Arc::from([file]),
            0,
        )
        .in_dialog(in_dialog);
        Ok(session_view::images::opens::<App>(app, out, el(), strip, image, None))
    })
    .ok_or_else(|| "ui.image draws only in a window".to_owned())?
}
