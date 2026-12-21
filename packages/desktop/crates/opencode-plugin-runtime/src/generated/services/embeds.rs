//! Typed host bindings for the `Embeds` service.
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

pub const SERVICE: &str = "Embeds";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed", "Message"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["CreateAsync"];
pub const KEY_AVAILABLE: Key = Key::new("Available");
pub const KEY_CREATE_ASYNC: Key = Key::new("CreateAsync");
pub const KEY_NAVIGATE: Key = Key::new("Navigate");
pub const KEY_RELOAD: Key = Key::new("Reload");
pub const KEY_BACK: Key = Key::new("Back");
pub const KEY_FORWARD: Key = Key::new("Forward");
pub const KEY_CLOSE: Key = Key::new("Close");
pub const KEY_STATE: Key = Key::new("State");
pub const KEY_EVAL_ASYNC: Key = Key::new("EvalAsync");
pub const KEY_INSERT_CSS: Key = Key::new("InsertCss");
pub const KEY_REMOVE_CSS: Key = Key::new("RemoveCss");
pub const KEY_POST_MESSAGE: Key = Key::new("PostMessage");
pub const KEY_CAPTURE_ASYNC: Key = Key::new("CaptureAsync");

/// Typed host implementation trait for `Embeds`.
pub trait Service: 'static {
    /// Whether the host's web embed engine is available on this build and platform.
    fn available(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Navigates embed `id` to `url` after enforcing URL policy (`https://`, loopback `http://`, `about:blank`, or `data:text/html`).
    fn navigate(&self, ctx: &mut HostCtx<'_>, id: String, url: String) -> JsResult<()>;
    /// Reloads embed `id`.
    fn reload(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<()>;
    /// Navigates embed `id` back in its own history.
    fn back(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<()>;
    /// Navigates embed `id` forward in its own history.
    fn forward(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<()>;
    /// Closes embed `id` and frees its backing web surface.
    fn close(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<()>;
    /// Current status, URL, title, loading, history and error state of embed `id`.
    fn state(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<Encoded<spec::EmbedState>>;
    /// Evaluates JavaScript inside this plugin's own embed `id` and returns the JSON-serializable result.
    fn eval_async(&self, ctx: &mut HostCtx<'_>, id: String, js: String, done: TypedCompleter<Data>) -> JsResult<()>;
    /// Injects a scoped stylesheet into this plugin's own embed `id` and returns an opaque `cssKey` for `RemoveCss` (or `null | undefined` if unavailable).
    fn insert_css(&self, ctx: &mut HostCtx<'_>, id: String, css: String) -> JsResult<Option<String>>;
    /// Removes a previously injected stylesheet identified by `cssKey` from embed `id`.
    fn remove_css(&self, ctx: &mut HostCtx<'_>, id: String, css_key: String) -> JsResult<()>;
    /// Dispatches a JSON-serializable message into this plugin's own embed `id` as an `opencode:message` CustomEvent.
    fn post_message(&self, ctx: &mut HostCtx<'_>, id: String, payload: Val) -> JsResult<bool>;
    /// Captures a screenshot of this plugin's own embed `id` into the plugin's `Images` store and returns its `ImageId`, or `null | undefined` if unavailable.
    fn capture_async(&self, ctx: &mut HostCtx<'_>, id: String, done: TypedCompleter<Option<spec::ImageId>>) -> JsResult<()>;
}

/// Registers the contract-bound `Embeds` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "CreateAsync".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_AVAILABLE.as_str(), move |ctx, _args| {
        Ok(svc_0.available(ctx)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_NAVIGATE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_1.navigate(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_RELOAD.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.reload(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_BACK.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.back(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_FORWARD.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_4.forward(ctx, p0)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLOSE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_5.close(ctx, p0)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_STATE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_6.state(ctx, p0)?.into_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_EVAL_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        svc_7.eval_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_INSERT_CSS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_8.insert_css(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_9 = Rc::clone(&svc);
    method(ctx, obj, KEY_REMOVE_CSS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_9.remove_css(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_10 = Rc::clone(&svc);
    method(ctx, obj, KEY_POST_MESSAGE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_val(args, 1);
        Ok(svc_10.post_message(ctx, p0, p1)?.encode_val(ctx))
    });
    async_method(ctx, obj, KEY_CAPTURE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        svc.capture_async(ctx, p0, TypedCompleter::new(done))
    })?;
    Ok(())
}
