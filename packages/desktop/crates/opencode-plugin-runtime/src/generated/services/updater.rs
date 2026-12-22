//! Typed host bindings for the `Updater` service.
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

pub const SERVICE: &str = "Updater";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["StateChanged"];
pub const KEY_STATE: Key = Key::new("State");
pub const KEY_CHECK_ASYNC: Key = Key::new("CheckAsync");
pub const KEY_INSTALL_ASYNC: Key = Key::new("InstallAsync");

/// Typed host implementation trait for `Updater`.
pub trait Service: 'static {
    /// Where it stands; `null | undefined` when no updater runs in this build. Read in a render, it redraws as it moves.
    fn state(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::UpdaterState>>>;
    /// Checks for a newer version now, joining a check already running, and resolves with the state the check settled on: `up-to-date`, `ready`, `download-required`, `error`, or the work under way.
    fn check_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<spec::UpdaterState>) -> JsResult<()>;
    /// Restarts into the ready version, or opens a required download's page: resolves with `null | undefined` once it handed off (a restart then quits the app on its own), else why it could not.
    fn install_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Option<String>>) -> JsResult<()>;
}

/// Registers all `Updater` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_STATE.as_str(), move |ctx, _args| {
        Ok(svc_0.state(ctx)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_CHECK_ASYNC.as_str(), move |ctx, _args, done| {
        svc_1.check_async(ctx, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_INSTALL_ASYNC.as_str(), move |ctx, _args, done| {
        svc.install_async(ctx, TypedCompleter::new(done))
    })?;
    Ok(())
}
