//! Typed host bindings for the `Commands` service.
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

pub const SERVICE: &str = "Commands";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
pub const KEY_RUN: Key = Key::new("Run");
pub const KEY_KEYBIND: Key = Key::new("Keybind");

/// Typed host implementation trait for `Commands`.
pub trait Service: 'static {
    /// Runs a command by id: `<plugin>.<id>` or one of the app's. False when it is unknown or disabled. Unprivileged (`User`/`Package`) plugins may pass `input` only to their own commands; host calls disallow `input` and allow non-destructive UI/navigation commands without extra capabilities, while `session.undo`, `session.redo`, `session.compact`, and `prompt.stop` require `server-write`.
    fn run(&self, ctx: &mut HostCtx<'_>, command_id: String, input: Option<String>) -> JsResult<bool>;
    /// A command's effective keybind.
    fn keybind(&self, ctx: &mut HostCtx<'_>, command_id: String) -> JsResult<Option<String>>;
}

/// Registers all `Commands` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_RUN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_0.run(ctx, p0, p1)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_KEYBIND.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc.keybind(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
