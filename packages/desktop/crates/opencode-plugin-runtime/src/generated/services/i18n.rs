//! Typed host bindings for the `I18n` service.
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

pub const SERVICE: &str = "I18n";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["Changed"];
pub const KEY_T: Key = Key::new("T");
pub const KEY_HAS: Key = Key::new("Has");
pub const KEY_LOCALE: Key = Key::new("Locale");
pub const KEY_DIRECTION: Key = Key::new("Direction");
pub const KEY_PLURAL: Key = Key::new("Plural");
pub const KEY_NUMBER: Key = Key::new("Number");
pub const KEY_DATE: Key = Key::new("Date");
pub const KEY_RELATIVE_TIME: Key = Key::new("RelativeTime");
pub const KEY_RELATIVE_DAY: Key = Key::new("RelativeDay");
pub const KEY_LIST: Key = Key::new("List");

/// Typed host implementation trait for `I18n`.
pub trait Service: 'static {
    /// Message `key` in the interface language, else in `locales/en.json`, else the key itself. `{{name}}` placeholders take `args`, and a missing one reads empty. With a number `args.count`, the form `key.<category>` for the count's plural category is used when the catalog has it, else `key.other`, else `key`.
    fn t(&self, ctx: &mut HostCtx<'_>, key: String, args: Option<Val>) -> JsResult<Encoded<String>>;
    /// The interface language's catalog, or the English one, has message `key`.
    fn has(&self, ctx: &mut HostCtx<'_>, key: String) -> JsResult<bool>;
    /// The interface language.
    fn locale(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::LocaleInfo>>;
    /// Which way the interface language reads. Lay out rows from the reading start; the host mirrors its own layout.
    fn direction(&self, ctx: &mut HostCtx<'_>) -> JsResult<spec::TextDirection>;
    /// The plural category the interface language uses for `count`.
    fn plural(&self, ctx: &mut HostCtx<'_>, count: f64) -> JsResult<spec::PluralCategory>;
    /// `value` with the language's digits, separators and signs.
    fn number(&self, ctx: &mut HostCtx<'_>, value: f64, format: Option<spec::NumberFormat>) -> JsResult<Encoded<String>>;
    /// The moment `ms` (milliseconds since the Unix epoch) in local time, in `style`.
    fn date(&self, ctx: &mut HostCtx<'_>, ms: f64, style: spec::DateStyle) -> JsResult<Encoded<String>>;
    /// A relative time: `-3, "day"` reads "3 days ago", `2, "hour"` "in 2 hours".
    fn relative_time(&self, ctx: &mut HostCtx<'_>, value: f64, unit: spec::TimeUnit) -> JsResult<Encoded<String>>;
    /// "today", "yesterday" or "tomorrow" for 0, -1 and 1 days from today, in the language. `null | undefined` for other days.
    fn relative_day(&self, ctx: &mut HostCtx<'_>, days: f64) -> JsResult<Option<String>>;
    /// Items joined as the language's long conjunction: "a, b, and c".
    fn list(&self, ctx: &mut HostCtx<'_>, items: Vec<String>) -> JsResult<Encoded<String>>;
}

/// Registers all `I18n` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_T.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1);
        Ok(svc_0.t(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_HAS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_1.has(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOCALE.as_str(), move |ctx, _args| {
        Ok(svc_2.locale(ctx)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_DIRECTION.as_str(), move |ctx, _args| {
        Ok(svc_3.direction(ctx)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_PLURAL.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_4.plural(ctx, p0)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_NUMBER.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::number_format::decode_fields(ctx, v)).transpose()?;
        Ok(svc_5.number(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_DATE.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        let p1 = arg_enum(ctx, args, 1, "DateStyle", spec::DateStyle::parse)?;
        Ok(svc_6.date(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_RELATIVE_TIME.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        let p1 = arg_enum(ctx, args, 1, "TimeUnit", spec::TimeUnit::parse)?;
        Ok(svc_7.relative_time(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_RELATIVE_DAY.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_8.relative_day(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
        let p0 = arg_str_vec(ctx, args, 0)?;
        Ok(svc.list(ctx, p0)?.into_val(ctx))
    });
    Ok(())
}
