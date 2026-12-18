//! Typed host bindings for the `Images` service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    Bytes, EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,
    arg_opt_record, arg_opt_record_with_raw, arg_opt_str_vec, arg_opt_val, arg_record_vec,
    arg_record_with_raw, arg_rest_vals, check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,
    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,
    arg_val, async_method, method,
};

pub const SERVICE: &str = "Images";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
pub const KEY_LOAD: Key = Key::new("Load");
pub const KEY_LOAD_WORKSPACE: Key = Key::new("LoadWorkspace");
pub const KEY_STATE: Key = Key::new("State");
pub const KEY_VIDEO_FAILED: Key = Key::new("VideoFailed");
pub const KEY_FROM_ENCODED: Key = Key::new("FromEncoded");
pub const KEY_FROM_SVG: Key = Key::new("FromSvg");
pub const KEY_FROM_RGBA: Key = Key::new("FromRgba");
pub const KEY_CREATE_SURFACE: Key = Key::new("CreateSurface");
pub const KEY_UPDATE_RGBA: Key = Key::new("UpdateRgba");
pub const KEY_UPDATE_RGBA_RECT: Key = Key::new("UpdateRgbaRect");
pub const KEY_UPDATE_ENCODED_ASYNC: Key = Key::new("UpdateEncodedAsync");
pub const KEY_RELEASE: Key = Key::new("Release");

/// Typed host implementation trait for `Images`.
pub trait Service: 'static {
    /// The image at `src`, loading off the UI thread: an `https:` or `http:` URL, fetched as a browser loads an image (no credentials, 15 s, at most 8 MB); a path from `/`, read from the window's server with its sign-in (`/api/...`); a `data:` URL; or a file of the plugin's own folder by its relative path (`icons/logo.svg`). The same source is the same image, and its state is shared: one that failed fails again at once. `Images.State` says where it stands. Since 1.15, pass `opts.maxSize` to downscale large raster images off the UI thread.
    fn load(&self, ctx: &mut HostCtx<'_>, src: String, opts: Option<spec::ImageLoadOptions>) -> JsResult<spec::ImageId>;
    /// Loads a local image file strictly confined within the active workspace directly off disk (optionally downscaled via `opts.maxSize`), or `null | undefined` if unavailable.
    fn load_workspace(&self, ctx: &mut HostCtx<'_>, path: String, opts: Option<spec::ImageLoadOptions>) -> JsResult<Option<spec::ImageId>>;
    /// Where the image stands. Read in a render, it redraws as the image lands or fails.
    fn state(&self, ctx: &mut HostCtx<'_>, image: spec::ImageId) -> JsResult<Encoded<spec::ImageState>>;
    /// Whether the `ui.video` playing `src` can't play: its box then shows what's behind it. Read in a render, it redraws when the clip fails; a render memoized with `view.Memo` should put it in the memo's version, as with `Images.State`.
    fn video_failed(&self, ctx: &mut HostCtx<'_>, src: String) -> JsResult<bool>;
    /// A PNG, JPEG, GIF or WebP image, decoded off the UI thread. `null | undefined` when refused.
    #[allow(clippy::wrong_self_convention)]
    fn from_encoded(&self, ctx: &mut HostCtx<'_>, data: Vec<u8>) -> JsResult<Option<spec::ImageId>>;
    /// An SVG image.
    #[allow(clippy::wrong_self_convention)]
    fn from_svg(&self, ctx: &mut HostCtx<'_>, svg: String) -> JsResult<Option<spec::ImageId>>;
    /// Straight-alpha RGBA8 pixels.
    #[allow(clippy::wrong_self_convention)]
    fn from_rgba(&self, ctx: &mut HostCtx<'_>, pixels: Vec<u8>, width: f64, height: f64) -> JsResult<Option<spec::ImageId>>;
    /// Allocates an updatable RGBA8 GPU frame surface for live streaming (`Images.UpdateRgba`). `null | undefined` when refused.
    fn create_surface(&self, ctx: &mut HostCtx<'_>, width: i64, height: i64) -> JsResult<Option<spec::ImageId>>;
    /// Updates an existing RGBA image or surface in place without allocating a new ID, uploading the new frame on the next tick. Returns true on success.
    fn update_rgba(&self, ctx: &mut HostCtx<'_>, image: spec::ImageId, pixels: Vec<u8>, width: i64, height: i64) -> JsResult<bool>;
    /// Patches a sub-rectangle `[x, y, width, height]` of RGBA8 bytes into an existing surface by copying and resubmitting the updated full frame (not a partial GPU upload). Returns `false` without mutating the surface when bounds overflow or existing pixel readback is unavailable.
    fn update_rgba_rect(&self, ctx: &mut HostCtx<'_>, image: spec::ImageId, x: i64, y: i64, width: i64, height: i64, bytes: Vec<u8>) -> JsResult<bool>;
    /// Decodes encoded PNG/JPEG/WebP/GIF image bytes off the UI thread and uploads the RGBA8 frame into existing surface `image`.
    fn update_encoded_async(&self, ctx: &mut HostCtx<'_>, image: spec::ImageId, bytes: Vec<u8>, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Frees an image once nothing draws it.
    fn release(&self, ctx: &mut HostCtx<'_>, image: spec::ImageId) -> JsResult<()>;
}

/// Registers all `Images` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOAD.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::image_load_options::decode_fields(ctx, v)).transpose()?;
        Ok(svc_0.load(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOAD_WORKSPACE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::image_load_options::decode_fields(ctx, v)).transpose()?;
        Ok(svc_1.load_workspace(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_STATE.as_str(), move |ctx, args| {
        let p0 = spec::ImageId(arg_u64(args, 0)? as u32);
        Ok(svc_2.state(ctx, p0)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_VIDEO_FAILED.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.video_failed(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_FROM_ENCODED.as_str(), move |ctx, args| {
        let p0 = arg_bytes(ctx, args, 0)?;
        Ok(svc_4.from_encoded(ctx, p0)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_FROM_SVG.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_5.from_svg(ctx, p0)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_FROM_RGBA.as_str(), move |ctx, args| {
        let p0 = arg_bytes(ctx, args, 0)?;
        let p1 = arg_f64(args, 1)?;
        let p2 = arg_f64(args, 2)?;
        Ok(svc_6.from_rgba(ctx, p0, p1, p2)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_CREATE_SURFACE.as_str(), move |ctx, args| {
        let p0 = arg_i64(args, 0)?;
        let p1 = arg_i64(args, 1)?;
        Ok(svc_7.create_surface(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_UPDATE_RGBA.as_str(), move |ctx, args| {
        let p0 = spec::ImageId(arg_u64(args, 0)? as u32);
        let p1 = arg_bytes(ctx, args, 1)?;
        let p2 = arg_i64(args, 2)?;
        let p3 = arg_i64(args, 3)?;
        Ok(svc_8.update_rgba(ctx, p0, p1, p2, p3)?.encode_val(ctx))
    });
    let svc_9 = Rc::clone(&svc);
    method(ctx, obj, KEY_UPDATE_RGBA_RECT.as_str(), move |ctx, args| {
        let p0 = spec::ImageId(arg_u64(args, 0)? as u32);
        let p1 = arg_i64(args, 1)?;
        let p2 = arg_i64(args, 2)?;
        let p3 = arg_i64(args, 3)?;
        let p4 = arg_i64(args, 4)?;
        let p5 = arg_bytes(ctx, args, 5)?;
        Ok(svc_9.update_rgba_rect(ctx, p0, p1, p2, p3, p4, p5)?.encode_val(ctx))
    });
    let svc_10 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_UPDATE_ENCODED_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = spec::ImageId(arg_u64(args, 0)? as u32);
        let p1 = arg_bytes(ctx, args, 1)?;
        svc_10.update_encoded_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    method(ctx, obj, KEY_RELEASE.as_str(), move |ctx, args| {
        let p0 = spec::ImageId(arg_u64(args, 0)? as u32);
        Ok(svc.release(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
