//! Plugin bidirectional audio: clip & buffer playback, cross-platform OS text-to-speech synthesis,
//! voice enumeration, pause/resume, and supervised microphone capture (`Audio` service).
//!
//! Speech (`SpeechState`), clip playback (`PlaybackState`), and microphone capture (`CaptureState`)
//! run as explicit state machines with pure transitions (`step_speech`, `step_playback`,
//! `step_capture`), supervised cancellation on stop / plugin reload / dispose / `Drop`, and
//! zero unsafe code.

pub mod capture;
#[cfg(not(target_arch = "wasm32"))]
mod clips;
#[cfg(not(target_arch = "wasm32"))]
mod microphone;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
mod playback;

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rune::Waker;
use rune_psychoscript::{Completer, Data};

#[cfg(not(target_arch = "wasm32"))]
use playback::run_playback_effect;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use playback::{ActiveClip, TempReadyPayload};
#[cfg(not(target_arch = "wasm32"))]
use playback::{PlaybackEvent, PlaybackState, SpeechEffect, SpeechEvent, SpeechState, step_playback, step_speech};

#[cfg(not(target_arch = "wasm32"))]
pub use capture::CaptureDeviceInfo;
pub use capture::{CaptureConfig, CaptureLevel};
#[cfg(not(target_arch = "wasm32"))]
use capture::{ActiveCapture, CaptureEvent, CaptureState, PendingBuffers, run_capture_effect, step_capture};
#[cfg(not(target_arch = "wasm32"))]
use native::{ProcCancel, list_os_voices, run_os_tts, validate_voice};

/// Maximum TTS text length accepted from a plugin (32 KiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_SPEAK_BYTES: usize = 32 * 1024;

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
    #[cfg(not(target_arch = "wasm32"))]
    speech: SpeechState,
    #[cfg(not(target_arch = "wasm32"))]
    playback: PlaybackState,
    #[cfg(not(target_arch = "wasm32"))]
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

impl Audio {
    /// Only the plugin that started the clip can inspect or control its timeline.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn owned_player(&self, owner: &str) -> Option<&rune::Player> {
        match &self.playback {
            PlaybackState::Playing { plugin, clip: ActiveClip::Player { player, .. }, .. }
            | PlaybackState::Paused { plugin, clip: ActiveClip::Player { player, .. }, .. }
                if plugin == owner => Some(player),
            _ => None,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn owned_player(&self, _owner: &str) -> Option<&rune::Player> {
        None
    }

    pub fn position(&self, plugin: &str) -> Option<opencode_plugin_spec::AudioPosition> {
        let player = self.owned_player(plugin)?;
        Some(opencode_plugin_spec::AudioPosition {
            time: player.time(),
            duration: player.duration().unwrap_or_default(),
            rate: f64::from(player.rate()),
        })
    }

    pub fn seek(&self, plugin: &str, seconds: f64) {
        if seconds.is_finite() && let Some(player) = self.owned_player(plugin) {
            player.seek(seconds);
        }
    }

    pub fn set_rate(&self, plugin: &str, rate: f32) {
        if let Some(player) = self.owned_player(plugin) {
            player.set_rate(rate);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn push_signal<T>(queue: &Mutex<Vec<T>>, flag: &AtomicBool, item: T) {
    let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
    g.push(item);
    flag.store(true, Ordering::Release);
}

#[cfg(not(target_arch = "wasm32"))]
fn drain_locked<T>(queue: &Mutex<Vec<T>>) -> Vec<T> {
    std::mem::take(&mut *queue.lock().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Audio {
    fn drop(&mut self) {
        if let SpeechEffect::Cancel(cancel) = step_speech(&mut self.speech, SpeechEvent::StopAll) {
            cancel.cancel();
        }
        run_playback_effect(step_playback(&mut self.playback, PlaybackEvent::StopAll));
        run_capture_effect(step_capture(&mut self.capture, CaptureEvent::StopAll));
        self.pending_buffers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Audio {
    pub fn start(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    /// Whether `plugin` currently owns active TTS speech, clip playback, or microphone capture.
    pub fn is_busy_for(&self, plugin: &str) -> bool {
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

    fn apply_speech(&mut self, event: SpeechEvent) {
        match step_speech(&mut self.speech, event) {
            SpeechEffect::Cancel(cancel) => cancel.cancel(),
            SpeechEffect::None => {}
        }
    }

    pub fn stop_speaking(&mut self, plugin: &str) {
        self.apply_speech(SpeechEvent::StopOwned { plugin: plugin.to_owned() });
    }

    fn spawn_completer_task(
        &self,
        name: &'static str,
        done: Completer,
        fallback: Data,
        work: impl FnOnce() -> Data + Send + 'static,
    ) {
        let waker = self.waker.clone();
        let slot = Arc::new(Mutex::new(Some(done)));
        let worker_slot = slot.clone();
        let spawned = rune::task::spawn(name, move || {
            let out = work();
            let completer = worker_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(c) = completer {
                c.complete(out);
            }
            if let Some(w) = waker {
                w();
            }
        });
        if spawned.is_err() {
            let completer = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(c) = completer {
                c.complete(fallback);
            }
        }
    }

    fn apply_playback(&mut self, event: PlaybackEvent) {
        run_playback_effect(step_playback(&mut self.playback, event));
    }

    fn apply_capture(&mut self, event: CaptureEvent) {
        run_capture_effect(step_capture(&mut self.capture, event));
    }

    /// Lists installed OS TTS voices off the UI thread (`Audio:VoicesAsync`).
    pub fn voices(&self, done: Completer) {
        self.spawn_completer_task("plugin-audio-voices", done, Data::List(Vec::new()), || {
            Data::List(
                list_os_voices()
                    .into_iter()
                    .map(|v| {
                        crate::js::map([
                            ("id", Data::String(v.id)),
                            ("name", Data::String(v.name)),
                            ("locale", Data::String(v.locale)),
                        ])
                    })
                    .collect(),
            )
        });
    }

    pub fn reap_vm(&mut self, plugin: &str, keep_vm: Option<u64>) {
        self.apply_speech(SpeechEvent::StopPlugin { plugin: plugin.to_owned(), keep_vm });
        self.apply_playback(PlaybackEvent::StopPlugin { plugin: plugin.to_owned(), keep_vm });
        self.apply_capture(CaptureEvent::StopPlugin { plugin: plugin.to_owned(), keep_vm });
        self.pending_buffers.lock().unwrap_or_else(|e| e.into_inner()).reap(plugin, keep_vm);
        self.level_updates.retain(|u| !(u.plugin == plugin && u.vm != keep_vm));
    }

    pub fn forget(&mut self, plugin: &str) {
        self.reap_vm(plugin, None);
    }

    /// O(1) read-only check for pending audio completions, active playback/capture polling, or
    /// queued capture level updates that require `poll()`.
    pub fn has_pending(&self) -> bool {
        self.has_pending.load(Ordering::Acquire)
            || !self.level_updates.is_empty()
            || matches!(self.capture, CaptureState::Capturing { .. })
            || !matches!(self.playback, PlaybackState::Idle)
    }

    /// Polls active audio playback, speech, and microphone capture via explicit state transitions.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let pending = self.has_pending.load(Ordering::Acquire)
            && self.has_pending.swap(false, Ordering::AcqRel);
        if pending {
            for id in drain_locked(&self.done_speech) {
                let _ = step_speech(&mut self.speech, SpeechEvent::Finished { id });
                changed = true;
            }
            for id in drain_locked(&self.done_playback) {
                let _ = step_playback(&mut self.playback, PlaybackEvent::Finished { id });
                changed = true;
            }
            for (id, session) in drain_locked(&self.started_captures) {
                self.apply_capture(CaptureEvent::Started { id, session });
                changed = true;
            }
        }
        let mut auto_stop_id = None;
        if let CaptureState::Capturing { id, plugin, vm, session, .. } = &self.capture {
            if let Some(level) = session.take_level() {
                self.level_updates.push(CaptureLevel { plugin: plugin.clone(), vm: *vm, capture_id: *id, level });
            }
            if session.is_ended() {
                auto_stop_id = Some(*id);
            }
        }
        if let Some(id) = auto_stop_id {
            self.apply_capture(CaptureEvent::AutoStopped { id });
            changed = true;
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if pending {
                for (id, result) in drain_locked(&self.prepared_temps) {
                    let waker = self.waker.clone();
                    self.apply_playback(PlaybackEvent::TempReady(Box::new(TempReadyPayload { id, result, waker })));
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
                self.apply_playback(PlaybackEvent::PlayerSettled { id, ok });
                changed = true;
            }
        }
        changed
    }
}

#[cfg(target_arch = "wasm32")]
impl Audio {
    #[inline]
    pub fn start(&mut self, _waker: Waker) {}

    #[inline]
    pub fn is_busy_for(&self, _plugin: &str) -> bool {
        false
    }

    #[inline]
    pub fn speak(&mut self, _plugin: &str, _vm: Option<u64>, text: String, _voice: Option<String>, _rate: Option<f64>, done: Completer) {
        done.complete(Data::Bool(text.trim().is_empty()));
    }

    #[inline]
    pub fn stop_speaking(&mut self, _plugin: &str) {}

    #[inline]
    pub fn voices(&self, done: Completer) {
        done.complete(Data::List(Vec::new()));
    }

    #[inline]
    pub fn reap_vm(&mut self, _plugin: &str, _keep_vm: Option<u64>) {}

    #[inline]
    pub fn forget(&mut self, _plugin: &str) {}

    #[inline]
    pub fn has_pending(&self) -> bool {
        false
    }

    #[inline]
    pub fn poll(&mut self) -> bool {
        false
    }

    #[inline]
    pub fn play_file(&mut self, _plugin: &str, _vm: Option<u64>, _source: AudioSource, _volume: f32, done: Completer) {
        done.complete(Data::Bool(false));
    }

    #[inline]
    pub fn play_bytes(&mut self, _plugin: &str, _vm: Option<u64>, _bytes: Vec<u8>, _mime: &str, _volume: f32, done: Completer) {
        done.complete(Data::Bool(false));
    }

    #[inline]
    pub fn pause(&mut self, _plugin: &str) {}

    #[inline]
    pub fn resume(&mut self, _plugin: &str) {}

    #[inline]
    pub fn stop(&mut self, _plugin: &str) {}

    #[inline]
    pub fn set_volume(&mut self, _plugin: &str, _volume: f32) {}

    #[inline]
    pub fn list_input_devices(&self, done: Completer) {
        done.complete(Data::List(Vec::new()));
    }

    #[inline]
    pub fn start_capture(&mut self, _plugin: &str, _vm: Option<u64>, _opts: CaptureConfig, done: Completer) {
        done.complete(Data::Nil);
    }

    #[inline]
    pub fn stop_capture(&mut self, _plugin: &str, _vm: Option<u64>, _capture_id: u64, done: Completer) {
        done.complete(Data::Nil);
    }

    #[inline]
    pub fn take_capture_buffer(&mut self, _plugin: &str, _token: u64) -> Option<Vec<u8>> {
        None
    }

    #[inline]
    pub fn cancel_capture(&mut self, _plugin: &str, _capture_id: u64) {}

    #[inline]
    pub fn is_capturing(&self, _plugin: &str, _capture_id: u64) -> bool {
        false
    }

    #[inline]
    pub fn take_level_updates(&mut self) -> Vec<CaptureLevel> {
        Vec::new()
    }
}
