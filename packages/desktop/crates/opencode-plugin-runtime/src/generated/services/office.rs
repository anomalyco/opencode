//! Typed host bindings for the `Office` service.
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

pub const SERVICE: &str = "Office";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Version", "SetSheet", "Sheet", "Close"];
pub const KEY_OPEN_ASYNC: Key = Key::new("OpenAsync");
pub const KEY_VERSION: Key = Key::new("Version");
pub const KEY_SET_SHEET: Key = Key::new("SetSheet");
pub const KEY_SHEET: Key = Key::new("Sheet");
pub const KEY_CLOSE: Key = Key::new("Close");

/// Typed host implementation trait for `Office`.
pub trait Service: 'static {
    /// Reads a file of the session's folder `directory` through the server and, when its bytes are a zip archive, opens and lays it out as `kind`.
    fn open_async(&self, ctx: &mut HostCtx<'_>, path: String, directory: String, kind: spec::OfficeKind, done: TypedCompleter<spec::OfficeFile>) -> JsResult<()>;
}

/// Registers the contract-bound `Office` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Version", "SetSheet", "Sheet", "Close".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    async_method(ctx, obj, KEY_OPEN_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_enum(ctx, args, 2, "OfficeKind", spec::OfficeKind::parse)?;
        svc.open_async(ctx, p0, p1, p2, TypedCompleter::new(done))
    })?;
    Ok(())
}
