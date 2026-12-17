//! Explicit state machines for plugin TTS speech (`SpeechState`) and audio clip/buffer
//! playback (`PlaybackState`), plus MIME parsing for `Audio:PlayBytesAsync`.

#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::path::PathBuf;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use rune::Waker;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use rune_psychoscript::{Completer, Data};

#[cfg(not(target_arch = "wasm32"))]
use super::native::ProcCancel;

/// Explicit state machine for TTS speech synthesis.
#[derive(Default)]
pub(super) enum SpeechState {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Speaking { id: u64, plugin: String, vm: Option<u64>, cancel: ProcCancel },
}

pub(super) enum SpeechEvent {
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

pub(super) enum SpeechEffect {
    None,
    #[cfg(not(target_arch = "wasm32"))]
    Cancel(ProcCancel),
}

pub(super) fn step_speech(state: &mut SpeechState, event: SpeechEvent) -> SpeechEffect {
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
pub(super) enum ActiveClip {
    Preparing { volume: f32, paused: bool, done: Option<Completer> },
    Player { player: rune::Player, done: Option<Completer>, _temp: Option<opencode_kit::client::TempMediaFile> },
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
pub(super) enum ActiveClip {
    Subprocess { cancel: ProcCancel },
}

/// Explicit state machine for audio clip playback (supports pause/resume when backed by `rune::Player`).
#[derive(Default)]
pub(super) enum PlaybackState {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Playing { id: u64, plugin: String, vm: Option<u64>, clip: ActiveClip },
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Paused { id: u64, plugin: String, vm: Option<u64>, clip: ActiveClip },
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct StartClip {
    pub(super) id: u64,
    pub(super) plugin: String,
    pub(super) vm: Option<u64>,
    pub(super) clip: ActiveClip,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) struct TempReadyPayload {
    pub(super) id: u64,
    pub(super) result: Result<opencode_kit::client::TempMediaFile, String>,
    pub(super) waker: Option<Waker>,
}

pub(super) enum PlaybackEvent {
    #[cfg(not(target_arch = "wasm32"))]
    Start(Box<StartClip>),
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    PauseOwned { plugin: String },
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    ResumeOwned { plugin: String },
    SetVolumeOwned { plugin: String, volume: f32 },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopOwned { plugin: String },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopAll,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    StopPlugin { plugin: String, keep_vm: Option<u64> },
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    TempReady(Box<TempReadyPayload>),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    PlayerSettled { id: u64, ok: bool },
    #[cfg(not(target_arch = "wasm32"))]
    Finished { id: u64 },
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PlaybackEvent>() <= 48);

pub(super) enum PlaybackEffect {
    None,
    #[cfg(not(target_arch = "wasm32"))]
    CancelClip(ActiveClip),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Complete { done: Option<Completer>, ok: bool },
}

pub(super) fn step_playback(state: &mut PlaybackState, event: PlaybackEvent) -> PlaybackEffect {
    match (std::mem::take(state), event) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Playing { clip: prev, .. } | PlaybackState::Paused { clip: prev, .. }, PlaybackEvent::Start(start)) => {
            let StartClip { id, plugin, vm, clip } = *start;
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::CancelClip(prev)
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
        (PlaybackState::Playing { clip: prev, .. }, PlaybackEvent::Start(start)) => {
            let StartClip { id, plugin, vm, clip } = *start;
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::CancelClip(prev)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (PlaybackState::Idle, PlaybackEvent::Start(start)) => {
            let StartClip { id, plugin, vm, clip } = *start;
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::None
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Playing { id, plugin, vm, mut clip }, PlaybackEvent::PauseOwned { plugin: target }) => {
            if plugin == target {
                match &mut clip {
                    ActiveClip::Player { player, .. } => {
                        player.pause();
                        *state = PlaybackState::Paused { id, plugin, vm, clip };
                    }
                    ActiveClip::Preparing { paused, .. } => {
                        *paused = true;
                        *state = PlaybackState::Playing { id, plugin, vm, clip };
                    }
                }
            } else {
                *state = PlaybackState::Playing { id, plugin, vm, clip };
            }
            PlaybackEffect::None
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Playing { id, plugin, vm, mut clip }, PlaybackEvent::ResumeOwned { plugin: target }) => {
            if plugin == target
                && let ActiveClip::Preparing { paused, .. } = &mut clip
            {
                *paused = false;
            }
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::None
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Paused { id, plugin, vm, clip }, PlaybackEvent::ResumeOwned { plugin: target }) => {
            if plugin == target
                && let ActiveClip::Player { player, .. } = &clip
            {
                player.play();
                *state = PlaybackState::Playing { id, plugin, vm, clip };
            } else {
                *state = PlaybackState::Paused { id, plugin, vm, clip };
            }
            PlaybackEffect::None
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Playing { id, plugin, vm, mut clip }, PlaybackEvent::SetVolumeOwned { plugin: target, volume }) => {
            if plugin == target {
                match &mut clip {
                    ActiveClip::Player { player, .. } => player.set_volume(volume),
                    ActiveClip::Preparing { volume: current, .. } => *current = volume,
                }
            }
            *state = PlaybackState::Playing { id, plugin, vm, clip };
            PlaybackEffect::None
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Paused { id, plugin, vm, mut clip }, PlaybackEvent::SetVolumeOwned { plugin: target, volume }) => {
            if plugin == target {
                match &mut clip {
                    ActiveClip::Player { player, .. } => player.set_volume(volume),
                    ActiveClip::Preparing { volume: current, .. } => *current = volume,
                }
            }
            *state = PlaybackState::Paused { id, plugin, vm, clip };
            PlaybackEffect::None
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
        (PlaybackState::Playing { id, plugin, vm, clip }, PlaybackEvent::SetVolumeOwned { .. }) => {
            // Subprocess players (Linux) take their volume when launched and cannot change it live.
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
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Paused { id, plugin, vm, clip }, PlaybackEvent::StopOwned { plugin: target }) => {
            if plugin == target {
                *state = PlaybackState::Idle;
                PlaybackEffect::CancelClip(clip)
            } else {
                *state = PlaybackState::Paused { id, plugin, vm, clip };
                PlaybackEffect::None
            }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (PlaybackState::Playing { clip, .. } | PlaybackState::Paused { clip, .. }, PlaybackEvent::StopAll) => {
            *state = PlaybackState::Idle;
            PlaybackEffect::CancelClip(clip)
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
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
        (PlaybackState::Paused { id, plugin, vm, clip }, PlaybackEvent::StopPlugin { plugin: target, keep_vm }) => {
            if plugin == target && vm != keep_vm {
                *state = PlaybackState::Idle;
                PlaybackEffect::CancelClip(clip)
            } else {
                *state = PlaybackState::Paused { id, plugin, vm, clip };
                PlaybackEffect::None
            }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (
            PlaybackState::Playing { id, plugin, vm, clip: ActiveClip::Preparing { volume, paused, done } },
            PlaybackEvent::TempReady(ready),
        ) if id == ready.id => {
            let TempReadyPayload { result, waker, .. } = *ready;
            match result.ok().and_then(|t| t.path_str().map(str::to_owned).map(|p| (t, p))) {
                Some((temp, path)) => {
                    let player = rune::Player::audio(rune::MediaSource::File(PathBuf::from(path)));
                    if let Some(w) = waker {
                        player.set_waker(w);
                    }
                    player.set_muted(false);
                    player.set_looping(false);
                    player.set_volume(volume);
                    if paused {
                        player.pause();
                        *state = PlaybackState::Paused {
                            id,
                            plugin,
                            vm,
                            clip: ActiveClip::Player { player, done, _temp: Some(temp) },
                        };
                    } else {
                        player.play();
                        *state = PlaybackState::Playing {
                            id,
                            plugin,
                            vm,
                            clip: ActiveClip::Player { player, done, _temp: Some(temp) },
                        };
                    }
                    PlaybackEffect::None
                }
                None => {
                    *state = PlaybackState::Idle;
                    PlaybackEffect::Complete { done, ok: false }
                }
            }
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (
            PlaybackState::Playing { id, clip: ActiveClip::Player { done, .. }, .. }
            | PlaybackState::Paused { id, clip: ActiveClip::Player { done, .. }, .. },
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
pub(super) fn run_playback_effect(effect: PlaybackEffect) {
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
        ActiveClip::Preparing { done, .. } => {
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

#[cfg(not(target_arch = "wasm32"))]
pub(super) enum MimeKind {
    Ext(&'static str),
    Pcm16 { sample_rate: u32, channels: u16 },
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn parse_audio_mime(mime: &str) -> Option<MimeKind> {
    let mut parts = mime.split(';');
    let base = parts.next()?.trim().to_ascii_lowercase();
    let mut rate = 16_000_u32;
    let mut channels = 1_u16;
    for param in parts {
        if let Some((k, v)) = param.split_once('=') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "rate" && let Ok(r) = v.parse::<u32>() {
                rate = r.clamp(8_000, 96_000);
            } else if k == "channels" && let Ok(c) = v.parse::<u16>() {
                channels = c.clamp(1, 2);
            }
        }
    }
    match base.as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" | "wav" => Some(MimeKind::Ext("wav")),
        "audio/mpeg" | "audio/mp3" | "mp3" => Some(MimeKind::Ext("mp3")),
        "audio/ogg" | "audio/opus" | "application/ogg" | "ogg" | "opus" => Some(MimeKind::Ext("ogg")),
        "audio/mp4" | "audio/m4a" | "audio/aac" | "m4a" | "aac" => Some(MimeKind::Ext("m4a")),
        "audio/flac" | "flac" => Some(MimeKind::Ext("flac")),
        "audio/webm" | "weba" => Some(MimeKind::Ext("weba")),
        "audio/aiff" | "audio/x-aiff" | "aiff" => Some(MimeKind::Ext("aiff")),
        "audio/pcm" | "audio/l16" | "pcm" | "pcm16" => Some(MimeKind::Pcm16 { sample_rate: rate, channels }),
        _ => None,
    }
}
