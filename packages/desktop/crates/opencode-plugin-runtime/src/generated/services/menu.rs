//! Typed host bindings for the `Menu` service.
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

pub const SERVICE: &str = "Menu";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
pub const KEY_OPEN_ASYNC: Key = Key::new("OpenAsync");

/// Typed host implementation trait for `Menu`.
pub trait Service: 'static {
    /// Opens a menu beside an element or at window coordinates (with optional nested submenus) and resolves when it closes with the picked item's id, or `null | undefined`.
    fn open_async(&self, ctx: &mut HostCtx<'_>, spec: spec::MenuOpenSpec, done: TypedCompleter<Option<String>>) -> JsResult<()>;
}

/// Registers all `Menu` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    async_method(ctx, obj, KEY_OPEN_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_decode::<spec::MenuOpenSpec>(ctx, args, 0, "MenuOpenSpec")?;
        svc.open_async(ctx, p0, TypedCompleter::new(done))
    })?;
    Ok(())
}
