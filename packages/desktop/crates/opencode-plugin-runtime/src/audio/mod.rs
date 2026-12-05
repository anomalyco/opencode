//! Plugin bidirectional audio: clip & buffer playback, cross-platform OS text-to-speech synthesis,
//! voice enumeration, pause/resume, and supervised microphone capture (`Audio` service).
//!
//! Speech (`SpeechState`), clip playback (`PlaybackState`), and microphone capture (`CaptureState`)
//! run as explicit state machines with pure transitions (`step_speech`, `step_playback`,
//! `step_capture`), supervised cancellation on stop / plugin reload / dispose / `Drop`, and
//! zero unsafe code.

pub mod capture;
mod playback;
#[cfg(not(target_arch = "wasm32"))]
mod native;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rune::Waker;
use rune_psychoscript::{Completer, Data};

#[cfg(not(target_arch = "wasm32"))]
use playback::{ActiveClip, MimeKind, parse_audio_mime, run_playback_effect};
use playback::{PlaybackEvent, PlaybackState, SpeechEffect, SpeechEvent, SpeechState, step_playback, step_speech};

pub use capture::{CaptureConfig, CaptureDeviceInfo, CaptureLevel};
#[cfg(not(target_arch = "wasm32"))]
use capture::{
    ActiveCapture, CaptureEffect, CaptureEvent, CaptureState, PendingBuffers, encode_capture,
    list_input_devices, pcm16_bytes_to_wav, run_capture_effect, start_platform_capture, step_capture,
};
#[cfg(target_arch = "wasm32")]
use capture::{CaptureEvent, CaptureState, step_capture};
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
use native::run_linux_audio;
#[cfg(not(target_arch = "wasm32"))]
use native::{ProcCancel, list_os_voices, run_os_tts, validate_voice};

/// Maximum TTS text length accepted from a plugin (32 KiB).
const MAX_SPEAK_BYTES: usize = 32 * 1024;
/// Maximum in-memory audio payload accepted by `Audio:PlayBytesAsync` (32 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_PLAY_BYTES: usize = 32 * 1024 * 1024;


/// Resolved source for `Audio:PlayFileAsync` and `Audio:PlayBytesAsync`.
pub enum AudioSource {
    Url(String),
    #[cfg(not(target_arch = "wasm32"))]
    File(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    TempFile(opencode_kit::client::TempMediaFile),
    #[cfg(not(target_arch = "wasm32"))]
    AuthServer { server: opencode_kit::client::Server, path: String, ext: String },
    Invalid(String),
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
type PreparedTemps = Arc<Mutex<Vec<(u64, Result<opencode_kit::client::TempMediaFile, String>)>>>;
#[cfg(not(target_arch = "wasm32"))]
type StartedCaptures = Arc<Mutex<Vec<(u64, Result<ActiveCapture, String>)>>>;

/// Window-scoped bidirectional audio controller shared by plugins (TTS, clip/buffer playback,
/// voice listing, pause/resume, and supervised microphone capture).
#[derive(Default)]
pub struct Audio {
    #[cfg(not(target_arch = "wasm32"))]
    waker: Option<Waker>,
    #[cfg(not(target_arch = "wasm32"))]
    next_id: u64,
    speech: SpeechState,
    playback: PlaybackState,
    capture: CaptureState,
    #[cfg(not(target_arch = "wasm32"))]
    done_speech: Arc<Mutex<Vec<u64>>>,
    #[cfg(not(target_arch = "wasm32"))]
    done_playback: Arc<Mutex<Vec<u64>>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    prepared_temps: PreparedTemps,
    #[cfg(not(target_arch = "wasm32"))]
    started_captures: StartedCaptures,
    #[cfg(not(target_arch = "wasm32"))]
    pending_buffers: Arc<Mutex<PendingBuffers>>,
    #[cfg(not(target_arch = "wasm32"))]
    has_pending: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    level_updates: Vec<CaptureLevel>,
}

#[cfg(not(target_arch = "wasm32"))]
fn push_signal<T>(queue: &Mutex<Vec<T>>, flag: &AtomicBool, item: T) {
    let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
    g.push(item);
    flag.store(true, Ordering::Release);
}

impl Drop for Audio {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let SpeechEffect::Cancel(cancel) = step_speech(&mut self.speech, SpeechEvent::StopAll) {
                cancel.cancel();
            }
            run_playback_effect(step_playback(&mut self.playback, PlaybackEvent::StopAll));
            run_capture_effect(step_capture(&mut self.capture, CaptureEvent::StopAll));
            self.pending_buffers.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
}

impl Audio {
    pub fn start(&mut self, waker: Waker) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.waker = Some(waker);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = waker;
    }

    /// Whether `plugin` currently owns active TTS speech, clip playback, or microphone capture.
    pub fn is_busy_for(&self, plugin: &str) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = plugin;
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let speech = matches!(&self.speech, SpeechState::Speaking { plugin: p, .. } if p == plugin);
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            let play = matches!(
                &self.playback,
                PlaybackState::Playing { plugin: p, .. } | PlaybackState::Paused { plugin: p, .. } if p == plugin
            );
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let play = matches!(&self.playback, PlaybackState::Playing { plugin: p, .. } if p == plugin);
            let cap = matches!(
                &self.capture,
                CaptureState::Starting { plugin: p, .. }
                    | CaptureState::Capturing { plugin: p, .. }
                    | CaptureState::Stopped { plugin: p, .. }
                    if p == plugin
            );
            speech || play || cap
        }
    }

    pub fn speak(&mut self, plugin: &str, vm: Option<u64>, text: String, voice: Option<String>, rate: Option<f64>, done: Completer) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            done.complete(Data::Bool(true));
            return;
        }
        if trimmed.len() > MAX_SPEAK_BYTES {
            done.complete(Data::Bool(false));
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, voice, rate);
            done.complete(Data::Bool(false));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let clean_voice = match voice.as_deref() {
                None => None,
                Some(raw) => match validate_voice(raw) {
                    Some(valid) => Some(valid.to_owned()),
                    None => {
                        done.complete(Data::Bool(false));
                        return;
                    }
                },
            };
            self.next_id += 1;
            let id = self.next_id;
            let cancel = ProcCancel::new(done);
            if let SpeechEffect::Cancel(prev) = step_speech(
                &mut self.speech,
                SpeechEvent::Start { id, plugin: plugin.to_owned(), vm, cancel: cancel.clone() },
            ) {
                prev.cancel();
            }
            let finished = self.done_speech.clone();
            let has_pending = self.has_pending.clone();
            let waker = self.waker.clone();
            let text = trimmed.to_owned();
            let worker_cancel = cancel.clone();
            if rune::task::spawn("plugin-audio-tts", move || {
                let ok = run_os_tts(&text, clean_voice.as_deref(), rate, &worker_cancel);
                worker_cancel.complete(ok);
                push_signal(&finished, &has_pending, id);
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
            {
                let _ = step_speech(&mut self.speech, SpeechEvent::Finished { id });
                cancel.complete(false);
            }
        }
    }

    pub fn stop_speaking(&mut self, plugin: &str) {
        let eff = step_speech(&mut self.speech, SpeechEvent::StopOwned { plugin: plugin.to_owned() });
        match eff {
            #[cfg(not(target_arch = "wasm32"))]
            SpeechEffect::Cancel(cancel) => cancel.cancel(),
            SpeechEffect::None => {}
        }
    }

    /// Lists installed OS TTS voices off the UI thread (`Audio:VoicesAsync`).
    pub fn voices(&self, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        {
            done.complete(Data::List(Vec::new()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let waker = self.waker.clone();
            let slot = Arc::new(Mutex::new(Some(done)));
            let worker_slot = slot.clone();
            if rune::task::spawn("plugin-audio-voices", move || {
                let list = list_os_voices()
                    .into_iter()
                    .map(|v| {
                        let mut m = BTreeMap::new();
                        m.insert("id".to_owned(), Data::String(v.id));
                        m.insert("name".to_owned(), Data::String(v.name));
                        m.insert("locale".to_owned(), Data::String(v.locale));
                        Data::Map(m)
                    })
                    .collect();
                if let Some(c) = worker_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    c.complete(Data::List(list));
                }
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
                && let Some(c) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                c.complete(Data::List(Vec::new()));
            }
        }
    }

    pub fn play_file(&mut self, plugin: &str, vm: Option<u64>, source: AudioSource, volume: f32, done: Completer) {
        if matches!(source, AudioSource::Invalid(_)) {
            done.complete(Data::Bool(false));
            return;
        }
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, source, volume);
            done.complete(Data::Bool(false));
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            self.next_id += 1;
            let id = self.next_id;
            let clip = match source {
                AudioSource::Url(url) => {
                    let player = rune::Player::audio(rune::MediaSource::Url(url));
                    self.start_player(&player, volume);
                    ActiveClip::Player { player, done: Some(done), _temp: None }
                }
                AudioSource::File(path) => {
                    let player = rune::Player::audio(rune::MediaSource::File(path));
                    self.start_player(&player, volume);
                    ActiveClip::Player { player, done: Some(done), _temp: None }
                }
                AudioSource::TempFile(temp) => match temp.path_str().map(PathBuf::from) {
                    Some(path) => {
                        let player = rune::Player::audio(rune::MediaSource::File(path));
                        self.start_player(&player, volume);
                        ActiveClip::Player { player, done: Some(done), _temp: Some(temp) }
                    }
                    None => {
                        done.complete(Data::Bool(false));
                        return;
                    }
                },
                AudioSource::AuthServer { server, path, ext } => {
                    let temps = self.prepared_temps.clone();
                    let has_pending = self.has_pending.clone();
                    let waker = self.waker.clone();
                    if rune::task::spawn("plugin-audio-download", move || {
                        let res = server.download_audio_temp(&path, &ext);
                        push_signal(&temps, &has_pending, (id, res));
                        if let Some(w) = waker {
                            w();
                        }
                    })
                    .is_err()
                    {
                        done.complete(Data::Bool(false));
                        return;
                    }
                    ActiveClip::Preparing { volume, paused: false, done: Some(done) }
                }
                AudioSource::Invalid(_) => unreachable!(),
            };
            let eff = step_playback(&mut self.playback, PlaybackEvent::Start { id, plugin: plugin.to_owned(), vm, clip });
            run_playback_effect(eff);
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
        {
            self.next_id += 1;
            let id = self.next_id;
            let cancel = ProcCancel::new(done);
            let eff = step_playback(
                &mut self.playback,
                PlaybackEvent::Start { id, plugin: plugin.to_owned(), vm, clip: ActiveClip::Subprocess { cancel: cancel.clone() } },
            );
            run_playback_effect(eff);
            let finished = self.done_playback.clone();
            let has_pending = self.has_pending.clone();
            let waker = self.waker.clone();
            let worker_cancel = cancel.clone();
            if rune::task::spawn("plugin-audio-play", move || {
                let ok = run_linux_audio(source, volume, &worker_cancel);
                worker_cancel.complete(ok);
                push_signal(&finished, &has_pending, id);
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
            {
                let _ = step_playback(&mut self.playback, PlaybackEvent::Finished { id });
                cancel.complete(false);
            }
        }
    }

    /// Plays in-memory audio bytes (up to 32 MiB) via a supervised owner-only `TempMediaFile`.
    pub fn play_bytes(&mut self, plugin: &str, vm: Option<u64>, bytes: Vec<u8>, mime: &str, volume: f32, done: Completer) {
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, bytes, mime, volume);
            done.complete(Data::Bool(false));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(kind) = parse_audio_mime(mime) else {
                done.complete(Data::Bool(false));
                return;
            };
            let max_bytes = match kind {
                MimeKind::Ext(_) => MAX_PLAY_BYTES,
                MimeKind::Pcm16 { .. } => MAX_PLAY_BYTES.saturating_sub(44),
            };
            if bytes.is_empty() || bytes.len() > max_bytes {
                done.complete(Data::Bool(false));
                return;
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            {
                self.next_id += 1;
                let id = self.next_id;
                let temps = self.prepared_temps.clone();
                let has_pending = self.has_pending.clone();
                let waker = self.waker.clone();
                if rune::task::spawn("plugin-audio-bytes", move || {
                    let res = match kind {
                        MimeKind::Ext(ext) => opencode_kit::client::TempMediaFile::from_audio_bytes(&bytes, ext),
                        MimeKind::Pcm16 { sample_rate, channels } => {
                            let wav = pcm16_bytes_to_wav(&bytes, sample_rate, channels);
                            opencode_kit::client::TempMediaFile::from_audio_bytes(&wav, "wav")
                        }
                    };
                    push_signal(&temps, &has_pending, (id, res));
                    if let Some(w) = waker {
                        w();
                    }
                })
                .is_err()
                {
                    done.complete(Data::Bool(false));
                    return;
                }
                let eff = step_playback(
                    &mut self.playback,
                    PlaybackEvent::Start { id, plugin: plugin.to_owned(), vm, clip: ActiveClip::Preparing { volume, paused: false, done: Some(done) } },
                );
                run_playback_effect(eff);
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                self.next_id += 1;
                let id = self.next_id;
                let cancel = ProcCancel::new(done);
                let eff = step_playback(
                    &mut self.playback,
                    PlaybackEvent::Start { id, plugin: plugin.to_owned(), vm, clip: ActiveClip::Subprocess { cancel: cancel.clone() } },
                );
                run_playback_effect(eff);
                let finished = self.done_playback.clone();
                let has_pending = self.has_pending.clone();
                let waker = self.waker.clone();
                let worker_cancel = cancel.clone();
                if rune::task::spawn("plugin-audio-bytes-linux", move || {
                    let temp = match kind {
                        MimeKind::Ext(ext) => opencode_kit::client::TempMediaFile::from_audio_bytes(&bytes, ext),
                        MimeKind::Pcm16 { sample_rate, channels } => {
                            let wav = pcm16_bytes_to_wav(&bytes, sample_rate, channels);
                            opencode_kit::client::TempMediaFile::from_audio_bytes(&wav, "wav")
                        }
                    };
                    let ok = match temp {
                        Ok(t) => run_linux_audio(AudioSource::TempFile(t), volume, &worker_cancel),
                        Err(_) => false,
                    };
                    worker_cancel.complete(ok);
                    push_signal(&finished, &has_pending, id);
                    if let Some(w) = waker {
                        w();
                    }
                })
                .is_err()
                {
                    let _ = step_playback(&mut self.playback, PlaybackEvent::Finished { id });
                    cancel.complete(false);
                }
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn start_player(&self, player: &rune::Player, volume: f32) {
        if let Some(w) = self.waker.clone() {
            player.set_waker(w);
        }
        player.set_muted(false);
        player.set_looping(false);
        player.set_volume(volume);
        player.play();
    }

    pub fn pause(&mut self, plugin: &str) {
        let eff = step_playback(&mut self.playback, PlaybackEvent::PauseOwned { plugin: plugin.to_owned() });
        #[cfg(not(target_arch = "wasm32"))]
        run_playback_effect(eff);
        #[cfg(target_arch = "wasm32")]
        let _ = eff;
    }

    pub fn resume(&mut self, plugin: &str) {
        let eff = step_playback(&mut self.playback, PlaybackEvent::ResumeOwned { plugin: plugin.to_owned() });
        #[cfg(not(target_arch = "wasm32"))]
        run_playback_effect(eff);
        #[cfg(target_arch = "wasm32")]
        let _ = eff;
    }

    pub fn stop(&mut self, plugin: &str) {
        let eff = step_playback(&mut self.playback, PlaybackEvent::StopOwned { plugin: plugin.to_owned() });
        #[cfg(not(target_arch = "wasm32"))]
        run_playback_effect(eff);
        #[cfg(target_arch = "wasm32")]
        let _ = eff;
    }

    /// Lists available microphone input devices off the UI thread (`Audio:ListInputDevicesAsync`).
    pub fn list_input_devices(&self, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        {
            done.complete(Data::List(Vec::new()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let waker = self.waker.clone();
            let slot = Arc::new(Mutex::new(Some(done)));
            let worker_slot = slot.clone();
            if rune::task::spawn("plugin-audio-devices", move || {
                let list = list_input_devices()
                    .into_iter()
                    .map(|d| {
                        let mut m = BTreeMap::new();
                        m.insert("id".to_owned(), Data::String(d.id));
                        m.insert("name".to_owned(), Data::String(d.name));
                        m.insert("isDefault".to_owned(), Data::Bool(d.is_default));
                        Data::Map(m)
                    })
                    .collect();
                if let Some(c) = worker_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    c.complete(Data::List(list));
                }
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
                && let Some(c) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                c.complete(Data::List(Vec::new()));
            }
        }
    }

    /// Begins supervised microphone capture off the UI thread (`Audio:StartCaptureAsync`).
    pub fn start_capture(&mut self, plugin: &str, vm: Option<u64>, opts: CaptureConfig, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, opts);
            done.complete(Data::Nil);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.next_id += 1;
            let id = self.next_id;
            let cancel = Arc::new(AtomicBool::new(false));
            let eff = step_capture(
                &mut self.capture,
                CaptureEvent::BeginStart {
                    id,
                    plugin: plugin.to_owned(),
                    vm,
                    opts: opts.clone(),
                    cancel: cancel.clone(),
                    started_done: done,
                },
            );
            if matches!(eff, CaptureEffect::RejectStart(_)) {
                run_capture_effect(eff);
                return;
            }
            run_capture_effect(eff);
            let started = self.started_captures.clone();
            let has_pending = self.has_pending.clone();
            let waker = self.waker.clone();
            let cap_waker = self.waker.clone();
            if rune::task::spawn("plugin-audio-cap-init", move || {
                let res = start_platform_capture(opts, cancel, cap_waker);
                push_signal(&started, &has_pending, (id, res));
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
            {
                let eff = step_capture(
                    &mut self.capture,
                    CaptureEvent::Started { id, session: Err("failed to spawn capture worker".to_owned()) },
                );
                run_capture_effect(eff);
            }
        }
    }

    /// Stops capture `capture_id` owned by `plugin` and completes `done` with a buffer token.
    pub fn stop_capture(&mut self, plugin: &str, vm: Option<u64>, capture_id: u64, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, capture_id);
            done.complete(Data::Nil);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let eff = step_capture(&mut self.capture, CaptureEvent::StopOwned { plugin: plugin.to_owned(), capture_id });
            match eff {
                CaptureEffect::Encode { samples, opts } => {
                    self.next_id += 1;
                    let token = self.next_id;
                    let buffers = self.pending_buffers.clone();
                    let waker = self.waker.clone();
                    let owner = plugin.to_owned();
                    let done_slot = Arc::new(Mutex::new(Some(done)));
                    let worker_done = done_slot.clone();
                    if rune::task::spawn("plugin-audio-encode", move || {
                        let bytes = encode_capture(&samples, &opts);
                        buffers.lock().unwrap_or_else(|e| e.into_inner()).insert(token, owner, vm, bytes);
                        if let Some(c) = worker_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            c.complete(Data::Integer(token as i64));
                        }
                        if let Some(w) = waker {
                            w();
                        }
                    })
                    .is_err()
                        && let Some(c) = done_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                    {
                        c.complete(Data::Nil);
                    }
                }
                other => {
                    run_capture_effect(other);
                    done.complete(Data::Nil);
                }
            }
        }
    }

    /// Retrieves and removes an encoded capture buffer queued by [`stop_capture`].
    pub fn take_capture_buffer(&mut self, plugin: &str, token: u64) -> Option<Vec<u8>> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, token);
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pending_buffers.lock().unwrap_or_else(|e| e.into_inner()).take(plugin, token)
        }
    }

    pub fn cancel_capture(&mut self, plugin: &str, capture_id: u64) {
        let eff = step_capture(&mut self.capture, CaptureEvent::CancelOwned { plugin: plugin.to_owned(), capture_id });
        #[cfg(not(target_arch = "wasm32"))]
        run_capture_effect(eff);
        #[cfg(target_arch = "wasm32")]
        let _ = eff;
    }

    pub fn is_capturing(&self, plugin: &str, capture_id: u64) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, capture_id);
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(
                &self.capture,
                CaptureState::Capturing { id, plugin: p, session, .. }
                    if *id == capture_id && p == plugin && !session.is_ended()
            )
        }
    }

    /// Drains live normalized RMS level updates emitted since the previous poll.
    pub fn take_level_updates(&mut self) -> Vec<CaptureLevel> {
        #[cfg(target_arch = "wasm32")]
        {
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::mem::take(&mut self.level_updates)
        }
    }

    pub fn reap_vm(&mut self, plugin: &str, keep_vm: Option<u64>) {
        match step_speech(&mut self.speech, SpeechEvent::StopPlugin { plugin: plugin.to_owned(), keep_vm }) {
            #[cfg(not(target_arch = "wasm32"))]
            SpeechEffect::Cancel(cancel) => cancel.cancel(),
            SpeechEffect::None => {}
        }
        let eff = step_playback(&mut self.playback, PlaybackEvent::StopPlugin { plugin: plugin.to_owned(), keep_vm });
        #[cfg(not(target_arch = "wasm32"))]
        run_playback_effect(eff);
        #[cfg(target_arch = "wasm32")]
        let _ = eff;
        let cap_eff = step_capture(&mut self.capture, CaptureEvent::StopPlugin { plugin: plugin.to_owned(), keep_vm });
        #[cfg(not(target_arch = "wasm32"))]
        {
            run_capture_effect(cap_eff);
            self.pending_buffers.lock().unwrap_or_else(|e| e.into_inner()).reap(plugin, keep_vm);
            self.level_updates.retain(|u| !(u.plugin == plugin && u.vm != keep_vm));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = cap_eff;
    }

    pub fn forget(&mut self, plugin: &str) {
        self.reap_vm(plugin, None);
    }

    /// Polls active audio playback, speech, and microphone capture via explicit state transitions.
    pub fn poll(&mut self) -> bool {
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut changed = false;
        #[cfg(not(target_arch = "wasm32"))]
        let pending = self.has_pending.load(Ordering::Acquire)
            && self.has_pending.swap(false, Ordering::AcqRel);
        #[cfg(not(target_arch = "wasm32"))]
        {
            if pending {
                for id in std::mem::take(&mut *self.done_speech.lock().unwrap_or_else(|e| e.into_inner())) {
                    let _ = step_speech(&mut self.speech, SpeechEvent::Finished { id });
                    changed = true;
                }
                for id in std::mem::take(&mut *self.done_playback.lock().unwrap_or_else(|e| e.into_inner())) {
                    let _ = step_playback(&mut self.playback, PlaybackEvent::Finished { id });
                    changed = true;
                }
                let landed_caps = std::mem::take(&mut *self.started_captures.lock().unwrap_or_else(|e| e.into_inner()));
                for (id, session) in landed_caps {
                    let eff = step_capture(&mut self.capture, CaptureEvent::Started { id, session });
                    run_capture_effect(eff);
                    changed = true;
                }
            }
            let mut auto_stop_id = None;
            if let CaptureState::Capturing { id, plugin, vm, session, .. } = &self.capture {
                if let Some(level) = session.take_level() {
                    self.level_updates.push(CaptureLevel {
                        plugin: plugin.clone(),
                        vm: *vm,
                        capture_id: *id,
                        level,
                    });
                }
                if session.is_ended() {
                    auto_stop_id = Some(*id);
                }
            }
            if let Some(id) = auto_stop_id {
                let eff = step_capture(&mut self.capture, CaptureEvent::AutoStopped { id });
                run_capture_effect(eff);
                changed = true;
            }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if pending {
                let landed = std::mem::take(&mut *self.prepared_temps.lock().unwrap_or_else(|e| e.into_inner()));
                for (id, result) in landed {
                    let waker = self.waker.clone();
                    let eff = step_playback(&mut self.playback, PlaybackEvent::TempReady { id, result, waker });
                    run_playback_effect(eff);
                    changed = true;
                }
            }
            let settled = match &self.playback {
                PlaybackState::Playing { id, clip: ActiveClip::Player { player, .. }, .. }
                | PlaybackState::Paused { id, clip: ActiveClip::Player { player, .. }, .. } => match player.state() {
                    rune::PlayerState::Ended => Some((*id, true)),
                    rune::PlayerState::Failed(_) => Some((*id, false)),
                    _ => None,
                },
                _ => None,
            };
            if let Some((id, ok)) = settled {
                let eff = step_playback(&mut self.playback, PlaybackEvent::PlayerSettled { id, ok });
                run_playback_effect(eff);
                changed = true;
            }
        }
        changed
    }
}
