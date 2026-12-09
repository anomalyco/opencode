//! Typed host bindings for the `Contracts` service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,
    arg_opt_record, arg_opt_record_with_raw, arg_opt_val, arg_record_with_raw,
    check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,
    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,
    arg_val, async_method, method,
};

pub const SERVICE: &str = "Contracts";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Provide", "Use"];
pub const KEY_PROVIDE: Key = Key::new("Provide");
pub const KEY_USE: Key = Key::new("Use");
pub const KEY_SUMMARY: Key = Key::new("Summary");

/// Typed host implementation trait for `Contracts`.
pub trait Service: 'static {
    /// Every contract id this half sees, with its state.
    fn summary(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<BTreeMap<String, spec::LiveState>>>;
}

/// Registers the contract-bound `Contracts` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Provide", "Use".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    method(ctx, obj, KEY_SUMMARY.as_str(), move |ctx, _args| {
        Ok(svc.summary(ctx)?.into_val(ctx))
    });
    Ok(())
}
