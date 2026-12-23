//! Typed host bindings for the `Plugins` service.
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

pub const SERVICE: &str = "Plugins";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_LIST_ASYNC: Key = Key::new("ListAsync");
pub const KEY_CHECK_UPDATES_ASYNC: Key = Key::new("CheckUpdatesAsync");
pub const KEY_UPDATE_ASYNC: Key = Key::new("UpdateAsync");

/// Typed host implementation trait for `Plugins`.
pub trait Service: 'static {
    /// Lists plugins loaded by the active server (optionally scoped to `dir`). Returns an empty list if unsupported, offline, or failed.
    fn list_async(&self, ctx: &mut HostCtx<'_>, dir: Option<String>, done: TypedCompleter<Vec<spec::ServerPluginInfo>>) -> JsResult<()>;
    /// Checks one or all package plugins for available updates. Returns an empty list if unsupported, offline, or failed.
    fn check_updates_async(&self, ctx: &mut HostCtx<'_>, target: Option<String>, done: TypedCompleter<Vec<spec::ServerPluginInfo>>) -> JsResult<()>;
    /// Installs updates for the given package targets and reloads affected locations. Returns false when `targets` is empty, unsupported, offline, or failed.
    fn update_async(&self, ctx: &mut HostCtx<'_>, targets: Vec<String>, done: TypedCompleter<bool>) -> JsResult<()>;
}

/// Registers all `Plugins` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_LIST_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        svc_0.list_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_1 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_CHECK_UPDATES_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        svc_1.check_updates_async(ctx, p0, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_UPDATE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str_vec(ctx, args, 0)?;
        svc.update_async(ctx, p0, TypedCompleter::new(done))
    })?;
    Ok(())
}
