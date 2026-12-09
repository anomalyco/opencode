//! `Audio` service: bidirectional audio — OS text-to-speech synthesis, voice enumeration,
//! clip & in-memory buffer playback with pause/resume, and supervised microphone capture.

use std::rc::Rc;

use opencode_plugin_runtime::audio::{AudioSource, CaptureConfig};
use opencode_plugin_runtime::bindings::{TypedCompleter, records, services::audio as binding};
use opencode_plugin_spec as spec;

use super::video::{ResolvedMedia, resolve_media};
use super::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_opt_u64, arg_str, arg_u64,
    arg_val, async_method, bytes_of, make_bytes, make_signal, spec_half, with_app,
};
use crate::plugin_host::cx;
use crate::plugin_host::vm::Vmx;

const START_CAPTURE_JS: &str = r#"
return (function(rawStart, rawStop, takeBuf, cancelFn, recordingFn, makeLevelFn) {
  return function(opts) {
    return rawStart(opts).then(function(id) {
      if (typeof id !== "number") return null;
      const h = {
        StopAsync() {
          return rawStop(id).then(function(tok) {
            return takeBuf(tok);
          });
        },
        Cancel() {
          cancelFn(id);
        },
        Recording() {
          return recordingFn(id);
        },
      };
      // Lazy `Level` signal so captures that never connect a VU meter allocate no signal
      // and avoid firing handlers at 20 Hz.
      Object.defineProperty(h, "Level", {
        enumerable: true,
        configurable: true,
        get() {
          const sig = makeLevelFn(id);
          Object.defineProperty(h, "Level", {
            value: sig,
            enumerable: true,
            writable: true,
            configurable: true,
          });
          return sig;
        },
      });
      return h;
    });
  };
});
"#;

struct AudioHost {
    vmx: Rc<Vmx>,
}

impl binding::Service for AudioHost {
    fn speak_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        text: String,
        opts: Option<spec::AudioSpeakOptions>,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        let (voice, rate) = opts.map_or((None, None), |o| (o.voice, o.rate));
        let plugin = self.vmx.half.id.clone();
        let vm = current_vm(&self.vmx);
        cx::with_app(|app| {
            app.plugins
                .shared
                .audio
                .borrow_mut()
                .speak(&plugin, vm, text, voice, rate, done.into_raw());
        })
        .ok_or_else(|| JsError::runtime("Audio.SpeakAsync needs a window"))?;
        Ok(())
    }

    fn stop_speaking(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Audio.StopSpeaking", |app| {
            app.plugins.shared.audio.borrow_mut().stop_speaking(&self.vmx.half.id);
            Ok(())
        })
    }

    fn voices_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<Vec<spec::AudioVoice>>,
    ) -> JsResult<()> {
        cx::with_app(|app| {
            app.plugins.shared.audio.borrow().voices(done.into_raw());
        })
        .ok_or_else(|| JsError::runtime("Audio.VoicesAsync needs a window"))?;
        Ok(())
    }

    fn play_file_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        src: String,
        opts: Option<spec::AudioPlayOptions>,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        let volume = volume_from_opts(opts);
        let plugin = self.vmx.half.id.clone();
        let vm = current_vm(&self.vmx);
        cx::with_app(|app| {
            let source = match resolve_media(app, &plugin, &src) {
                ResolvedMedia::Url(u) => AudioSource::Url(u),
                #[cfg(not(target_arch = "wasm32"))]
                ResolvedMedia::File(p) => AudioSource::File(p),
                #[cfg(not(target_arch = "wasm32"))]
                ResolvedMedia::AuthServer { server, path, ext } => {
                    AudioSource::AuthServer { server, path, ext }
                }
                ResolvedMedia::Invalid(e) => AudioSource::Invalid(e),
            };
            app.plugins
                .shared
                .audio
                .borrow_mut()
                .play_file(&plugin, vm, source, volume, done.into_raw());
        })
        .ok_or_else(|| JsError::runtime("Audio.PlayFileAsync needs a window"))?;
        Ok(())
    }

    fn pause(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Audio.Pause", |app| {
            app.plugins.shared.audio.borrow_mut().pause(&self.vmx.half.id);
            Ok(())
        })
    }

    fn resume(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Audio.Resume", |app| {
            app.plugins.shared.audio.borrow_mut().resume(&self.vmx.half.id);
            Ok(())
        })
    }

    fn stop(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Audio.Stop", |app| {
            app.plugins.shared.audio.borrow_mut().stop(&self.vmx.half.id);
            Ok(())
        })
    }

    fn list_input_devices_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<Vec<spec::AudioInputDevice>>,
    ) -> JsResult<()> {
        cx::with_app(|app| {
            app.plugins.shared.audio.borrow().list_input_devices(done.into_raw());
        })
        .ok_or_else(|| JsError::runtime("Audio.ListInputDevicesAsync needs a window"))?;
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(AudioHost { vmx: vmx.clone() }))?;
    let v_bytes = vmx.clone();
    async_method(ctx, obj, binding::KEY_PLAY_BYTES_ASYNC.as_str(), move |ctx, args, done| {
        play_bytes(ctx, args, done, &v_bytes)
    })?;

    // Reuse one StartCapture and StopCapture async fn per VM so repeated StartCaptureAsync calls
    // allocate zero new Rust closures and zero evals.
    let v_cap = vmx.clone();
    let raw_start = opencode_plugin_runtime::js::tracked_async_fn(ctx, "Audio.StartCaptureAsync", move |ctx, args, done| {
        start_capture(ctx, args, done, &v_cap)
    })?;
    let v_stop = vmx.clone();
    let raw_stop = opencode_plugin_runtime::js::tracked_async_fn(ctx, "AudioCaptureHandle.StopAsync", move |ctx, args, done| {
        stop_capture(ctx, args, done, &v_stop)
    })?;

    let plugin_take = vmx.half.id.clone();
    let take_buf = ctx.new_local_fn("take_capture_buf", move |ctx, args| {
        let token = arg_opt_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        let bytes = match token {
            Some(tok) => with_app("AudioCaptureHandle.StopAsync", |app| {
                Ok(app
                    .plugins
                    .shared
                    .audio
                    .borrow_mut()
                    .take_capture_buffer(&plugin_take, tok)
                    .unwrap_or_default())
            })
            .map_err(|e| e.to_val(ctx))?,
            None => Vec::new(),
        };
        Ok(make_bytes(ctx, &bytes))
    });

    let v_cancel = vmx.clone();
    let cancel_fn = ctx.new_local_fn("cancel_capture", move |ctx, args| {
        let capture_id = arg_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        remove_capture_level_signal(&v_cancel, capture_id);
        let plugin = v_cancel.half.id.clone();
        with_app("AudioCaptureHandle.Cancel", |app| {
            app.plugins.shared.audio.borrow_mut().cancel_capture(&plugin, capture_id);
            Ok(Val::UNDEFINED)
        })
        .map_err(|e| e.to_val(ctx))
    });

    let plugin_rec = vmx.half.id.clone();
    let recording_fn = ctx.new_local_fn("capture_recording", move |ctx, args| {
        let capture_id = arg_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        with_app("AudioCaptureHandle.Recording", |app| {
            Ok(Val::bool(
                app.plugins.shared.audio.borrow().is_capturing(&plugin_rec, capture_id),
            ))
        })
        .map_err(|e| e.to_val(ctx))
    });

    let v_sig = vmx.clone();
    let make_level_fn = ctx.new_local_fn("make_level_signal", move |ctx, args| {
        let capture_id = arg_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        make_signal(ctx, &v_sig, &format!("Audio.Capture.{capture_id}.Level"))
            .map_err(|e| e.to_val(ctx))
    });

    let start_fn = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=Audio.StartCaptureAsync",
        START_CAPTURE_JS,
        &[raw_start, raw_stop, take_buf, cancel_fn, recording_fn, make_level_fn],
    )?;
    ctx.obj_set(obj, binding::KEY_START_CAPTURE_ASYNC, start_fn);
    Ok(())
}

/// Active VM id from `Vmx` directly (never `half.adopted_vm`, which lags during setup/reload).
fn current_vm(vmx: &Vmx) -> Option<u64> {
    let vm = vmx.vm.get();
    (vm != 0).then_some(vm)
}

fn remove_capture_level_signal(vmx: &Vmx, capture_id: u64) {
    vmx.half
        .signals
        .borrow_mut()
        .remove(&(vmx.vm.get(), format!("Audio.Capture.{capture_id}.Level")));
}

fn play_bytes(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer, vmx: &Rc<Vmx>) -> JsResult<()> {
    let raw = arg_val(args, 0);
    let mime = arg_str(ctx, args, 1)?;
    let bytes = bytes_of(ctx, raw)
        .ok_or_else(|| JsError::runtime("Audio.PlayBytesAsync expects a Uint8Array or string"))?;
    let opts_val = arg_val(args, 2);
    let opts = (!opts_val.is_nullish())
        .then(|| records::audio_play_options::decode_fields(ctx, opts_val))
        .transpose()?;
    let volume = volume_from_opts(opts);
    let plugin = vmx.half.id.clone();
    let vm = current_vm(vmx);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().play_bytes(&plugin, vm, bytes, &mime, volume, done);
    })
    .ok_or_else(|| JsError::runtime("Audio.PlayBytesAsync needs a window"))?;
    Ok(())
}

fn start_capture(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
    vmx: &Rc<Vmx>,
) -> JsResult<()> {
    let raw_opts = arg_val(args, 0);
    let opts = if raw_opts.is_nullish() {
        CaptureConfig::default()
    } else {
        let spec: opencode_plugin_spec::AudioCaptureOptions = Data::from_val(ctx, raw_opts)
            .decode()
            .map_err(|e| JsError::runtime(format!("AudioCaptureOptions: {e}")))?;
        CaptureConfig::from_spec(spec)
    };
    let plugin = vmx.half.id.clone();
    let vm = current_vm(vmx);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().start_capture(&plugin, vm, opts, done);
    })
    .ok_or_else(|| JsError::runtime("Audio.StartCaptureAsync needs a window"))?;
    Ok(())
}

fn stop_capture(
    _ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
    vmx: &Rc<Vmx>,
) -> JsResult<()> {
    let capture_id = arg_u64(args, 0)?;
    remove_capture_level_signal(vmx, capture_id);
    let plugin = vmx.half.id.clone();
    let vm = current_vm(vmx);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().stop_capture(&plugin, vm, capture_id, done);
    })
    .ok_or_else(|| JsError::runtime("AudioCaptureHandle.StopAsync needs a window"))?;
    Ok(())
}

fn volume_from_opts(opts: Option<spec::AudioPlayOptions>) -> f32 {
    opts.and_then(|o| o.volume)
        .filter(|v| v.is_finite())
        .map_or(1.0_f32, |v| (v as f32).clamp(0.0, 1.0))
}
