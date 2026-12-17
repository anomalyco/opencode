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

pub const SERVICE: &str = "Contracts";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_PROVIDE: Key = Key::new("Provide");
pub const KEY_USE: Key = Key::new("Use");
pub const KEY_SUMMARY: Key = Key::new("Summary");

/// Typed host implementation trait for `Contracts`.
pub trait Service: 'static {
    /// Provides `value` under `id` (`<plugin>` or `<plugin>.<name>`). From the app half, for the whole process; from a window half, for that window.
    fn provide(&self, ctx: &mut HostCtx<'_>, id: String, value: Val) -> JsResult<HostHandle<spec::Contribution>>;
    /// Follows a contract another plugin provides. Keep working while it is not active.
    fn r#use(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<HostHandle<spec::Live>>;
    /// Every contract id this half sees, with its state.
    fn summary(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<BTreeMap<String, spec::LiveState>>>;
}

/// Registers all `Contracts` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_PROVIDE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_val(args, 1);
        Ok(svc_0.provide(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_USE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_1.r#use(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_SUMMARY.as_str(), move |ctx, _args| {
        Ok(svc.summary(ctx)?.into_val(ctx))
    });
    Ok(())
}
