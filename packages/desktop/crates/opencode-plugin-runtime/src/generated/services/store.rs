//! Typed host bindings for the `Store` service.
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

pub const SERVICE: &str = "Store";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_VALUE: Key = Key::new("Value");
pub const KEY_SESSION_VALUE: Key = Key::new("SessionValue");
pub const KEY_MEMORY: Key = Key::new("Memory");

/// Typed host implementation trait for `Store`.
pub trait Service: 'static {
    /// A global value.
    fn value(&self, ctx: &mut HostCtx<'_>, name: String, default: Val) -> JsResult<HostHandle<spec::StoreValue>>;
    /// A value per session, kept apart for each server.
    fn session_value(&self, ctx: &mut HostCtx<'_>, name: String, default: Val) -> JsResult<HostHandle<spec::SessionStoreValue>>;
    /// An ephemeral in-memory value that survives plugin hot reloads, is never written to SQLite, and resets on app restart.
    fn memory(&self, ctx: &mut HostCtx<'_>, name: String, initial: Val) -> JsResult<HostHandle<spec::StoreValue>>;
}

/// Registers all `Store` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_VALUE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_val(args, 1);
        Ok(svc_0.value(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_SESSION_VALUE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_val(args, 1);
        Ok(svc_1.session_value(ctx, p0, p1)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_MEMORY.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_val(args, 1);
        Ok(svc.memory(ctx, p0, p1)?.encode_val(ctx))
    });
    Ok(())
}
