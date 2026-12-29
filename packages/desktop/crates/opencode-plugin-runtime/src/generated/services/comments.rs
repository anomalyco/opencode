//! Typed host bindings for the `Comments` service.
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

pub const SERVICE: &str = "Comments";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed"];
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_ADD: Key = Key::new("Add");
pub const KEY_UPDATE: Key = Key::new("Update");
pub const KEY_REMOVE: Key = Key::new("Remove");
pub const KEY_FOCUSED: Key = Key::new("Focused");
pub const KEY_SET_FOCUSED: Key = Key::new("SetFocused");

/// Typed host implementation trait for `Comments`.
pub trait Service: 'static {
    /// Lists draft comments on the active session, optionally filtered to `file`.
    fn list(&self, ctx: &mut HostCtx<'_>, file: Option<String>) -> JsResult<Encoded<Vec<spec::DraftComment>>>;
    /// Adds a draft line comment on the active session and attaches its card to the composer, returning its id.
    fn add(&self, ctx: &mut HostCtx<'_>, spec: spec::DraftCommentSpec) -> JsResult<Option<String>>;
    /// Updates the text of draft comment `id` on the active session.
    fn update(&self, ctx: &mut HostCtx<'_>, id: String, comment: String) -> JsResult<bool>;
    /// Removes draft comment `id` from the active session and its composer card.
    fn remove(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    /// Returns the id of the currently focused or active draft comment on the active session.
    fn focused(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// Focuses and reveals draft comment `id` (or clears focus when `null | undefined`).
    fn set_focused(&self, ctx: &mut HostCtx<'_>, id: Option<String>) -> JsResult<()>;
}

/// Registers all `Comments` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_0.list(ctx, p0)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_ADD.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::DraftCommentSpec>(ctx, args, 0, "DraftCommentSpec")?;
        Ok(svc_1.add(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_UPDATE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_2.update(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_REMOVE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.remove(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_FOCUSED.as_str(), move |ctx, _args| {
        Ok(svc_4.focused(ctx)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_SET_FOCUSED.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc.set_focused(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
