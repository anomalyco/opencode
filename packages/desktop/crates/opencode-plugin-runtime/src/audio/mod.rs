//! Plugin audio playback and cross-platform OS text-to-speech synthesis (`Audio` service).
//!
//! Both TTS speech (`SpeechState`) and clip playback (`PlaybackState`) run as explicit state
//! machines with pure transitions (`step_speech`, `step_playback`), supervised cancellation on
//! `StopSpeaking` / `Stop` / plugin reload / dispose / `Drop`, and zero unsafe code.

#[cfg(not(target_arch = "wasm32"))]
mod native;

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rune::Waker;
use rune_luau::{Completer, Data};

#[cfg(not(target_arch = "wasm32"))]
use native::{ProcCancel, run_os_tts, validate_voice};
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
use native::run_linux_audio;

/// Maximum TTS text length accepted from a plugin (32 KiB).
const MAX_SPEAK_BYTES: usize = 32 * 1024;

/// Resolved source for `Audio:PlayFileAsync`.
pub enum AudioSource {
    Url(String),
    #[cfg(not(target_arch = "wasm32"))]
    File(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    AuthServer { server: opencode_kit::client::Server, path: String, ext: String },
    Invalid(String),
}

/// Explicit state machine for TTS speech synthesis.
#[derive(Default)]
enum SpeechState {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Speaking { id: u64, plugin: String, vm: Option<u64>, cancel: ProcCancel },
}

enum SpeechEvent {
    #[cfg(not(target_arch = "wasm32"))]
    Start { id: u64, plugin: String, vm: Option<u64>, cancel: ProcCancel },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopOwned { plugin: String },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopAll,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopPlugin { plugin: String, keep_vm: Option<u64> },
    #[cfg(not(target_arch = "wasm32"))]
    Finished { id: u64 },
}

enum SpeechEffect {
    None,
    #[cfg(not(target_arch = "wasm32"))]
    Cancel(ProcCancel),
}

fn step_speech(state: &mut SpeechState, event: SpeechEvent) -> SpeechEffect {
    match (std::mem::take(state), event) {
        #[cfg(not(target_arch = "wasm32"))]
        (SpeechState::Speaking { cancel: prev, .. }, SpeechEvent::Start { id, plugin, vm, cancel }) => {
            *state = SpeechState::Speaking { id, plugin, vm, cancel };
            SpeechEffect::Cancel(prev)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (SpeechState::Idle, SpeechEvent::Start { id, plugin, vm, cancel }) => {
            *state = SpeechState::Speaking { id, plugin, vm, cancel };
            SpeechEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (SpeechState::Speaking { id, plugin, vm, cancel }, SpeechEvent::StopOwned { plugin: target }) => {
            if plugin == target {
                *state = SpeechState::Idle;
                SpeechEffect::Cancel(cancel)
            } else {
                *state = SpeechState::Speaking { id, plugin, vm, cancel };
                SpeechEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (SpeechState::Speaking { cancel, .. }, SpeechEvent::StopAll) => {
            *state = SpeechState::Idle;
            SpeechEffect::Cancel(cancel)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (SpeechState::Speaking { id, plugin, vm, cancel }, SpeechEvent::StopPlugin { plugin: target, keep_vm }) => {
            if plugin == target && vm != keep_vm {
                *state = SpeechState::Idle;
                SpeechEffect::Cancel(cancel)
            } else {
                *state = SpeechState::Speaking { id, plugin, vm, cancel };
                SpeechEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (SpeechState::Speaking { id, plugin, vm, cancel }, SpeechEvent::Finished { id: done_id }) => {
            if id == done_id {
                *state = SpeechState::Idle;
            } else {
                *state = SpeechState::Speaking { id, plugin, vm, cancel };
            }
            SpeechEffect::None
        }
        (prev, _) => {
            *state = prev;
            SpeechEffect::None
        }
    }
}

/// Active audio clip backend.
#[cfg(any(target_os = "macos", target_os = "windows"))]
enum ActiveClip {
    Downloading { volume: f32, done: Option<Completer> },
    Player { player: rune::Player, done: Option<Completer>, _temp: Option<opencode_kit::client::TempMediaFile> },
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
enum ActiveClip {
    Subprocess { cancel: ProcCancel },
}

/// Explicit state machine for audio clip playback.
#[derive(Default)]
enum PlaybackState {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Playing { id: u64, plugin: String, vm: Option<u64>, clip: ActiveClip },
}

enum PlaybackEvent {
    #[cfg(not(target_arch = "wasm32"))]
    Start { id: u64, plugin: String, vm: Option<u64>, clip: ActiveClip },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopOwned { plugin: String },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopAll,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopPlugin { plugin: String, keep_vm: Option<u64> },
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    DownloadLanded {
        id: u64,
        result: Result<opencode_kit::client::TempMediaFile, String>,
        waker: Option<Waker>,
    },
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    PlayerSettled { id: u64, ok: bool },
    #[cfg(not(target_arch = "wasm32"))]
    Finished { id: u64 },
}

enum PlaybackEffect {
    None,
    #[cfg(not(target_arch = "wasm32"))]
    CancelClip(ActiveClip),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Complete { done: Option<Completer>, ok: bool },
}

fn step_playback(state: &mut PlaybackState, event: PlaybackEvent) -> PlaybackEffect {
    match (std::mem::take(state), event) {
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Playing { clip: prev, .. }, PlaybackEvent::Start { id, plugin, vm, clip }) => {
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::CancelClip(prev)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Idle, PlaybackEvent::Start { id, plugin, vm, clip }) => {
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Playing { id, plugin, vm, clip }, PlaybackEvent::StopOwned { plugin: target }) => {
            if plugin == target {
                *state = PlaybackState::Idle;
                PlaybackEffect::CancelClip(clip)
            } else {
                *state = PlaybackState::Playing { id, plugin, vm, clip };
                PlaybackEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Playing { clip, .. }, PlaybackEvent::StopAll) => {
            *state = PlaybackState::Idle;
            PlaybackEffect::CancelClip(clip)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Playing { id, plugin, vm, clip }, PlaybackEvent::StopPlugin { plugin: target, keep_vm }) => {
            if plugin == target && vm != keep_vm {
                *state = PlaybackState::Idle;
                PlaybackEffect::CancelClip(clip)
            } else {
                *state = PlaybackState::Playing { id, plugin, vm, clip };
                PlaybackEffect::None
            }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (
            PlaybackState::Playing { id, plugin, vm, clip: ActiveClip::Downloading { volume, done } },
            PlaybackEvent::DownloadLanded { id: landed_id, result, waker },
        ) if id == landed_id => match result.ok().and_then(|t| t.path_str().map(str::to_owned).map(|p| (t, p))) {
            Some((temp, path)) => {
                let player = rune::Player::audio(rune::MediaSource::File(PathBuf::from(path)));
                if let Some(w) = waker {
                    player.set_waker(w);
                }
                player.set_muted(false);
                player.set_looping(false);
                player.set_volume(volume);
                player.play();
                *state = PlaybackState::Playing {
                    id,
                    plugin,
                    vm,
                    clip: ActiveClip::Player { player, done, _temp: Some(temp) },
                };
                PlaybackEffect::None
            }
            None => {
                *state = PlaybackState::Idle;
                PlaybackEffect::Complete { done, ok: false }
            }
        },
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (
            PlaybackState::Playing { id, clip: ActiveClip::Player { done, .. }, .. },
            PlaybackEvent::PlayerSettled { id: done_id, ok },
        ) if id == done_id => {
            *state = PlaybackState::Idle;
            PlaybackEffect::Complete { done, ok }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Playing { id, plugin, vm, clip }, PlaybackEvent::Finished { id: done_id }) => {
            if id == done_id {
                *state = PlaybackState::Idle;
            } else {
                *state = PlaybackState::Playing { id, plugin, vm, clip };
            }
            PlaybackEffect::None
        }
        (prev, _) => {
            *state = prev;
            PlaybackEffect::None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_playback_effect(effect: PlaybackEffect) {
    match effect {
        PlaybackEffect::None => {}
        PlaybackEffect::CancelClip(clip) => cancel_clip(clip),
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        PlaybackEffect::Complete { done, ok } => {
            if let Some(c) = done {
                c.complete(Data::Bool(ok));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_clip(clip: ActiveClip) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    match clip {
        ActiveClip::Downloading { done, .. } => {
            if let Some(done) = done {
                done.complete(Data::Bool(false));
            }
        }
        ActiveClip::Player { player, done, .. } => {
            player.pause();
            if let Some(done) = done {
                done.complete(Data::Bool(false));
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    match clip {
        ActiveClip::Subprocess { cancel } => cancel.cancel(),
    }
}

/// Window-scoped audio clip and TTS controller shared by plugins.
#[derive(Default)]
pub struct Audio {
    #[cfg(not(target_arch = "wasm32"))]
    waker: Option<Waker>,
    #[cfg(not(target_arch = "wasm32"))]
    next_id: u64,
    speech: SpeechState,
    playback: PlaybackState,
    #[cfg(not(target_arch = "wasm32"))]
    done_speech: Arc<Mutex<Vec<u64>>>,
    #[cfg(not(target_arch = "wasm32"))]
    done_playback: Arc<Mutex<Vec<u64>>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    downloads: Arc<Mutex<Vec<(u64, Result<opencode_kit::client::TempMediaFile, String>)>>>,
}

impl Drop for Audio {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let SpeechEffect::Cancel(cancel) = step_speech(&mut self.speech, SpeechEvent::StopAll) {
                cancel.cancel();
            }
            run_playback_effect(step_playback(&mut self.playback, PlaybackEvent::StopAll));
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

    pub fn speak(
        &mut self,
        plugin: &str,
        vm: Option<u64>,
        text: String,
        voice: Option<String>,
        rate: Option<f64>,
        done: Completer,
    ) {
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
            let waker = self.waker.clone();
            let text = trimmed.to_owned();
            let worker_cancel = cancel.clone();
            if rune::task::spawn("plugin-audio-tts", move || {
                let ok = run_os_tts(&text, clean_voice.as_deref(), rate, &worker_cancel);
                worker_cancel.complete(ok);
                finished.lock().unwrap_or_else(|e| e.into_inner()).push(id);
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
                AudioSource::AuthServer { server, path, ext } => {
                    let downloads = self.downloads.clone();
                    let waker = self.waker.clone();
                    if rune::task::spawn("plugin-audio-download", move || {
                        let res = server.download_audio_temp(&path, &ext);
                        downloads.lock().unwrap_or_else(|e| e.into_inner()).push((id, res));
                        if let Some(w) = waker {
                            w();
                        }
                    })
                    .is_err()
                    {
                        done.complete(Data::Bool(false));
                        return;
                    }
                    ActiveClip::Downloading { volume, done: Some(done) }
                }
                AudioSource::Invalid(_) => unreachable!(),
            };
            let eff = step_playback(
                &mut self.playback,
                PlaybackEvent::Start { id, plugin: plugin.to_owned(), vm, clip },
            );
            run_playback_effect(eff);
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
        {
            self.next_id += 1;
            let id = self.next_id;
            let cancel = ProcCancel::new(done);
            let eff = step_playback(
                &mut self.playback,
                PlaybackEvent::Start {
                    id,
                    plugin: plugin.to_owned(),
                    vm,
                    clip: ActiveClip::Subprocess { cancel: cancel.clone() },
                },
            );
            run_playback_effect(eff);
            let finished = self.done_playback.clone();
            let waker = self.waker.clone();
            let worker_cancel = cancel.clone();
            if rune::task::spawn("plugin-audio-play", move || {
                let ok = run_linux_audio(source, volume, &worker_cancel);
                worker_cancel.complete(ok);
                finished.lock().unwrap_or_else(|e| e.into_inner()).push(id);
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

    pub fn stop(&mut self, plugin: &str) {
        let eff = step_playback(&mut self.playback, PlaybackEvent::StopOwned { plugin: plugin.to_owned() });
        #[cfg(not(target_arch = "wasm32"))]
        run_playback_effect(eff);
        #[cfg(target_arch = "wasm32")]
        let _ = eff;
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
    }

    pub fn forget(&mut self, plugin: &str) {
        self.reap_vm(plugin, None);
    }

    /// Polls active audio playback and drains finished worker markers via explicit state transitions.
    pub fn poll(&mut self) -> bool {
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut changed = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            for id in std::mem::take(&mut *self.done_speech.lock().unwrap_or_else(|e| e.into_inner())) {
                let _ = step_speech(&mut self.speech, SpeechEvent::Finished { id });
                changed = true;
            }
            for id in std::mem::take(&mut *self.done_playback.lock().unwrap_or_else(|e| e.into_inner())) {
                let _ = step_playback(&mut self.playback, PlaybackEvent::Finished { id });
                changed = true;
            }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let landed = std::mem::take(&mut *self.downloads.lock().unwrap_or_else(|e| e.into_inner()));
            for (id, result) in landed {
                let waker = self.waker.clone();
                let eff = step_playback(&mut self.playback, PlaybackEvent::DownloadLanded { id, result, waker });
                run_playback_effect(eff);
                changed = true;
            }
            let settled = if let PlaybackState::Playing { id, clip: ActiveClip::Player { player, .. }, .. } = &self.playback {
                match player.state() {
                    rune::PlayerState::Ended => Some((*id, true)),
                    rune::PlayerState::Failed(_) => Some((*id, false)),
                    _ => None,
                }
            } else {
                None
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
