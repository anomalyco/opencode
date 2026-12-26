//! Typed host bindings for the `Browser` service.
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

pub const SERVICE: &str = "Browser";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed", "Picked"];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["OpenAsync", "Engine"];
pub const KEY_OPEN_ASYNC: Key = Key::new("OpenAsync");
pub const KEY_TABS: Key = Key::new("Tabs");
pub const KEY_GET: Key = Key::new("Get");
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_ACTIVE: Key = Key::new("Active");
pub const KEY_SELECTED: Key = Key::new("Selected");
pub const KEY_FOCUSED: Key = Key::new("Focused");
pub const KEY_AVAILABLE: Key = Key::new("Available");
pub const KEY_ENGINE: Key = Key::new("Engine");
pub const KEY_NORMALIZE_URL: Key = Key::new("NormalizeUrl");
pub const KEY_PREPARE: Key = Key::new("Prepare");

/// Typed host implementation trait for `Browser`.
pub trait Service: 'static {
    /// Session `sessionId`'s open pages, oldest first; without a session, every open page.
    fn tabs(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<HostHandle<spec::BrowserTab>>>>;
    /// An open page by id.
    fn get(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<Option<HostHandle<spec::BrowserTab>>>;
    /// The pages of the stored tabs `open` names, in that order, for a panel's `list`.
    fn list(&self, ctx: &mut HostCtx<'_>, session_id: String, open: Option<Vec<String>>) -> JsResult<Encoded<Vec<spec::BrowserTabInfo>>>;
    /// The page a session shows: its selected browser tab, else its newest open page, else the page the engine shows.
    fn active(&self, ctx: &mut HostCtx<'_>, session_id: String) -> JsResult<Option<HostHandle<spec::BrowserTab>>>;
    /// The page whose tab is selected in a session's open side region (the routed session by default).
    fn selected(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Option<HostHandle<spec::BrowserTab>>>;
    /// The routed session's selected page while the keyboard is in its pane: its page, or a field of this plugin's.
    fn focused(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<HostHandle<spec::BrowserTab>>>;
    /// Pages can open here: this build has a browser engine for its platform.
    fn available(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Normalizes a URL for `sessionId`'s URL policy (adding `http://` or `https://` when omitted), or raises the agent refusal message when the URL is not supported.
    fn normalize_url(&self, ctx: &mut HostCtx<'_>, url: String, session_id: Option<String>) -> JsResult<Encoded<String>>;
    /// A page is likely to open within `seconds` (5 by default, at most 60): the pointer is on a launcher for one, or an agent that uses the browser starts a turn. The engine's process starts now, so the page doesn't wait for it, and stops again once `seconds` pass with no page opened; a later call's `seconds` replace the earlier's. Does nothing while a page is open or the engine runs, and never downloads it: call it on a sign of intent, not at launch or on a timer.
    fn prepare(&self, ctx: &mut HostCtx<'_>, seconds: Option<f64>) -> JsResult<()>;
}

/// Registers the contract-bound `Browser` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "OpenAsync", "Engine".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_TABS.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_0.tabs(ctx, p0)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_GET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_1.get(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str_vec(ctx, args, 1)?;
        Ok(svc_2.list(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_ACTIVE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.active(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_SELECTED.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_4.selected(ctx, p0)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_FOCUSED.as_str(), move |ctx, _args| {
        Ok(svc_5.focused(ctx)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_AVAILABLE.as_str(), move |ctx, _args| {
        Ok(svc_6.available(ctx)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_NORMALIZE_URL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_7.normalize_url(ctx, p0, p1)?.into_val(ctx))
    });
    method(ctx, obj, KEY_PREPARE.as_str(), move |ctx, args| {
        let p0 = arg_opt_f64(args, 0)?;
        Ok(svc.prepare(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
