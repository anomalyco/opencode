//! Typed host bindings for the `Secrets` service.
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

pub const SERVICE: &str = "Secrets";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_AVAILABLE: Key = Key::new("Available");
pub const KEY_GET_ASYNC: Key = Key::new("GetAsync");
pub const KEY_SET_ASYNC: Key = Key::new("SetAsync");
pub const KEY_DELETE_ASYNC: Key = Key::new("DeleteAsync");

/// Typed host implementation trait for `Secrets`.
pub trait Service: 'static {
    /// True when an OS keyring backend is available on this platform.
    fn available(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Reads a secret stored under `key` (`[A-Za-z0-9._-]`, 1..128 bytes) in this plugin's namespace (`opencode.plugin.<id>`), or `null | undefined` when absent or unavailable.
    fn get_async(&self, ctx: &mut HostCtx<'_>, key: String, done: TypedCompleter<Option<String>>) -> JsResult<()>;
    /// Stores a secret (up to 2560 bytes) under `key` (`[A-Za-z0-9._-]`, 1..128 bytes) in this plugin's namespace. Returns false if unavailable, oversized, or refused.
    fn set_async(&self, ctx: &mut HostCtx<'_>, key: String, value: String, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Deletes a secret stored under `key` in this plugin's namespace. Returns false if absent or unavailable.
    fn delete_async(&self, ctx: &mut HostCtx<'_>, key: String, done: TypedCompleter<bool>) -> JsResult<()>;
}

/// Registers all `Secrets` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_AVAILABLE.as_str(), move |ctx, _args| {
        Ok(svc_0.available(ctx)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_GET_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        svc_1.get_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_2 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_SET_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        svc_2.set_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_DELETE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        svc.delete_async(ctx, p0, TypedCompleter::new(done))
    })?;
    Ok(())
}
