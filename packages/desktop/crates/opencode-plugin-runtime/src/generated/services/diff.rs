//! Typed host bindings for the `Diff` service.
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

pub const SERVICE: &str = "Diff";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Open", "SetMode", "FromFiles", "FromPatch"];
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_MODE: Key = Key::new("Mode");
pub const KEY_SET_MODE: Key = Key::new("SetMode");
pub const KEY_SUMMARY: Key = Key::new("Summary");
pub const KEY_FILES: Key = Key::new("Files");
pub const KEY_FROM_FILES: Key = Key::new("FromFiles");
pub const KEY_FROM_PATCH: Key = Key::new("FromPatch");

/// Typed host implementation trait for `Diff`.
pub trait Service: 'static {
    /// The mode diffs draw in now. A `SetMode` or `ui.diffView` `mode` change lands with a later frame, so what sizes around the diff reads this to change with it.
    fn mode(&self, ctx: &mut HostCtx<'_>) -> JsResult<spec::DiffMode>;
    /// Read-only summary of the active session's (or `sessionId`'s) changed file count, line totals, status, and dirty flag.
    fn summary(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<spec::DiffSummary>>;
    /// Read-only list of changed files for the active session (or `sessionId`).
    fn files(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<spec::DiffFile>>>;
}

/// Registers the contract-bound `Diff` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Open", "SetMode", "FromFiles", "FromPatch".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_MODE.as_str(), move |ctx, _args| {
        Ok(svc_0.mode(ctx)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_SUMMARY.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_1.summary(ctx, p0)?.into_val(ctx))
    });
    method(ctx, obj, KEY_FILES.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc.files(ctx, p0)?.into_val(ctx))
    });
    Ok(())
}
