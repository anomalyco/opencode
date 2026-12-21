//! Typed host bindings for the `Tabs` service.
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

pub const SERVICE: &str = "Tabs";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed"];
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_FOCUS: Key = Key::new("Focus");
pub const KEY_CLOSE: Key = Key::new("Close");
pub const KEY_MOVE: Key = Key::new("Move");

/// Typed host implementation trait for `Tabs`.
pub trait Service: 'static {
    /// All open tabs in strip order.
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::TabInfo>>>;
    /// Opens or focuses a session or draft tab on any connected server, returning its tab id or `null | undefined`.
    fn open(&self, ctx: &mut HostCtx<'_>, spec: Option<spec::TabOpenSpec>) -> JsResult<Option<String>>;
    /// Focuses the tab with `tabId`.
    fn focus(&self, ctx: &mut HostCtx<'_>, tab_id: String) -> JsResult<()>;
    /// Closes the tab with `tabId`.
    fn close(&self, ctx: &mut HostCtx<'_>, tab_id: String) -> JsResult<()>;
    /// Moves the tab with `tabId` to position `index`, from 1.
    fn r#move(&self, ctx: &mut HostCtx<'_>, tab_id: String, index: i64) -> JsResult<()>;
}

/// Registers all `Tabs` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, _args| {
        Ok(svc_0.list(ctx)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_opt_record::<spec::TabOpenSpec>(ctx, args, 0, "TabOpenSpec")?;
        Ok(svc_1.open(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_FOCUS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.focus(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLOSE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.close(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_MOVE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_i64(args, 1)?;
        Ok(svc.r#move(ctx, p0, p1)?.encode_val(ctx))
    });
    Ok(())
}
