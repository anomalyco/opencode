//! Typed host bindings for the `Browser` service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,
    arg_opt_record, arg_opt_record_with_raw, arg_opt_val, arg_record_with_raw,
    check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,
    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,
    arg_val, async_method, method,
};

pub const SERVICE: &str = "Browser";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed", "Picked"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["OpenAsync", "Tabs", "Get", "List", "Active", "Selected", "Focused", "Engine"];
pub const KEY_OPEN_ASYNC: Key = Key::new("OpenAsync");
pub const KEY_TABS: Key = Key::new("Tabs");
pub const KEY_GET: Key = Key::new("Get");
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_ACTIVE: Key = Key::new("Active");
pub const KEY_SELECTED: Key = Key::new("Selected");
pub const KEY_FOCUSED: Key = Key::new("Focused");
pub const KEY_AVAILABLE: Key = Key::new("Available");
pub const KEY_ENGINE: Key = Key::new("Engine");
pub const KEY_NORMALIZE_URL: Key = Key::new("NormalizeUrl");
pub const KEY_PREPARE: Key = Key::new("Prepare");

/// Typed host implementation trait for `Browser`.
pub trait Service: 'static {
    /// Pages can open here: this build has a browser engine for its platform.
    fn available(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Normalizes a URL for `sessionId`'s URL policy (adding `http://` or `https://` when omitted), or raises the agent refusal message when the URL is not supported.
    fn normalize_url(&self, ctx: &mut HostCtx<'_>, url: String, session_id: Option<String>) -> JsResult<Encoded<String>>;
    /// A page is likely to open within `seconds` (5 by default, at most 60): the pointer is on a launcher for one, or an agent that uses the browser starts a turn. The engine's process starts now, so the page doesn't wait for it, and stops again once `seconds` pass with no page opened; a later call's `seconds` replace the earlier's. Does nothing while a page is open or the engine runs, and never downloads it: call it on a sign of intent, not at launch or on a timer.
    fn prepare(&self, ctx: &mut HostCtx<'_>, seconds: Option<f64>) -> JsResult<()>;
}

/// Registers the contract-bound `Browser` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "OpenAsync", "Tabs", "Get", "List", "Active", "Selected", "Focused", "Engine".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_AVAILABLE.as_str(), move |ctx, _args| {
        Ok(svc_0.available(ctx)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_NORMALIZE_URL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_1.normalize_url(ctx, p0, p1)?.into_val(ctx))
    });
    method(ctx, obj, KEY_PREPARE.as_str(), move |ctx, args| {
        let p0 = arg_opt_f64(args, 0)?;
        Ok(svc.prepare(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
