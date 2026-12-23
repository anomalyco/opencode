//! Typed host bindings for the `Diff` service.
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

pub const SERVICE: &str = "Diff";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["SetMode"];
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_MODE: Key = Key::new("Mode");
pub const KEY_SET_MODE: Key = Key::new("SetMode");
pub const KEY_SUMMARY: Key = Key::new("Summary");
pub const KEY_FILES: Key = Key::new("Files");
pub const KEY_FROM_FILES: Key = Key::new("FromFiles");
pub const KEY_FROM_PATCH: Key = Key::new("FromPatch");

/// Typed host implementation trait for `Diff`.
pub trait Service: 'static {
    /// Opens a set of changes.
    fn open(&self, ctx: &mut HostCtx<'_>, spec: spec::DiffOpenSpec) -> JsResult<HostHandle<spec::DiffDocument>>;
    /// The mode diffs draw in now. A `SetMode` or `ui.diffView` `mode` change lands with a later frame, so what sizes around the diff reads this to change with it.
    fn mode(&self, ctx: &mut HostCtx<'_>) -> JsResult<spec::DiffMode>;
    /// Read-only summary of the active session's (or `sessionId`'s) changed file count, line totals, status, and dirty flag.
    fn summary(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<spec::DiffSummary>>;
    /// Read-only list of changed files for the active session (or `sessionId`).
    fn files(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<spec::DiffFile>>>;
    /// Creates an in-memory custom `DiffDocument` from before/after file texts for rendering in `ui.diffView`.
    #[allow(clippy::wrong_self_convention)]
    fn from_files(&self, ctx: &mut HostCtx<'_>, files: Vec<spec::CustomDiffFile>) -> JsResult<HostHandle<spec::DiffDocument>>;
    /// Parses a unified diff patch string into an in-memory custom `DiffDocument` for rendering in `ui.diffView`.
    #[allow(clippy::wrong_self_convention)]
    fn from_patch(&self, ctx: &mut HostCtx<'_>, patch: String) -> JsResult<HostHandle<spec::DiffDocument>>;
}

/// Registers the contract-bound `Diff` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "SetMode".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::DiffOpenSpec>(ctx, args, 0, "DiffOpenSpec")?;
        Ok(svc_0.open(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_MODE.as_str(), move |ctx, _args| {
        Ok(svc_1.mode(ctx)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_SUMMARY.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_2.summary(ctx, p0)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_FILES.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_3.files(ctx, p0)?.into_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_FROM_FILES.as_str(), move |ctx, args| {
        let p0 = arg_record_vec::<spec::CustomDiffFile>(ctx, args, 0, "CustomDiffFile")?;
        Ok(svc_4.from_files(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_FROM_PATCH.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc.from_patch(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
