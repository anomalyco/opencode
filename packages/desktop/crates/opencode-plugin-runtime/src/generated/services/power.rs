//! Typed host bindings for the `Power` service.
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

pub const SERVICE: &str = "Power";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_KEEP_AWAKE: Key = Key::new("KeepAwake");

/// Typed host implementation trait for `Power`.
pub trait Service: 'static {
    /// Keeps the display awake until the lock is released or the plugin goes away.
    fn keep_awake(&self, ctx: &mut HostCtx<'_>, reason: Option<String>) -> JsResult<HostHandle<spec::PowerLock>>;
}

/// Registers all `Power` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    method(ctx, obj, KEY_KEEP_AWAKE.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc.keep_awake(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
