//! Typed host bindings for the `Server` service.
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

pub const SERVICE: &str = "Server";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["Connected"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["RequestAsync", "Resource"];
pub const KEY_REQUEST_ASYNC: Key = Key::new("RequestAsync");
pub const KEY_RESOURCE: Key = Key::new("Resource");
pub const KEY_INVALIDATE: Key = Key::new("Invalidate");
pub const KEY_ON_EVENT: Key = Key::new("OnEvent");
pub const KEY_ENCODE_URI: Key = Key::new("EncodeUri");
pub const KEY_VERSION: Key = Key::new("Version");
pub const KEY_IS_LOCAL: Key = Key::new("IsLocal");
pub const KEY_IS_LIVE: Key = Key::new("IsLive");
pub const KEY_CAN_WRITE: Key = Key::new("CanWrite");
pub const KEY_PAIR_ASYNC: Key = Key::new("PairAsync");
pub const KEY_RPC_ASYNC: Key = Key::new("RpcAsync");

/// Typed host implementation trait for `Server`.
pub trait Service: 'static {
    /// Drops this plugin's cached reads whose path starts with `prefix`.
    fn invalidate(&self, ctx: &mut HostCtx<'_>, prefix: String) -> JsResult<()>;
    /// A signal for server events whose type starts with `prefix`. Fires for the window's active server by default; since 1.14, pass `options.server` for a specific connected server or `*` for all connected servers.
    fn on_event(&self, ctx: &mut HostCtx<'_>, prefix: String, options: Option<spec::ServerEventOptions>) -> JsResult<HostHandle<spec::Signal>>;
    /// Percent-encodes text for a path or query.
    fn encode_uri(&self, ctx: &mut HostCtx<'_>, text: String) -> JsResult<Encoded<String>>;
    /// The version it reported.
    fn version(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// It runs on this machine.
    fn is_local(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// The window works with a live server rather than an offline fixture.
    fn is_live(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// The app may change things on it.
    fn can_write(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Requests a short-lived device pairing code from the server (`POST /api/pair`). Returns `null | undefined` on failure.
    fn pair_async(&self, ctx: &mut HostCtx<'_>, options: Option<spec::ServerRequestOptions>, done: TypedCompleter<Option<spec::PairingCode>>) -> JsResult<()>;
    /// Calls a server plugin RPC method (`POST /api/rpc/<rpcId>/<method>`). Also satisfied by `server-write`.
    fn rpc_async(&self, ctx: &mut HostCtx<'_>, rpc_id: String, method: String, input: Option<Val>, options: Option<spec::ServerRequestOptions>, done: TypedCompleter<spec::ServerResponse>) -> JsResult<()>;
}

/// Registers the contract-bound `Server` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "RequestAsync", "Resource".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_INVALIDATE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_0.invalidate(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_ON_EVENT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::ServerEventOptions>(ctx, args, 1, "ServerEventOptions")?;
        Ok(svc_1.on_event(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_ENCODE_URI.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.encode_uri(ctx, p0)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_VERSION.as_str(), move |ctx, _args| {
        Ok(svc_3.version(ctx)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_IS_LOCAL.as_str(), move |ctx, _args| {
        Ok(svc_4.is_local(ctx)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_IS_LIVE.as_str(), move |ctx, _args| {
        Ok(svc_5.is_live(ctx)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_CAN_WRITE.as_str(), move |ctx, _args| {
        Ok(svc_6.can_write(ctx)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_PAIR_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_record::<spec::ServerRequestOptions>(ctx, args, 0, "ServerRequestOptions")?;
        svc_7.pair_async(ctx, p0, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_RPC_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_opt_val(args, 2);
        let p3 = arg_opt_record::<spec::ServerRequestOptions>(ctx, args, 3, "ServerRequestOptions")?;
        svc.rpc_async(ctx, p0, p1, p2, p3, TypedCompleter::new(done))
    })?;
    Ok(())
}
