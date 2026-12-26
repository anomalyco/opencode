//! Typed host bindings for the `Sessions` service.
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

pub const SERVICE: &str = "Sessions";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["Changed", "RoutedChanged"];
pub const KEY_GET: Key = Key::new("Get");
pub const KEY_LIST: Key = Key::new("List");
pub const KEY_ROUTED: Key = Key::new("Routed");
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_SET_OWNER: Key = Key::new("SetOwner");
pub const HALVES_SET_OWNER: &[spec::Half] = &[spec::Half::Window];

/// Typed host implementation trait for `Sessions`.
pub trait Service: 'static {
    /// A session by id. Since 1.14, pass `server` (`ServerInfo.key`, `local` for the app's own server) to read from another connected server.
    fn get(&self, ctx: &mut HostCtx<'_>, session_id: String, server: Option<String>) -> JsResult<Encoded<Option<spec::Session>>>;
    /// Known sessions, optionally filtered by server (`*` for all connected servers) and directory.
    fn list(&self, ctx: &mut HostCtx<'_>, options: Option<spec::SessionListOptions>) -> JsResult<Encoded<Vec<spec::Session>>>;
    /// The session this window shows. Always `null | undefined` in the app half.
    fn routed(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::Session>>>;
    /// The sessions of open tabs.
    fn open(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::Session>>>;
    /// Marks a session as owned by this plugin. `hideFromList` hides the row from sidebar and tab lists, `badge` appends a label to the row title, and `icon` is stored for future sidebar icon support. Pass `null` to clear.
    fn set_owner(&self, ctx: &mut HostCtx<'_>, session_id: String, spec: Option<spec::SessionOwnerSpec>) -> JsResult<()>;
}

/// Registers all `Sessions` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_GET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_0.get(ctx, p0, p1)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
        let p0 = arg_opt_record::<spec::SessionListOptions>(ctx, args, 0, "SessionListOptions")?;
        Ok(svc_1.list(ctx, p0)?.into_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_ROUTED.as_str(), move |ctx, _args| {
        Ok(svc_2.routed(ctx)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN.as_str(), move |ctx, _args| {
        Ok(svc_3.open(ctx)?.into_val(ctx))
    });
    method(ctx, obj, KEY_SET_OWNER.as_str(), move |ctx, args| {
        check_method_half(SERVICE, KEY_SET_OWNER.as_str(), HALVES, HALVES_SET_OWNER, half)?;
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::SessionOwnerSpec>(ctx, args, 1, "SessionOwnerSpec")?;
        Ok(svc.set_owner(ctx, p0, p1)?.encode_val(ctx))
    });
    Ok(())
}
