//! Typed host bindings for the `Video` service.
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

pub const SERVICE: &str = "Video";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["Changed"];
pub const KEY_OPEN: Key = Key::new("Open");
pub const KEY_PLAY: Key = Key::new("Play");
pub const KEY_PAUSE: Key = Key::new("Pause");
pub const KEY_SEEK: Key = Key::new("Seek");
pub const KEY_SET_RATE: Key = Key::new("SetRate");
pub const KEY_SET_MUTED: Key = Key::new("SetMuted");
pub const KEY_SET_VOLUME: Key = Key::new("SetVolume");
pub const KEY_SET_LOOP: Key = Key::new("SetLoop");
pub const KEY_STATE: Key = Key::new("State");
pub const KEY_RELEASE: Key = Key::new("Release");

/// Typed host implementation trait for `Video`.
pub trait Service: 'static {
    /// Opens a video from an `http:`/`https:` URL, server path (`/api/...`), plugin-relative file, or workspace-confined file and returns a playback handle, or `null | undefined` when the per-plugin handle cap is reached.
    fn open(&self, ctx: &mut HostCtx<'_>, src: String, opts: Option<spec::VideoOpenOptions>) -> JsResult<Option<spec::VideoId>>;
    /// Starts or resumes playback.
    fn play(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<()>;
    /// Pauses playback.
    fn pause(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<()>;
    /// Seeks playback to `seconds`.
    fn seek(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId, seconds: f64) -> JsResult<()>;
    /// Sets playback speed for this video (1 is normal), including while loading.
    fn set_rate(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId, rate: f64) -> JsResult<()>;
    /// Mutes or unmutes audio.
    fn set_muted(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId, muted: bool) -> JsResult<()>;
    /// Sets audio gain in `[0, 1]`.
    fn set_volume(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId, volume: f64) -> JsResult<()>;
    /// Enables or disables end-of-stream looping.
    fn set_loop(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId, looping: bool) -> JsResult<()>;
    /// Returns the handle's playback state and metadata. Reading it in a render redraws when state or metadata changes.
    fn state(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<Encoded<spec::VideoState>>;
    /// Stops and releases a video handle immediately.
    fn release(&self, ctx: &mut HostCtx<'_>, video: spec::VideoId) -> JsResult<()>;
}

/// Registers all `Video` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::video_open_options::decode_fields(ctx, v)).transpose()?;
        Ok(svc_0.open(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_PLAY.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        Ok(svc_1.play(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_PAUSE.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        Ok(svc_2.pause(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_SEEK.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        let p1 = arg_f64(args, 1)?;
        Ok(svc_3.seek(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_RATE.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        let p1 = arg_f64(args, 1)?;
        Ok(svc_4.set_rate(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_MUTED.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        let p1 = arg_bool(args, 1)?;
        Ok(svc_5.set_muted(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_VOLUME.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        let p1 = arg_f64(args, 1)?;
        Ok(svc_6.set_volume(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_LOOP.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        let p1 = arg_bool(args, 1)?;
        Ok(svc_7.set_loop(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_STATE.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        Ok(svc_8.state(ctx, p0)?.into_val(ctx))
    });
    method(ctx, obj, KEY_RELEASE.as_str(), move |ctx, args| {
        let p0 = spec::VideoId(arg_u64(args, 0)? as u32);
        Ok(svc.release(ctx, p0)?.encode_val(ctx))
    });
    Ok(())
}
