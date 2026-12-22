//! Typed host bindings for the `Servers` service.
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

pub const SERVICE: &str = "Servers";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["Changed"];
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_CURRENT: Key = Key::new("Current");
pub const KEY_HEALTH: Key = Key::new("Health");
pub const KEY_CONNECT: Key = Key::new("Connect");
pub const KEY_ENDPOINT: Key = Key::new("Endpoint");

/// Typed host implementation trait for `Servers`.
pub trait Service: 'static {
    /// Every listed server.
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::ServerInfo>>>;
    /// The key of the server this window works with now.
    fn current(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// A server's latest health check.
    fn health(&self, ctx: &mut HostCtx<'_>, key: String) -> JsResult<Encoded<Option<spec::ServerHealth>>>;
    /// Shows a listed server on Home. Every listed server stays connected, so nothing switches and no tab closes.
    fn connect(&self, ctx: &mut HostCtx<'_>, key: String) -> JsResult<()>;
    /// Returns a server's base URL and `sameMachine` flag (defaults to the window's active server, or `local` in the app half). Never exposes credentials.
    fn endpoint(&self, ctx: &mut HostCtx<'_>, key: Option<String>) -> JsResult<Encoded<Option<spec::ServerEndpointInfo>>>;
}

/// Registers all `Servers` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, _args| {
        Ok(svc_0.list(ctx)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_CURRENT.as_str(), move |ctx, _args| {
        Ok(svc_1.current(ctx)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_HEALTH.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.health(ctx, p0)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_CONNECT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.connect(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_ENDPOINT.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc.endpoint(ctx, p0)?.into_val(ctx))
    });
    Ok(())
}
