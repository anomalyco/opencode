//! Play plugin files and byte buffers through the platform's clip player.

#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::path::PathBuf;

use rune_psychoscript::{Completer, Data};

use super::{Audio, AudioSource};
use super::playback::PlaybackEvent;
#[cfg(not(target_arch = "wasm32"))]
use super::capture::pcm16_bytes_to_wav;
#[cfg(not(target_arch = "wasm32"))]
use super::playback::{ActiveClip, MimeKind, StartClip, parse_audio_mime};
#[cfg(not(target_arch = "wasm32"))]
use super::push_signal;
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
use super::{native::{ProcCancel, run_linux_audio}, playback::step_playback};

/// Maximum in-memory audio payload accepted by `Audio:PlayBytesAsync` (32 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_PLAY_BYTES: usize = 32 * 1024 * 1024;

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 }
}

#[cfg(not(target_arch = "wasm32"))]
fn bytes_to_temp_wav(bytes: &[u8], kind: MimeKind) -> Result<opencode_kit::client::TempMediaFile, String> {
    match kind {
        MimeKind::Ext(ext) => opencode_kit::client::TempMediaFile::from_audio_bytes(bytes, ext),
        MimeKind::Pcm16 { sample_rate, channels } => {
            let wav = pcm16_bytes_to_wav(bytes, sample_rate, channels);
            opencode_kit::client::TempMediaFile::from_audio_bytes(&wav, "wav")
        }
    }
}

impl Audio {
    pub fn play_file(&mut self, plugin: &str, vm: Option<u64>, source: AudioSource, volume: f32, done: Completer) {
        if matches!(source, AudioSource::Invalid(_)) {
            done.complete(Data::Bool(false));
            return;
        }
        let volume = clamp_volume(volume);
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, source, volume);
            done.complete(Data::Bool(false));
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let clip = match source {
                AudioSource::Url(url) => self.start_player_clip(rune::MediaSource::Url(url), volume, done, None),
                AudioSource::File(path) => self.start_player_clip(rune::MediaSource::File(path), volume, done, None),
                AudioSource::TempFile(temp) => match temp.path_str().map(PathBuf::from) {
                    Some(path) => self.start_player_clip(rune::MediaSource::File(path), volume, done, Some(temp)),
                    None => {
                        done.complete(Data::Bool(false));
                        return;
                    }
                },
                AudioSource::AuthServer { server, path, ext } => {
                    self.spawn_prepared_temp("plugin-audio-download", plugin, vm, volume, done, move || {
                        server.download_audio_temp(&path, &ext)
                    });
                    return;
                }
                AudioSource::Invalid(_) => unreachable!(),
            };
            self.next_id += 1;
            let id = self.next_id;
            self.apply_playback(PlaybackEvent::Start(Box::new(StartClip { id, plugin: plugin.to_owned(), vm, clip })));
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
        self.spawn_linux_playback_task("plugin-audio-play", plugin, vm, done, move |cancel| {
            run_linux_audio(source, volume, cancel)
        });
    }

    /// Plays in-memory audio bytes (up to 32 MiB) via a supervised owner-only `TempMediaFile`.
    pub fn play_bytes(&mut self, plugin: &str, vm: Option<u64>, bytes: Vec<u8>, mime: &str, volume: f32, done: Completer) {
        let volume = clamp_volume(volume);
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
            self.spawn_prepared_temp("plugin-audio-bytes", plugin, vm, volume, done, move || {
                bytes_to_temp_wav(&bytes, kind)
            });
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            self.spawn_linux_playback_task("plugin-audio-bytes-linux", plugin, vm, done, move |cancel| {
                bytes_to_temp_wav(&bytes, kind)
                    .is_ok_and(|t| run_linux_audio(AudioSource::TempFile(t), volume, cancel))
            });
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn start_player_clip(
        &self,
        src: rune::MediaSource,
        volume: f32,
        done: Completer,
        temp: Option<opencode_kit::client::TempMediaFile>,
    ) -> ActiveClip {
        let player = rune::Player::audio(src);
        if let Some(w) = self.waker.clone() {
            player.set_waker(w);
        }
        player.set_muted(false);
        player.set_looping(false);
        player.set_volume(volume);
        player.play();
        ActiveClip::Player { player, done: Some(done), _temp: temp }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn spawn_prepared_temp(
        &mut self,
        name: &'static str,
        plugin: &str,
        vm: Option<u64>,
        volume: f32,
        done: Completer,
        prepare: impl FnOnce() -> Result<opencode_kit::client::TempMediaFile, String> + Send + 'static,
    ) {
        self.next_id += 1;
        let id = self.next_id;
        let temps = self.prepared_temps.clone();
        let has_pending = self.has_pending.clone();
        let waker = self.waker.clone();
        if rune::task::spawn(name, move || {
            push_signal(&temps, &has_pending, (id, prepare()));
            if let Some(w) = waker {
                w();
            }
        })
        .is_err()
        {
            done.complete(Data::Bool(false));
            return;
        }
        let clip = ActiveClip::Preparing { volume, paused: false, done: Some(done) };
        self.apply_playback(PlaybackEvent::Start(Box::new(StartClip { id, plugin: plugin.to_owned(), vm, clip })));
    }

    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "macos", target_os = "windows"))))]
    fn spawn_linux_playback_task(
        &mut self,
        name: &'static str,
        plugin: &str,
        vm: Option<u64>,
        done: Completer,
        run: impl FnOnce(&ProcCancel) -> bool + Send + 'static,
    ) {
        self.next_id += 1;
        let id = self.next_id;
        let cancel = ProcCancel::new(done);
        self.apply_playback(PlaybackEvent::Start(Box::new(StartClip {
            id,
            plugin: plugin.to_owned(),
            vm,
            clip: ActiveClip::Subprocess { cancel: cancel.clone() },
        })));
        let finished = self.done_playback.clone();
        let has_pending = self.has_pending.clone();
        let waker = self.waker.clone();
        let worker_cancel = cancel.clone();
        if rune::task::spawn(name, move || {
            let ok = run(&worker_cancel);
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

    pub fn pause(&mut self, plugin: &str) {
        self.apply_playback(PlaybackEvent::PauseOwned { plugin: plugin.to_owned() });
    }

    pub fn resume(&mut self, plugin: &str) {
        self.apply_playback(PlaybackEvent::ResumeOwned { plugin: plugin.to_owned() });
    }

    pub fn stop(&mut self, plugin: &str) {
        self.apply_playback(PlaybackEvent::StopOwned { plugin: plugin.to_owned() });
    }

    pub fn set_volume(&mut self, plugin: &str, volume: f32) {
        self.apply_playback(PlaybackEvent::SetVolumeOwned { plugin: plugin.to_owned(), volume: clamp_volume(volume) });
    }
}
