//! Typed host bindings for the `Terminal` service.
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

pub const SERVICE: &str = "Terminal";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
pub const KEY_CREATE: Key = Key::new("Create");
pub const KEY_OPEN_STREAM: Key = Key::new("OpenStream");
pub const KEY_ATTACH: Key = Key::new("Attach");
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_AVAILABLE: Key = Key::new("Available");
pub const KEY_NEW: Key = Key::new("New");
pub const KEY_TOGGLE: Key = Key::new("Toggle");
pub const KEY_SELECT: Key = Key::new("Select");
pub const KEY_OPEN_ASYNC: Key = Key::new("OpenAsync");

/// Typed host implementation trait for `Terminal`.
pub trait Service: 'static {
    /// Starts a terminal session.
    fn create(&self, ctx: &mut HostCtx<'_>, spec: spec::TerminalSpec) -> JsResult<HostHandle<spec::PtySession>>;
    /// Opens a plugin-owned terminal stream for `ui.terminalSurface`, without a server terminal or a PTY.
    fn open_stream(&self, ctx: &mut HostCtx<'_>, spec: spec::TerminalStreamSpec) -> JsResult<HostHandle<spec::TerminalStream>>;
    /// Reattaches to a running session by id.
    fn attach(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<Option<HostHandle<spec::PtySession>>>;
    /// Session `sessionId`'s terminals in strip order. Until the server lists them, the stored tabs `open` names, hidden; after a list that failed, those tabs shown.
    fn list(&self, ctx: &mut HostCtx<'_>, session_id: String, open: Option<Vec<String>>) -> JsResult<Encoded<Vec<spec::TerminalInfo>>>;
    /// This window can start terminals: its server has them and the window isn't read-only.
    fn available(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Starts a terminal in the session (the routed one by default) and opens its tab beside its others, or where Settings place a first one; it takes the keyboard.
    #[allow(clippy::new_ret_no_self, clippy::wrong_self_convention)]
    fn new(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<()>;
    /// `terminal.toggle`: a new terminal when the routed session has none; the active terminal's pane hides while its tab shows; otherwise its tab opens and takes the keyboard.
    fn toggle(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Makes terminal `id` the session's active one, and with `focus` gives it the keyboard.
    fn select(&self, ctx: &mut HostCtx<'_>, session_id: String, id: String, focus: bool) -> JsResult<()>;
    /// Shows session `sessionId`'s terminal tab, starting a terminal when `newTerminal` or it has none, and leaves the keyboard where it was.
    fn open_async(&self, ctx: &mut HostCtx<'_>, session_id: String, new_terminal: Option<bool>, done: TypedCompleter<spec::TerminalOpened>) -> JsResult<()>;
}

/// Registers all `Terminal` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_CREATE.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::TerminalSpec>(ctx, args, 0, "TerminalSpec")?;
        Ok(svc_0.create(ctx, p0)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_STREAM.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::TerminalStreamSpec>(ctx, args, 0, "TerminalStreamSpec")?;
        Ok(svc_1.open_stream(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_ATTACH.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.attach(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str_vec(ctx, args, 1)?;
        Ok(svc_3.list(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_AVAILABLE.as_str(), move |ctx, _args| {
        Ok(svc_4.available(ctx)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_NEW.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_5.new(ctx, p0)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_TOGGLE.as_str(), move |ctx, _args| {
        Ok(svc_6.toggle(ctx)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_SELECT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_bool(args, 2)?;
        Ok(svc_7.select(ctx, p0, p1, p2)?.encode_val(ctx))
    });
    async_method(ctx, obj, KEY_OPEN_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_bool(args, 1)?;
        svc.open_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    Ok(())
}
