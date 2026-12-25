//! Typed host bindings for the `Toast` service.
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

pub const SERVICE: &str = "Toast";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_SHOW: Key = Key::new("Show");
pub const KEY_INFO: Key = Key::new("Info");
pub const KEY_SUCCESS: Key = Key::new("Success");
pub const KEY_ERROR: Key = Key::new("Error");

/// Typed host implementation trait for `Toast`.
pub trait Service: 'static {
    /// Shows a toast.
    fn show(&self, ctx: &mut HostCtx<'_>, spec: RecordWithRaw<spec::ToastSpec>) -> JsResult<HostHandle<spec::ToastHandle>>;
    /// Shows a `default` toast.
    fn info(&self, ctx: &mut HostCtx<'_>, title: String, description: Option<String>) -> JsResult<HostHandle<spec::ToastHandle>>;
    /// Shows a `success` toast.
    fn success(&self, ctx: &mut HostCtx<'_>, title: String, description: Option<String>) -> JsResult<HostHandle<spec::ToastHandle>>;
    /// Shows an `error` toast that stays until dismissed.
    fn error(&self, ctx: &mut HostCtx<'_>, title: String, description: Option<String>) -> JsResult<HostHandle<spec::ToastHandle>>;
}

/// Registers all `Toast` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_SHOW.as_str(), move |ctx, args| {
        let p0 = arg_record_with_raw::<spec::ToastSpec>(ctx, args, 0, "ToastSpec")?;
        Ok(svc_0.show(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_INFO.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_1.info(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_SUCCESS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_2.success(ctx, p0, p1)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_ERROR.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc.error(ctx, p0, p1)?.encode_val(ctx))
    });
    Ok(())
}
