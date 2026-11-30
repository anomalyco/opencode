//! `Audio` service: bidirectional audio — OS text-to-speech synthesis, voice enumeration,
//! clip & in-memory buffer playback with pause/resume, and supervised microphone capture.

use std::rc::Rc;

use mlua::{FromLua, FromLuaMulti, Function, Lua, MultiValue, Table, Value};
use opencode_plugin_runtime::audio::{AudioSource, CaptureConfig};
use rune_luau::{Completer, Data, Host};

use super::video::{ResolvedMedia, resolve_media};
use super::{async_method, method, signal, with_app};
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    async_method(lua, vmx, t, "SpeakAsync", "Audio.SpeakAsync")?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "StopSpeaking", move |_, ()| {
        with_app("Audio:StopSpeaking", |app| {
            app.plugins.shared.audio.borrow_mut().stop_speaking(&plugin);
            Ok(())
        })
    })?;
    async_method(lua, vmx, t, "VoicesAsync", "Audio.VoicesAsync")?;
    async_method(lua, vmx, t, "PlayFileAsync", "Audio.PlayFileAsync")?;
    async_method(lua, vmx, t, "PlayBytesAsync", "Audio.PlayBytesAsync")?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "Pause", move |_, ()| {
        with_app("Audio:Pause", |app| {
            app.plugins.shared.audio.borrow_mut().pause(&plugin);
            Ok(())
        })
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "Resume", move |_, ()| {
        with_app("Audio:Resume", |app| {
            app.plugins.shared.audio.borrow_mut().resume(&plugin);
            Ok(())
        })
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "Stop", move |_, ()| {
        with_app("Audio:Stop", |app| {
            app.plugins.shared.audio.borrow_mut().stop(&plugin);
            Ok(())
        })
    })?;
    async_method(lua, vmx, t, "ListInputDevicesAsync", "Audio.ListInputDevicesAsync")?;
    let raw_start: Function = vmx.asyncs.raw_get("Audio.StartCaptureAsync")?;
    let vmx_handle = vmx.clone();
    let make_handle = lua.create_function(move |lua, capture_id: u64| build_capture_handle(lua, &vmx_handle, capture_id))?;
    let start_fn: Function = opencode_plugin_runtime::chunk::load(
        lua,
        "local raw, mk = ... return function(_self, opts) local id = raw(opts) if type(id) ~= 'number' then return nil end return mk(id) end",
    )
    .set_name("=Audio:StartCaptureAsync")
    .call((raw_start, make_handle))?;
    t.raw_set("StartCaptureAsync", start_fn)
}

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let speak_half = half.clone();
    t.raw_set(
        "Audio.SpeakAsync",
        host.async_function("Audio:SpeakAsync", move |lua, a, done| speak(lua, a, done, &speak_half))?,
    )?;
    t.raw_set(
        "Audio.VoicesAsync",
        host.async_function("Audio:VoicesAsync", move |_, _, done| voices(done))?,
    )?;
    let play_half = half.clone();
    t.raw_set(
        "Audio.PlayFileAsync",
        host.async_function("Audio:PlayFileAsync", move |lua, a, done| play_file(lua, a, done, &play_half))?,
    )?;
    let bytes_half = half.clone();
    t.raw_set(
        "Audio.PlayBytesAsync",
        host.async_function("Audio:PlayBytesAsync", move |lua, a, done| play_bytes(lua, a, done, &bytes_half))?,
    )?;
    t.raw_set(
        "Audio.ListInputDevicesAsync",
        host.async_function("Audio:ListInputDevicesAsync", move |_, _, done| list_input_devices(done))?,
    )?;
    let cap_half = half.clone();
    t.raw_set(
        "Audio.StartCaptureAsync",
        host.async_function("Audio:StartCaptureAsync", move |lua, a, done| start_capture(lua, a, done, &cap_half))?,
    )?;
    let stop_half = half.clone();
    t.raw_set(
        "Audio.CaptureStopAsync",
        host.async_function("AudioCaptureHandle:StopAsync", move |lua, a, done| stop_capture(lua, a, done, &stop_half))?,
    )
}

/// Active VM id from `Vmx` directly (never `half.adopted_vm`, which lags during setup/reload).
fn current_vm(lua: &Lua) -> Option<u64> {
    lua.app_data_ref::<Rc<Vmx>>().map(|v| v.vm.get()).filter(|&vm| vm != 0)
}

fn bytes_of(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Buffer(b) => Some(b.to_vec()),
        Value::String(s) => Some(s.as_bytes().to_vec()),
        _ => None,
    }
}

fn build_capture_handle(lua: &Lua, vmx: &Rc<Vmx>, capture_id: u64) -> mlua::Result<Table> {
    let h = lua.create_table()?;
    let raw_stop: Function = vmx.asyncs.raw_get("Audio.CaptureStopAsync")?;
    let plugin_take = vmx.half.id.clone();
    let take_buf = lua.create_function(move |lua, token: Option<u64>| {
        let bytes = match token {
            Some(tok) => with_app("AudioCaptureHandle:StopAsync", |app| {
                Ok(app.plugins.shared.audio.borrow_mut().take_capture_buffer(&plugin_take, tok).unwrap_or_default())
            })?,
            None => Vec::new(),
        };
        Ok(Value::Buffer(lua.create_buffer(&bytes)?))
    })?;
    let stop_fn: Function = opencode_plugin_runtime::chunk::load(
        lua,
        "local raw, take, id = ... return function(_self) local tok = raw(id) return take(tok) end",
    )
    .set_name("=AudioCaptureHandle:StopAsync")
    .call((raw_stop, take_buf, capture_id))?;
    h.raw_set("StopAsync", stop_fn)?;

    let plugin_cancel = vmx.half.id.clone();
    method(lua, &h, "Cancel", move |_, ()| {
        with_app("AudioCaptureHandle:Cancel", |app| {
            app.plugins.shared.audio.borrow_mut().cancel_capture(&plugin_cancel, capture_id);
            Ok(())
        })
    })?;

    let plugin_rec = vmx.half.id.clone();
    method(lua, &h, "Recording", move |_, ()| {
        with_app("AudioCaptureHandle:Recording", |app| {
            Ok(app.plugins.shared.audio.borrow().is_capturing(&plugin_rec, capture_id))
        })
    })?;

    // Lazy `Level` signal so captures that never connect a VU meter allocate no signal
    // and avoid firing Luau handlers at 20 Hz.
    let v_sig = vmx.clone();
    let mt = lua.create_table()?;
    mt.raw_set(
        "__index",
        lua.create_function(move |lua, (tbl, key): (Table, String)| {
            if key != "Level" {
                return Ok(Value::Nil);
            }
            let s = signal(lua, &v_sig, &format!("Audio.Capture.{capture_id}.Level"))?;
            tbl.raw_set("Level", &s)?;
            Ok(s)
        })?,
    )?;
    h.set_metatable(Some(mt))?;
    Ok(h)
}

fn speak(lua: &Lua, a: MultiValue, done: Completer, half: &Rc<Half>) -> mlua::Result<()> {
    let (text, opts): (String, Option<Value>) = FromLuaMulti::from_lua_multi(a, lua)?;
    let (mut voice, mut rate) = (None, None);
    if let Some(opts) = opts
        && !opts.is_nil()
    {
        let data = Data::from_lua(opts, lua)?;
        voice = data.get("voice").as_str().map(str::to_owned);
        rate = data.get("rate").as_f64();
    }
    let plugin = half.id.clone();
    let vm = current_vm(lua);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().speak(&plugin, vm, text, voice, rate, done);
    })
    .ok_or_else(|| mlua::Error::runtime("Audio:SpeakAsync needs a window"))?;
    Ok(())
}

fn voices(done: Completer) -> mlua::Result<()> {
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow().voices(done);
    })
    .ok_or_else(|| mlua::Error::runtime("Audio:VoicesAsync needs a window"))?;
    Ok(())
}

fn play_file(lua: &Lua, a: MultiValue, done: Completer, half: &Rc<Half>) -> mlua::Result<()> {
    let (src, opts): (String, Option<Value>) = FromLuaMulti::from_lua_multi(a, lua)?;
    let volume = parse_volume(lua, opts)?;
    let plugin = half.id.clone();
    let vm = current_vm(lua);
    cx::with_app(|app| {
        let source = match resolve_media(app, &plugin, &src) {
            ResolvedMedia::Url(u) => AudioSource::Url(u),
            #[cfg(not(target_arch = "wasm32"))]
            ResolvedMedia::File(p) => AudioSource::File(p),
            #[cfg(not(target_arch = "wasm32"))]
            ResolvedMedia::AuthServer { server, path, ext } => AudioSource::AuthServer { server, path, ext },
            ResolvedMedia::Invalid(e) => AudioSource::Invalid(e),
        };
        app.plugins.shared.audio.borrow_mut().play_file(&plugin, vm, source, volume, done);
    })
    .ok_or_else(|| mlua::Error::runtime("Audio:PlayFileAsync needs a window"))?;
    Ok(())
}

fn play_bytes(lua: &Lua, a: MultiValue, done: Completer, half: &Rc<Half>) -> mlua::Result<()> {
    let (raw, mime, opts): (Value, String, Option<Value>) = FromLuaMulti::from_lua_multi(a, lua)?;
    let bytes = bytes_of(&raw).ok_or_else(|| mlua::Error::runtime("Audio:PlayBytesAsync expects a buffer or string"))?;
    let volume = parse_volume(lua, opts)?;
    let plugin = half.id.clone();
    let vm = current_vm(lua);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().play_bytes(&plugin, vm, bytes, &mime, volume, done);
    })
    .ok_or_else(|| mlua::Error::runtime("Audio:PlayBytesAsync needs a window"))?;
    Ok(())
}

fn list_input_devices(done: Completer) -> mlua::Result<()> {
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow().list_input_devices(done);
    })
    .ok_or_else(|| mlua::Error::runtime("Audio:ListInputDevicesAsync needs a window"))?;
    Ok(())
}

fn start_capture(lua: &Lua, a: MultiValue, done: Completer, half: &Rc<Half>) -> mlua::Result<()> {
    let (raw_opts,): (Option<Value>,) = FromLuaMulti::from_lua_multi(a, lua)?;
    let opts = match raw_opts {
        Some(v) if !v.is_nil() => {
            let spec: opencode_plugin_spec::AudioCaptureOptions = Data::from_lua(v, lua)?
                .decode()
                .map_err(|e| mlua::Error::runtime(format!("AudioCaptureOptions: {e}")))?;
            CaptureConfig::from_spec(spec)
        }
        _ => CaptureConfig::default(),
    };
    let plugin = half.id.clone();
    let vm = current_vm(lua);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().start_capture(&plugin, vm, opts, done);
    })
    .ok_or_else(|| mlua::Error::runtime("Audio:StartCaptureAsync needs a window"))?;
    Ok(())
}

fn stop_capture(lua: &Lua, a: MultiValue, done: Completer, half: &Rc<Half>) -> mlua::Result<()> {
    let (capture_id,): (u64,) = FromLuaMulti::from_lua_multi(a, lua)?;
    let plugin = half.id.clone();
    let vm = current_vm(lua);
    cx::with_app(|app| {
        app.plugins.shared.audio.borrow_mut().stop_capture(&plugin, vm, capture_id, done);
    })
    .ok_or_else(|| mlua::Error::runtime("AudioCaptureHandle:StopAsync needs a window"))?;
    Ok(())
}

fn parse_volume(lua: &Lua, opts: Option<Value>) -> mlua::Result<f32> {
    let mut volume = 1.0_f32;
    if let Some(opts) = opts
        && !opts.is_nil()
    {
        let data = Data::from_lua(opts, lua)?;
        if let Some(v) = data.get("volume").as_f64().filter(|v| v.is_finite()) {
            volume = (v as f32).clamp(0.0, 1.0);
        }
    }
    Ok(volume)
}
