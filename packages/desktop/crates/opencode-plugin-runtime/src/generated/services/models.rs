//! Typed host bindings for the `Models` service.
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

pub const SERVICE: &str = "Models";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["Changed"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["SetBadges", "SetGoUsage"];
pub const KEY_GET: Key = Key::new("Get");
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_SET_BADGES: Key = Key::new("SetBadges");
pub const KEY_SET_GO_USAGE: Key = Key::new("SetGoUsage");

/// Typed host implementation trait for `Models`.
pub trait Service: 'static {
    /// How the catalog names a model.
    fn get(&self, ctx: &mut HostCtx<'_>, provider_id: String, model_id: String) -> JsResult<Encoded<spec::ModelInfo>>;
    /// Every model currently in the host's catalog. Pass true to list only models enabled in Settings › Models, excluding alternate speeds.
    fn list(&self, ctx: &mut HostCtx<'_>, visible_only: Option<bool>) -> JsResult<Encoded<Vec<spec::ModelEntry>>>;
}

/// Registers the contract-bound `Models` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "SetBadges", "SetGoUsage".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_GET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_0.get(ctx, p0, p1)?.into_val(ctx))
    });
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
        let p0 = arg_opt_bool(args, 0)?;
        Ok(svc.list(ctx, p0)?.into_val(ctx))
    });
    Ok(())
}
