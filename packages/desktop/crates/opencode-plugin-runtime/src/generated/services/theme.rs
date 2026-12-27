//! Typed host bindings for the `Theme` service.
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

pub const SERVICE: &str = "Theme";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["Changed"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Font"];
pub const KEY_CURRENT: Key = Key::new("Current");
pub const KEY_IS_DARK: Key = Key::new("IsDark");
pub const KEY_RESOLVE: Key = Key::new("Resolve");
pub const KEY_FONT: Key = Key::new("Font");
pub const KEY_SCHEME: Key = Key::new("Scheme");
pub const KEY_SET_SCHEME: Key = Key::new("SetScheme");
pub const HALVES_SET_SCHEME: &[spec::Half] = &[spec::Half::Window];

/// Typed host implementation trait for `Theme`.
pub trait Service: 'static {
    /// The theme in use.
    fn current(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::ThemeInfo>>;
    /// The dark scheme is in use.
    fn is_dark(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// A color as `#RRGGBBAA` for the current theme.
    fn resolve(&self, ctx: &mut HostCtx<'_>, color: String) -> JsResult<Encoded<String>>;
    /// The configured color scheme preference (`"light"`, `"dark"`, or `"system"`).
    fn scheme(&self, ctx: &mut HostCtx<'_>) -> JsResult<spec::ThemeScheme>;
    /// Updates and persists the app's color scheme preference across windows.
    fn set_scheme(&self, ctx: &mut HostCtx<'_>, scheme: spec::ThemeScheme) -> JsResult<()>;
}

/// Registers the contract-bound `Theme` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Font".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_CURRENT.as_str(), move |ctx, _args| {
        Ok(svc_0.current(ctx)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_IS_DARK.as_str(), move |ctx, _args| {
        Ok(svc_1.is_dark(ctx)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_RESOLVE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.resolve(ctx, p0)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_SCHEME.as_str(), move |ctx, _args| {
        Ok(svc_3.scheme(ctx)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_SET_SCHEME.as_str(), move |ctx, args| {
        check_method_half(SERVICE, KEY_SET_SCHEME.as_str(), HALVES, HALVES_SET_SCHEME, half)?;
        let p0 = arg_enum(ctx, args, 0, "ThemeScheme", spec::ThemeScheme::parse)?;
        Ok(svc.set_scheme(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
