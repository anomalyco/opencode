//! Typed host bindings for the `Shaders` service.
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

pub const SERVICE: &str = "Shaders";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Uniforms", "SetUniforms", "SetWindowShader", "SetWindowFilter"];
pub const KEY_CREATE: Key = Key::new("Create");
pub const KEY_LOAD: Key = Key::new("Load");
pub const KEY_RELEASE: Key = Key::new("Release");
pub const KEY_STATUS: Key = Key::new("Status");
pub const KEY_UNIFORMS: Key = Key::new("Uniforms");
pub const KEY_SET_UNIFORMS: Key = Key::new("SetUniforms");
pub const KEY_RELEASE_UNIFORMS: Key = Key::new("ReleaseUniforms");
pub const KEY_SET_WINDOW_SHADER: Key = Key::new("SetWindowShader");
pub const KEY_SET_WINDOW_FILTER: Key = Key::new("SetWindowFilter");

/// Typed host implementation trait for `Shaders`.
pub trait Service: 'static {
    /// Registers a WGSL fragment shader (max 64 KiB; `entryPoint` ASCII identifier <= 128 chars, default `"fs_main"`; max 16 per plugin). Returns `null` if rejected or on `wasm32`.
    fn create(&self, ctx: &mut HostCtx<'_>, source: String, entry_point: Option<String>) -> JsResult<Option<String>>;
    /// Loads a bundled `.wgsl` file from this plugin's own folder/archive and registers it with the same limits as `Create`.
    fn load(&self, ctx: &mut HostCtx<'_>, rel_path: String, entry_point: Option<String>) -> JsResult<Option<String>>;
    /// Releases a shader owned by this plugin and withdraws any active `SetWindowShader` referencing it.
    fn release(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    /// Returns the shader's asynchronous GPU compilation status (`"pending"`, `"ready"`, `"failed"`, or `"missing"`), recording a reactive dependency during renders.
    fn status(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<spec::ShaderStatus>;
    /// Releases a live uniform block owned by this plugin.
    fn release_uniforms(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
}

/// Registers the contract-bound `Shaders` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Uniforms", "SetUniforms", "SetWindowShader", "SetWindowFilter".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_CREATE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_0.create(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOAD.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_str(ctx, args, 1)?;
        Ok(svc_1.load(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_RELEASE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.release(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_STATUS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.status(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_RELEASE_UNIFORMS.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc.release_uniforms(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
