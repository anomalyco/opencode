//! Typed host bindings for the `Console` service.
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

pub const SERVICE: &str = "Console";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_LOG: Key = Key::new("Log");
pub const KEY_WARN: Key = Key::new("Warn");
pub const KEY_ERROR: Key = Key::new("Error");
pub const KEY_LINES: Key = Key::new("Lines");
pub const KEY_CLEAR: Key = Key::new("Clear");
pub const KEY_EVAL: Key = Key::new("Eval");

/// Typed host implementation trait for `Console`.
pub trait Service: 'static {
    /// Writes an information line.
    fn log(&self, ctx: &mut HostCtx<'_>, arg0: Vec<Val>) -> JsResult<()>;
    /// Writes a warning.
    fn warn(&self, ctx: &mut HostCtx<'_>, arg0: Vec<Val>) -> JsResult<()>;
    /// Writes an error, without raising one.
    fn error(&self, ctx: &mut HostCtx<'_>, arg0: Vec<Val>) -> JsResult<()>;
    /// Every plugin's lines, oldest first; a repeat of the last line counts up. Read in a render, it redraws as lines come.
    fn lines(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::ConsoleLine>>>;
    /// Drops every line.
    fn clear(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Runs JavaScript `source` in the window half of plugin `pluginId`, as the plugin console's command bar does: an expression's value, or a statement's completion value, as text. Local and beta builds only; elsewhere it fails.
    fn eval(&self, ctx: &mut HostCtx<'_>, plugin_id: String, source: String) -> JsResult<Encoded<spec::ConsoleEvalResult>>;
}

/// Registers all `Console` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOG.as_str(), move |ctx, args| {
        let p0 = arg_rest_vals(args, 0);
        Ok(svc_0.log(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_WARN.as_str(), move |ctx, args| {
        let p0 = arg_rest_vals(args, 0);
        Ok(svc_1.warn(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_ERROR.as_str(), move |ctx, args| {
        let p0 = arg_rest_vals(args, 0);
        Ok(svc_2.error(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_LINES.as_str(), move |ctx, _args| {
        Ok(svc_3.lines(ctx)?.into_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLEAR.as_str(), move |ctx, _args| {
        Ok(svc_4.clear(ctx)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_EVAL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc.eval(ctx, p0, p1)?.into_val(ctx))
    });
    Ok(())
}
