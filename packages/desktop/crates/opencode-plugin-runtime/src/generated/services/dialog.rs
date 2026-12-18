//! Typed host bindings for the `Dialog` service.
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

pub const SERVICE: &str = "Dialog";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_CLOSE: Key = Key::new("Close");
pub const KEY_IS_OPEN: Key = Key::new("IsOpen");
pub const KEY_ANY_OPEN: Key = Key::new("AnyOpen");
pub const KEY_CONFIRM_ASYNC: Key = Key::new("ConfirmAsync");
pub const KEY_ALERT_ASYNC: Key = Key::new("AlertAsync");
pub const KEY_PROMPT_ASYNC: Key = Key::new("PromptAsync");
pub const KEY_SELECT_ASYNC: Key = Key::new("SelectAsync");

/// Typed host implementation trait for `Dialog`.
pub trait Service: 'static {
    /// Opens a dialog, closing any other of this plugin's.
    fn open(&self, ctx: &mut HostCtx<'_>, id: String, data: Option<Val>) -> JsResult<()>;
    /// Closes this plugin's open dialog.
    fn close(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Whether a dialog is open.
    fn is_open(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    /// Whether any modal dialog (host or plugin) is currently open.
    fn any_open(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Opens a confirmation dialog and resolves with true when confirmed or false when cancelled/dismissed.
    fn confirm_async(&self, ctx: &mut HostCtx<'_>, opts: spec::DialogConfirmSpec, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Opens an alert dialog and resolves when dismissed.
    fn alert_async(&self, ctx: &mut HostCtx<'_>, opts: spec::DialogAlertSpec, done: TypedCompleter<()>) -> JsResult<()>;
    /// Opens a text prompt dialog and resolves with the entered text when submitted or `null | undefined` when cancelled.
    fn prompt_async(&self, ctx: &mut HostCtx<'_>, opts: spec::DialogPromptSpec, done: TypedCompleter<Option<String>>) -> JsResult<()>;
    /// Opens a selection dialog and resolves with the chosen option's value or `null | undefined` when cancelled.
    fn select_async(&self, ctx: &mut HostCtx<'_>, opts: spec::DialogSelectSpec, done: TypedCompleter<Option<String>>) -> JsResult<()>;
}

/// Registers all `Dialog` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1);
        Ok(svc_0.open(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLOSE.as_str(), move |ctx, _args| {
        Ok(svc_1.close(ctx)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_IS_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.is_open(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_ANY_OPEN.as_str(), move |ctx, _args| {
        Ok(svc_3.any_open(ctx)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_CONFIRM_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_decode::<spec::DialogConfirmSpec>(ctx, args, 0, "DialogConfirmSpec")?;
        svc_4.confirm_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_5 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_ALERT_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_decode::<spec::DialogAlertSpec>(ctx, args, 0, "DialogAlertSpec")?;
        svc_5.alert_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_6 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_PROMPT_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_decode::<spec::DialogPromptSpec>(ctx, args, 0, "DialogPromptSpec")?;
        svc_6.prompt_async(ctx, p0, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_SELECT_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_decode::<spec::DialogSelectSpec>(ctx, args, 0, "DialogSelectSpec")?;
        svc.select_async(ctx, p0, TypedCompleter::new(done))
    })?;
    Ok(())
}
