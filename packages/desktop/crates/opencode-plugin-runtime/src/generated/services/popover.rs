//! Typed host bindings for the `Popover` service.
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

pub const SERVICE: &str = "Popover";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_TOGGLE: Key = Key::new("Toggle");
pub const KEY_CLOSE: Key = Key::new("Close");
pub const KEY_IS_OPEN: Key = Key::new("IsOpen");

/// Typed host implementation trait for `Popover`.
pub trait Service: 'static {
    /// Opens a popover beside an element, closing any other of this plugin's.
    fn open(&self, ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()>;
    /// Opens it, or closes it when it is open.
    fn toggle(&self, ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()>;
    /// Closes this plugin's open popover.
    fn close(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Whether a popover is open.
    fn is_open(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
}

/// Registers all `Popover` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::PopoverOpenSpec>(ctx, args, 0, "PopoverOpenSpec")?;
        Ok(svc_0.open(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_TOGGLE.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::PopoverOpenSpec>(ctx, args, 0, "PopoverOpenSpec")?;
        Ok(svc_1.toggle(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLOSE.as_str(), move |ctx, _args| {
        Ok(svc_2.close(ctx)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_IS_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc.is_open(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
