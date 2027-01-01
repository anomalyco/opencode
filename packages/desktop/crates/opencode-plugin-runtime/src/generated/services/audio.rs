//! Typed host bindings for the `Audio` service.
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

pub const SERVICE: &str = "Audio";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &[];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["StartCaptureAsync"];
pub const KEY_SPEAK_ASYNC: Key = Key::new("SpeakAsync");
pub const KEY_STOP_SPEAKING: Key = Key::new("StopSpeaking");
pub const KEY_VOICES_ASYNC: Key = Key::new("VoicesAsync");
pub const KEY_PLAY_FILE_ASYNC: Key = Key::new("PlayFileAsync");
pub const KEY_PLAY_BYTES_ASYNC: Key = Key::new("PlayBytesAsync");
pub const KEY_PAUSE: Key = Key::new("Pause");
pub const KEY_RESUME: Key = Key::new("Resume");
pub const KEY_STOP: Key = Key::new("Stop");
pub const KEY_SET_VOLUME: Key = Key::new("SetVolume");
pub const KEY_POSITION: Key = Key::new("Position");
pub const KEY_SEEK: Key = Key::new("Seek");
pub const KEY_SET_RATE: Key = Key::new("SetRate");
pub const KEY_LIST_INPUT_DEVICES_ASYNC: Key = Key::new("ListInputDevicesAsync");
pub const KEY_START_CAPTURE_ASYNC: Key = Key::new("StartCaptureAsync");

/// Typed host implementation trait for `Audio`.
pub trait Service: 'static {
    /// Speaks `text` using the OS speech synthesizer (macOS `say`, Windows `System.Speech`, Linux `spd-say`/`espeak-ng`). Cancels any prior utterance. Returns true if speech completed, false if cancelled or unavailable.
    fn speak_async(&self, ctx: &mut HostCtx<'_>, text: String, opts: Option<spec::AudioSpeakOptions>, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Immediately stops any in-progress speech utterance started by this plugin.
    fn stop_speaking(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Lists installed OS text-to-speech voices (empty on web builds).
    fn voices_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Vec<spec::AudioVoice>>) -> JsResult<()>;
    /// Plays an audio clip from an `http:`/`https:` URL, server path, plugin-relative file, or workspace-confined file until it ends or is stopped. Returns true if playback completed.
    fn play_file_async(&self, ctx: &mut HostCtx<'_>, src: String, opts: Option<spec::AudioPlayOptions>, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Plays in-memory audio bytes (WAV, MP3, OGG, M4A, FLAC, or raw PCM16; up to 32 MiB) without writing to the workspace. Returns true if playback completed.
    fn play_bytes_async(&self, ctx: &mut HostCtx<'_>, bytes: Vec<u8>, mime: String, opts: Option<spec::AudioPlayOptions>, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Pauses active audio clip playback started by this plugin.
    fn pause(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Resumes paused audio clip playback started by this plugin.
    fn resume(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Immediately stops any active audio clip playback started by this plugin.
    fn stop(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Sets playback gain (`0.0`..`1.0`, clamped) on the active audio clip owned by this plugin (no-op on platforms whose clip backend lacks live gain control).
    fn set_volume(&self, ctx: &mut HostCtx<'_>, volume: f64) -> JsResult<()>;
    /// Reads this plugin's active or paused clip on macOS and Windows. Returns nothing while preparing the player or when unavailable. Does not subscribe to updates.
    fn position(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::AudioPosition>>>;
    /// Moves to a position in seconds without changing play or pause. No effect when `Audio.Position` is unavailable.
    fn seek(&self, ctx: &mut HostCtx<'_>, seconds: f64) -> JsResult<()>;
    /// Sets playback speed for the current clip (1 is normal). No effect when `Audio.Position` is unavailable.
    fn set_rate(&self, ctx: &mut HostCtx<'_>, rate: f64) -> JsResult<()>;
    /// Lists available microphone input devices (empty on web builds).
    fn list_input_devices_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Vec<spec::AudioInputDevice>>) -> JsResult<()>;
}

/// Registers the contract-bound `Audio` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "StartCaptureAsync".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_SPEAK_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::audio_speak_options::decode_fields(ctx, v)).transpose()?;
        svc_0.speak_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_STOP_SPEAKING.as_str(), move |ctx, _args| {
        Ok(svc_1.stop_speaking(ctx)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_VOICES_ASYNC.as_str(), move |ctx, _args, done| {
        svc_2.voices_async(ctx, TypedCompleter::new(done))
    })?;
    let svc_3 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_PLAY_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::audio_play_options::decode_fields(ctx, v)).transpose()?;
        svc_3.play_file_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_4 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_PLAY_BYTES_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_bytes(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_opt_val(args, 2).map(|v| records::audio_play_options::decode_fields(ctx, v)).transpose()?;
        svc_4.play_bytes_async(ctx, p0, p1, p2, TypedCompleter::new(done))
    })?;
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_PAUSE.as_str(), move |ctx, _args| {
        Ok(svc_5.pause(ctx)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_RESUME.as_str(), move |ctx, _args| {
        Ok(svc_6.resume(ctx)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_STOP.as_str(), move |ctx, _args| {
        Ok(svc_7.stop(ctx)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_VOLUME.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_8.set_volume(ctx, p0)?.encode_val(ctx))
    });
    let svc_9 = Rc::clone(&svc);
    method(ctx, obj, KEY_POSITION.as_str(), move |ctx, _args| {
        Ok(svc_9.position(ctx)?.into_val(ctx))
    });
    let svc_10 = Rc::clone(&svc);
    method(ctx, obj, KEY_SEEK.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_10.seek(ctx, p0)?.encode_val(ctx))
    });
    let svc_11 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_RATE.as_str(), move |ctx, args| {
        let p0 = arg_f64(args, 0)?;
        Ok(svc_11.set_rate(ctx, p0)?.encode_val(ctx))
    });
    async_method(ctx, obj, KEY_LIST_INPUT_DEVICES_ASYNC.as_str(), move |ctx, _args, done| {
        svc.list_input_devices_async(ctx, TypedCompleter::new(done))
    })?;
    Ok(())
}
