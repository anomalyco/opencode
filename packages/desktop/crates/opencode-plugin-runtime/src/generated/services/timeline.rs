//! Typed host bindings for the `Timeline` service.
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

pub const SERVICE: &str = "Timeline";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed", "ActiveMessageChanged"];
pub const KEY_TURNS: Key = Key::new("Turns");
pub const KEY_ACTIVE_MESSAGE: Key = Key::new("ActiveMessage");
pub const KEY_SCROLL_TO_MESSAGE: Key = Key::new("ScrollToMessage");

/// Typed host implementation trait for `Timeline`.
pub trait Service: 'static {
    /// Returns ordered user and assistant turn summaries for the active or specified session.
    fn turns(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<spec::TurnSummary>>>;
    /// Returns the message id currently anchored or visible at the top of the active session timeline.
    fn active_message(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// Scrolls the session timeline to `messageId` (switching to `sessionId` when known, paging older history, and applying sticky-header clearance and optional pulse highlight). Returns false when `messageId` is empty or `sessionId` is unknown.
    fn scroll_to_message(&self, ctx: &mut HostCtx<'_>, session_id: String, message_id: String, opts: Option<spec::TimelineScrollOptions>) -> JsResult<bool>;
}

/// Registers all `Timeline` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_TURNS.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_0.turns(ctx, p0)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_ACTIVE_MESSAGE.as_str(), move |ctx, _args| {
        Ok(svc_1.active_message(ctx)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_SCROLL_TO_MESSAGE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_opt_record::<spec::TimelineScrollOptions>(ctx, args, 2, "TimelineScrollOptions")?;
        Ok(svc.scroll_to_message(ctx, p0, p1, p2)?.encode_val(ctx))
    });
    Ok(())
}
