//! `Audio` service: bidirectional audio — OS text-to-speech synthesis, voice enumeration,
//! clip & in-memory buffer playback with pause/resume, and supervised microphone capture.

use std::rc::Rc;

use opencode_plugin_runtime::audio::{Audio, AudioSource, CaptureConfig};
use opencode_plugin_runtime::bindings::{Encoded, TypedCompleter, services::audio as binding};
use opencode_plugin_runtime::js;
use opencode_plugin_spec as spec;

use super::video::{ResolvedMedia, resolve_media};
use super::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_opt_u64, arg_u64, arg_val,
    make_bytes, make_signal, spec_half, with_app,
};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::vm::Vmx;

const START_CAPTURE_JS: &str = r#"
return (function(rawStart, rawStop, takeBuf, cancelFn, recordingFn, makeLevelFn) {
  return function(opts) {
    return rawStart(opts).then(function(id) {
      if (typeof id !== "number") return null;
      const h = {
        StopAsync() { return rawStop(id).then(function(tok) { return takeBuf(tok); }); },
        Cancel() { cancelFn(id); },
        Recording() { return recordingFn(id); },
      };
      // Lazy `Level` signal so captures that never connect a VU meter allocate no signal
      // and avoid firing handlers at 20 Hz.
      Object.defineProperty(h, "Level", {
        enumerable: true,
        configurable: true,
        get() {
          const sig = makeLevelFn(id);
          Object.defineProperty(h, "Level", { value: sig, enumerable: true, writable: true, configurable: true });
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

/// Runs `f` with the active window's `&App`, or raises `err` (`"<Api> needs a window"`) without one.
fn on_window(err: &'static str, f: impl FnOnce(&App)) -> JsResult<()> {
    cx::with_app(f).ok_or_else(|| JsError::runtime(err))
}

impl AudioHost {
    /// Runs a playback control on the shared `Audio` for this plugin.
    fn player(&self, what: &str, f: impl FnOnce(&mut Audio, &str)) -> JsResult<()> {
        let plugin: &str = &self.vmx.half.id;
        with_app(what, |app| {
            let audio: &mut Audio = &mut app.plugins.shared.audio.borrow_mut();
            f(audio, plugin);
            Ok(())
        })
    }
}

impl binding::Service for AudioHost {
    fn speak_async(&self, _ctx: &mut HostCtx<'_>, text: String, opts: Option<spec::AudioSpeakOptions>, done: TypedCompleter<bool>) -> JsResult<()> {
        let (voice, rate) = opts.map_or((None, None), |o| (o.voice, o.rate));
        let (plugin, vm) = (&self.vmx.half.id, current_vm(&self.vmx));
        on_window("Audio.SpeakAsync needs a window", |app| {
            app.plugins.shared.audio.borrow_mut().speak(plugin, vm, text, voice, rate, done.into_raw());
        })
    }

    fn stop_speaking(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.player("Audio.StopSpeaking", Audio::stop_speaking)
    }

    fn voices_async(&self, _ctx: &mut HostCtx<'_>, done: TypedCompleter<Vec<spec::AudioVoice>>) -> JsResult<()> {
        on_window("Audio.VoicesAsync needs a window", |app| app.plugins.shared.audio.borrow().voices(done.into_raw()))
    }

    fn play_file_async(&self, _ctx: &mut HostCtx<'_>, src: String, opts: Option<spec::AudioPlayOptions>, done: TypedCompleter<bool>) -> JsResult<()> {
        let (volume, plugin, origin, vm) = (volume_from_opts(opts), &self.vmx.half.id, self.vmx.half.server.as_deref(), current_vm(&self.vmx));
        on_window("Audio.PlayFileAsync needs a window", |app| {
            let source = match resolve_media(app, plugin, origin, &src) {
                ResolvedMedia::Url(u) => AudioSource::Url(u),
                #[cfg(not(target_arch = "wasm32"))]
                ResolvedMedia::File(p) => AudioSource::File(p),
                #[cfg(not(target_arch = "wasm32"))]
                ResolvedMedia::AuthServer { server, path, ext } => AudioSource::AuthServer { server, path, ext },
                ResolvedMedia::Invalid(e) => AudioSource::Invalid(e),
            };
            app.plugins.shared.audio.borrow_mut().play_file(plugin, vm, source, volume, done.into_raw());
        })
    }

    fn play_bytes_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        bytes: Vec<u8>,
        mime: String,
        opts: Option<spec::AudioPlayOptions>,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        let (volume, plugin, vm) = (volume_from_opts(opts), &self.vmx.half.id, current_vm(&self.vmx));
        on_window("Audio.PlayBytesAsync needs a window", |app| {
            app.plugins.shared.audio.borrow_mut().play_bytes(plugin, vm, bytes, &mime, volume, done.into_raw());
        })
    }

    fn pause(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.player("Audio.Pause", Audio::pause)
    }

    fn resume(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.player("Audio.Resume", Audio::resume)
    }

    fn stop(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.player("Audio.Stop", Audio::stop)
    }

    fn set_volume(&self, _ctx: &mut HostCtx<'_>, volume: f64) -> JsResult<()> {
        let vol = if volume.is_finite() { (volume as f32).clamp(0.0, 1.0) } else { 1.0 };
        self.player("Audio.SetVolume", |audio, plugin| audio.set_volume(plugin, vol))
    }

    fn position(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::AudioPosition>>> {
        with_app("Audio.Position", |app| {
            Ok(app.plugins.shared.audio.borrow().position(&self.vmx.half.id).into())
        })
    }

    fn seek(&self, _ctx: &mut HostCtx<'_>, seconds: f64) -> JsResult<()> {
        self.player("Audio.Seek", |audio, plugin| audio.seek(plugin, seconds))
    }

    fn set_rate(&self, _ctx: &mut HostCtx<'_>, rate: f64) -> JsResult<()> {
        self.player("Audio.SetRate", |audio, plugin| audio.set_rate(plugin, rate as f32))
    }

    fn list_input_devices_async(&self, _ctx: &mut HostCtx<'_>, done: TypedCompleter<Vec<spec::AudioInputDevice>>) -> JsResult<()> {
        on_window("Audio.ListInputDevicesAsync needs a window", |app| {
            app.plugins.shared.audio.borrow().list_input_devices(done.into_raw());
        })
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(AudioHost { vmx: vmx.clone() }))?;

    // Reuse one StartCapture and StopCapture async fn per VM so repeated StartCaptureAsync calls
    // allocate zero new Rust closures and zero evals.
    let (v_cap, v_stop) = (vmx.clone(), vmx.clone());
    let raw_start = js::tracked_async_fn(ctx, "Audio.StartCaptureAsync", move |ctx, args, done| start_capture(ctx, args, done, &v_cap))?;
    let raw_stop = js::tracked_async_fn(ctx, "AudioCaptureHandle.StopAsync", move |ctx, args, done| stop_capture(ctx, args, done, &v_stop))?;

    let plugin_take = vmx.half.id.clone();
    let take_buf = ctx.new_local_fn("take_capture_buf", move |ctx, args| {
        let bytes = match arg_opt_u64(args, 0).map_err(|e| e.to_val(ctx))? {
            Some(tok) => with_app("AudioCaptureHandle.StopAsync", |app| {
                Ok(app.plugins.shared.audio.borrow_mut().take_capture_buffer(&plugin_take, tok).unwrap_or_default())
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
        with_app("AudioCaptureHandle.Cancel", |app| {
            app.plugins.shared.audio.borrow_mut().cancel_capture(&v_cancel.half.id, capture_id);
            Ok(Val::UNDEFINED)
        })
        .map_err(|e| e.to_val(ctx))
    });

    let plugin_rec = vmx.half.id.clone();
    let recording_fn = ctx.new_local_fn("capture_recording", move |ctx, args| {
        let capture_id = arg_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        with_app("AudioCaptureHandle.Recording", |app| Ok(Val::bool(app.plugins.shared.audio.borrow().is_capturing(&plugin_rec, capture_id))))
            .map_err(|e| e.to_val(ctx))
    });

    let v_sig = vmx.clone();
    let make_level_fn = ctx.new_local_fn("make_level_signal", move |ctx, args| {
        let capture_id = arg_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        make_signal(ctx, &v_sig, &format!("Audio.Capture.{capture_id}.Level")).map_err(|e| e.to_val(ctx))
    });

    let fns = [raw_start, raw_stop, take_buf, cancel_fn, recording_fn, make_level_fn];
    let start_fn = opencode_plugin_runtime::chunk::eval_call(ctx, "=Audio.StartCaptureAsync", START_CAPTURE_JS, &fns)?;
    ctx.obj_set(obj, binding::KEY_START_CAPTURE_ASYNC, start_fn);
    Ok(())
}

/// Active VM id from `Vmx` directly (never `half.adopted_vm`, which lags during setup/reload).
fn current_vm(vmx: &Vmx) -> Option<u64> {
    let vm = vmx.vm.get();
    (vm != 0).then_some(vm)
}

fn remove_capture_level_signal(vmx: &Vmx, capture_id: u64) {
    let name = format!("Audio.Capture.{capture_id}.Level");
    if vmx.half.remove_signal(vmx.vm.get(), &name) {
        crate::plugin_host::bump_signal_epoch();
    }
}

fn start_capture(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer, vmx: &Rc<Vmx>) -> JsResult<()> {
    vmx.half.require(spec::Capability::Microphone, "Audio.StartCaptureAsync")?;
    let raw_opts = arg_val(args, 0);
    let opts = if raw_opts.is_nullish() {
        CaptureConfig::default()
    } else {
        let spec: opencode_plugin_spec::AudioCaptureOptions =
            js::decode_data(&Data::from_val(ctx, raw_opts)).map_err(|e| JsError::runtime(format!("AudioCaptureOptions: {e}")))?;
        CaptureConfig::from_spec(spec)
    };
    let vm = current_vm(vmx);
    on_window("Audio.StartCaptureAsync needs a window", |app| {
        app.plugins.shared.audio.borrow_mut().start_capture(&vmx.half.id, vm, opts, done);
    })
}

fn stop_capture(_ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer, vmx: &Rc<Vmx>) -> JsResult<()> {
    let capture_id = arg_u64(args, 0)?;
    remove_capture_level_signal(vmx, capture_id);
    let vm = current_vm(vmx);
    on_window("AudioCaptureHandle.StopAsync needs a window", |app| {
        app.plugins.shared.audio.borrow_mut().stop_capture(&vmx.half.id, vm, capture_id, done);
    })
}

fn volume_from_opts(opts: Option<spec::AudioPlayOptions>) -> f32 {
    opts.and_then(|o| o.volume).filter(|v| v.is_finite()).map_or(1.0_f32, |v| (v as f32).clamp(0.0, 1.0))
}
