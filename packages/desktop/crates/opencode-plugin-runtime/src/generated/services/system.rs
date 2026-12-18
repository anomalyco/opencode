//! Typed host bindings for the `System` service.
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

pub const SERVICE: &str = "System";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_COPY_TEXT: Key = Key::new("CopyText");
pub const KEY_CLIPBOARD_IMAGE_ASYNC: Key = Key::new("ClipboardImageAsync");
pub const HALVES_CLIPBOARD_IMAGE_ASYNC: &[spec::Half] = &[spec::Half::Window];
pub const KEY_CLIPBOARD_TEXT_ASYNC: Key = Key::new("ClipboardTextAsync");
pub const HALVES_CLIPBOARD_TEXT_ASYNC: &[spec::Half] = &[spec::Half::Window];
pub const KEY_OPEN_EXTERNAL: Key = Key::new("OpenExternal");
pub const KEY_REVEAL: Key = Key::new("Reveal");
pub const KEY_NOW: Key = Key::new("Now");
pub const KEY_UTC_OFFSET: Key = Key::new("UtcOffset");
pub const KEY_FREE_PORT: Key = Key::new("FreePort");
pub const KEY_RANDOM_ID: Key = Key::new("RandomId");
pub const KEY_OPEN_PATH: Key = Key::new("OpenPath");

/// Typed host implementation trait for `System`.
pub trait Service: 'static {
    /// Puts text on the clipboard.
    fn copy_text(&self, ctx: &mut HostCtx<'_>, text: String) -> JsResult<()>;
    /// Reads an image from the system clipboard into this plugin's `Images` store, returning its handle and pixel dimensions, or `null | undefined` when the clipboard has no image. Window half only.
    fn clipboard_image_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Data>) -> JsResult<()>;
    /// Reads plain text from the system clipboard (capped at 4 MiB), or `null | undefined` when empty. Window half only.
    fn clipboard_text_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Option<String>>) -> JsResult<()>;
    /// Opens a URL in the system's browser.
    fn open_external(&self, ctx: &mut HostCtx<'_>, url: String) -> JsResult<()>;
    /// Shows a path in the system's file manager.
    fn reveal(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<()>;
    /// The wall clock in milliseconds since the Unix epoch.
    fn now(&self, ctx: &mut HostCtx<'_>) -> JsResult<f64>;
    /// The local time zone's offset from UTC in seconds, at that time.
    fn utc_offset(&self, ctx: &mut HostCtx<'_>, ms: f64) -> JsResult<f64>;
    /// A TCP port nothing listens on now on the loopback address, for a server or tunnel a plugin starts. `null | undefined` when the system has none.
    fn free_port(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<f64>>;
    /// A random version 4 UUID from the system's secure source, for passwords and tokens.
    fn random_id(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
    /// Opens a file or folder confined to the active workspace, this plugin's data dir, or this plugin's temp dir using the OS default application.
    fn open_path(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<bool>;
}

/// Registers all `System` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_COPY_TEXT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_0.copy_text(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_CLIPBOARD_IMAGE_ASYNC.as_str(), move |ctx, _args, done| {
        check_method_half(SERVICE, KEY_CLIPBOARD_IMAGE_ASYNC.as_str(), HALVES, HALVES_CLIPBOARD_IMAGE_ASYNC, half)?;
        svc_1.clipboard_image_async(ctx, TypedCompleter::new(done))
    })?;
    let svc_2 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_CLIPBOARD_TEXT_ASYNC.as_str(), move |ctx, _args, done| {
        check_method_half(SERVICE, KEY_CLIPBOARD_TEXT_ASYNC.as_str(), HALVES, HALVES_CLIPBOARD_TEXT_ASYNC, half)?;
        svc_2.clipboard_text_async(ctx, TypedCompleter::new(done))
    })?;
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_EXTERNAL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.open_external(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_REVEAL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_4.reveal(ctx, p0)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_NOW.as_str(), move |ctx, _args| {
        Ok(svc_5.now(ctx)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_UTC_OFFSET.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_6.utc_offset(ctx, p0)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_FREE_PORT.as_str(), move |ctx, _args| {
        Ok(svc_7.free_port(ctx)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_RANDOM_ID.as_str(), move |ctx, _args| {
        Ok(svc_8.random_id(ctx)?.into_val(ctx))
    });
    method(ctx, obj, KEY_OPEN_PATH.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc.open_path(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
