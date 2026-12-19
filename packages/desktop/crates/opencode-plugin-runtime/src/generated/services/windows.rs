//! Typed host bindings for the `Windows` service.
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

pub const SERVICE: &str = "Windows";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Open"];
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_CLOSE: Key = Key::new("Close");
pub const KEY_IS_OPEN: Key = Key::new("IsOpen");
pub const KEY_SET_TITLE: Key = Key::new("SetTitle");
pub const KEY_SET_ALWAYS_ON_TOP: Key = Key::new("SetAlwaysOnTop");
pub const KEY_FOCUS: Key = Key::new("Focus");
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_DISPLAYS: Key = Key::new("Displays");
pub const KEY_PARENT_BOUNDS: Key = Key::new("ParentBounds");

/// Typed host implementation trait for `Windows`.
pub trait Service: 'static {
    /// Closes this plugin's auxiliary window `id`.
    fn close(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<()>;
    /// Whether this plugin's auxiliary window `id` is currently open.
    fn is_open(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    /// Updates the title of this plugin's auxiliary window `id`.
    fn set_title(&self, ctx: &mut HostCtx<'_>, id: String, title: String) -> JsResult<()>;
    /// Updates whether this plugin's auxiliary window `id` stays above normal windows.
    fn set_always_on_top(&self, ctx: &mut HostCtx<'_>, id: String, always_on_top: bool) -> JsResult<()>;
    /// Brings this plugin's open auxiliary window `id` to the front.
    fn focus(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<()>;
    /// Every window contributed by this plugin, with its current title, open state and focus state.
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::WindowInfo>>>;
    /// Returns geometry, work area, and scale factor for every connected OS display.
    fn displays(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::DisplayInfo>>>;
    /// Returns the owning parent window's current outer position and content size, or `null | undefined` when unavailable.
    fn parent_bounds(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::WindowBounds>>>;
}

/// Registers the contract-bound `Windows` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Open".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLOSE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_0.close(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_IS_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_1.is_open(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_TITLE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_2.set_title(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_ALWAYS_ON_TOP.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_bool(args, 1)?;
        Ok(svc_3.set_always_on_top(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_FOCUS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_4.focus(ctx, p0)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, _args| {
        Ok(svc_5.list(ctx)?.into_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_DISPLAYS.as_str(), move |ctx, _args| {
        Ok(svc_6.displays(ctx)?.into_val(ctx))
    });
    method(ctx, obj, KEY_PARENT_BOUNDS.as_str(), move |ctx, _args| {
        Ok(svc.parent_bounds(ctx)?.into_val(ctx))
    });
    Ok(())
}
