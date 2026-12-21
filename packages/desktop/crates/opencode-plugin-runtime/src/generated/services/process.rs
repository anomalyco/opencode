//! Typed host bindings for the `Process` service.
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

pub const SERVICE: &str = "Process";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_SPAWN: Key = Key::new("Spawn");
pub const KEY_RUN_ASYNC: Key = Key::new("RunAsync");

/// Typed host implementation trait for `Process`.
pub trait Service: 'static {
    /// Starts a process. A program that cannot start still returns a handle, whose `Exited` fires with the error.
    fn spawn(&self, ctx: &mut HostCtx<'_>, spec: spec::ProcessSpec) -> JsResult<HostHandle<spec::ProcessHandle>>;
    /// Starts a process and resolves when it exits, with all its output.
    fn run_async(&self, ctx: &mut HostCtx<'_>, spec: spec::ProcessSpec, done: TypedCompleter<Data>) -> JsResult<()>;
}

/// Registers all `Process` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_SPAWN.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::ProcessSpec>(ctx, args, 0, "ProcessSpec")?;
        Ok(svc_0.spawn(ctx, p0)?.encode_val(ctx))
    });
    async_method(ctx, obj, KEY_RUN_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_decode::<spec::ProcessSpec>(ctx, args, 0, "ProcessSpec")?;
        svc.run_async(ctx, p0, TypedCompleter::new(done))
    })?;
    Ok(())
}
