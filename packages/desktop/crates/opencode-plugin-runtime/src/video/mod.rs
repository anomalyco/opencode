//! Managed video playback handles for plugins (`Video` service and `ui.video`).
//!
//! Each handle runs an explicit lifecycle state machine (`state::VideoPhase`), owns its
//! `rune::Player` (and any temporary authenticated download), and wakes the window when discrete
//! playback state or metadata moves. Decorative/inline videos never trigger 4 Hz redraw storms;
//! only handles rendered with `controls = true` tick a separate controls time stamp.

mod state;

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rune::{Player, PlayerState, Waker};

pub use state::{ScrubEvent, VideoInfo, VideoIntent, VideoSnapshot, VideoSource, VideoStatus};
use state::{LastProps, PreviewSeek, ScrubState, VideoEffect, VideoEvent, VideoPhase, step_phase, step_scrub};

/// Maximum concurrent video handles one plugin may hold.
const MAX_PLUGIN_VIDEOS: usize = 32;

struct Entry {
    plugin: String,
    vm: Option<u64>,
    inline_key: Option<String>,
    intent: VideoIntent,
    last_props: LastProps,
    scrub: ScrubState,
    controls_active: bool,
    controls_tick: u64,
    phase: VideoPhase,
    last_snapshot: VideoSnapshot,
}

impl Entry {
    fn snapshot(&self) -> VideoSnapshot {
        match &self.phase {
            #[cfg(not(target_arch = "wasm32"))]
            VideoPhase::Downloading { .. } => VideoSnapshot {
                has_player: false,
                status: VideoStatus::Loading,
                playing: self.intent.playing,
                muted: self.intent.muted,
                looping: self.intent.looping,
                volume_bits: self.intent.volume.to_bits(),
                rate_bits: self.intent.rate.to_bits(),
                duration_bits: 0.0_f64.to_bits(),
                size: (0, 0),
            },
            VideoPhase::Failed { error, .. } => VideoSnapshot {
                has_player: false,
                status: VideoStatus::Failed(error.clone()),
                playing: false,
                muted: self.intent.muted,
                looping: self.intent.looping,
                volume_bits: self.intent.volume.to_bits(),
                rate_bits: self.intent.rate.to_bits(),
                duration_bits: 0.0_f64.to_bits(),
                size: (0, 0),
            },
            VideoPhase::Active { player, status, .. } => {
                let duration = player.duration().filter(|d| d.is_finite() && *d >= 0.0).unwrap_or(0.0);
                VideoSnapshot {
                    has_player: true,
                    status: status.clone(),
                    playing: player.is_playing(),
                    muted: player.muted(),
                    looping: player.looping(),
                    volume_bits: player.volume().to_bits(),
                    rate_bits: player.rate().to_bits(),
                    duration_bits: duration.to_bits(),
                    size: player.natural_size().unwrap_or((0, 0)),
                }
            }
        }
    }

    fn current_tick(&self) -> u64 {
        match &self.phase {
            VideoPhase::Active { player, .. } => {
                let time = match self.scrub {
                    ScrubState::Dragging { preview, .. } => preview.at(),
                    ScrubState::Idle => player.time(),
                };
                if time.is_finite() && time >= 0.0 { (time * 4.0) as u64 } else { 0 }
            }
            _ => 0,
        }
    }

    fn info(&self) -> VideoInfo {
        match &self.phase {
            #[cfg(not(target_arch = "wasm32"))]
            VideoPhase::Downloading { .. } => VideoInfo {
                status: VideoStatus::Loading,
                playing: self.intent.playing,
                muted: self.intent.muted,
                looping: self.intent.looping,
                volume: self.intent.volume,
                rate: self.intent.rate,
                time: 0.0,
                duration: 0.0,
                width: 0,
                height: 0,
            },
            VideoPhase::Failed { error, .. } => VideoInfo {
                status: VideoStatus::Failed(error.clone()),
                playing: false,
                muted: self.intent.muted,
                looping: self.intent.looping,
                volume: self.intent.volume,
                rate: self.intent.rate,
                time: 0.0,
                duration: 0.0,
                width: 0,
                height: 0,
            },
            VideoPhase::Active { player, status, .. } => {
                let (width, height) = player.natural_size().unwrap_or((0, 0));
                let time = match self.scrub {
                    ScrubState::Dragging { preview, .. } => preview.at(),
                    ScrubState::Idle => player.time(),
                };
                let duration = player.duration().filter(|d| d.is_finite() && *d >= 0.0).unwrap_or(0.0);
                VideoInfo {
                    status: status.clone(),
                    playing: player.is_playing(),
                    muted: player.muted(),
                    looping: player.looping(),
                    volume: player.volume(),
                    rate: player.rate(),
                    time: if time.is_finite() && time >= 0.0 { time } else { 0.0 },
                    duration,
                    width,
                    height,
                }
            }
        }
    }

    fn apply_intent(&mut self) {
        let VideoPhase::Active { player, .. } = &self.phase else { return };
        player.set_muted(self.intent.muted);
        player.set_looping(self.intent.looping);
        player.set_volume(self.intent.volume.clamp(0.0, 1.0));
        if self.intent.rate != 1.0 {
            player.set_rate(self.intent.rate);
        }
        if let Some(secs) = self.intent.pending_seek.take() {
            player.seek(secs.max(0.0));
        }
        if self.intent.playing {
            player.play();
        } else {
            player.preload();
            player.pause();
        }
    }

    fn player(&self) -> Option<&Player> {
        match &self.phase {
            VideoPhase::Active { player, .. } => Some(player),
            _ => None,
        }
    }

    fn failed(&self) -> bool {
        match &self.phase {
            VideoPhase::Failed { .. } => true,
            VideoPhase::Active { player, .. } => matches!(player.state(), PlayerState::Failed(_)),
            #[cfg(not(target_arch = "wasm32"))]
            VideoPhase::Downloading { .. } => false,
        }
    }

    fn is_transient_failure(&self) -> bool {
        matches!(self.phase, VideoPhase::Failed { transient: true, .. })
    }
}

#[cfg(not(target_arch = "wasm32"))]
type DownloadDone = (u32, u64, Result<opencode_kit::client::TempMediaFile, String>);

/// Window-scoped store for all plugin video handles.
#[derive(Default)]
pub struct Videos {
    waker: Option<Waker>,
    next: u32,
    #[cfg(not(target_arch = "wasm32"))]
    next_attempt: u64,
    map: HashMap<u32, Entry>,
    by_src: HashMap<(String, String), u32>,
    changed: Vec<(String, u32)>,
    #[cfg(not(target_arch = "wasm32"))]
    downloads: Arc<Mutex<Vec<DownloadDone>>>,
    #[cfg(not(target_arch = "wasm32"))]
    downloads_pending: Arc<AtomicBool>,
}

impl Videos {
    pub fn start(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    fn wake(&self) {
        if let Some(w) = &self.waker {
            w();
        }
    }

    fn plugin_count(&self, plugin: &str) -> usize {
        self.map.values().filter(|e| e.plugin == plugin).count()
    }

    pub fn open(&mut self, plugin: &str, vm: Option<u64>, source: VideoSource, intent: VideoIntent) -> Option<u32> {
        self.open_inner(plugin, vm, None, source, intent)
    }

    /// Reuses or opens an inline `ui.video({ src = ... })` handle keyed by `(plugin, src_key)`.
    /// Transient source-resolution errors are not cached permanently so a workspace file or server
    /// becoming available recovers cleanly on the next render.
    pub fn open_inline(
        &mut self,
        plugin: &str,
        vm: Option<u64>,
        src_key: &str,
        make_source: impl FnOnce() -> VideoSource,
        intent: VideoIntent,
    ) -> Option<u32> {
        let key = (plugin.to_owned(), src_key.to_owned());
        if let Some(&id) = self.by_src.get(&key)
            && let Some(existing) = self.map.get_mut(&id)
        {
            if !existing.is_transient_failure() {
                return Some(id);
            }
            let source = make_source();
            if let VideoSource::Invalid(error) = source {
                existing.phase = VideoPhase::Failed { error, transient: true };
                existing.last_snapshot = existing.snapshot();
                return Some(id);
            }
            self.release(plugin, id);
            let new_id = self.open_inner(plugin, vm, Some(src_key.to_owned()), source, intent)?;
            self.by_src.insert(key, new_id);
            return Some(new_id);
        }
        let source = make_source();
        let id = self.open_inner(plugin, vm, Some(src_key.to_owned()), source, intent)?;
        self.by_src.insert(key, id);
        Some(id)
    }

    fn open_inner(
        &mut self,
        plugin: &str,
        vm: Option<u64>,
        inline_key: Option<String>,
        source: VideoSource,
        mut intent: VideoIntent,
    ) -> Option<u32> {
        if self.plugin_count(plugin) >= MAX_PLUGIN_VIDEOS {
            return None;
        }
        intent.volume = if intent.volume.is_finite() { intent.volume.clamp(0.0, 1.0) } else { 1.0 };
        self.next = self.next.wrapping_add(1).max(1);
        let id = self.next;

        let phase = match source {
            VideoSource::Url(url) => {
                let player = Player::url(url);
                if let Some(w) = self.waker.clone() {
                    player.set_waker(w);
                }
                let status = VideoStatus::from_player(player.state());
                VideoPhase::Active {
                    player,
                    status,
                    #[cfg(not(target_arch = "wasm32"))]
                    _temp: None,
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            VideoSource::File(path) => {
                let player = Player::file(path);
                if let Some(w) = self.waker.clone() {
                    player.set_waker(w);
                }
                let status = VideoStatus::from_player(player.state());
                VideoPhase::Active { player, status, _temp: None }
            }
            #[cfg(not(target_arch = "wasm32"))]
            VideoSource::AuthServer { server, path, ext } => {
                self.next_attempt += 1;
                let attempt = self.next_attempt;
                let downloads = self.downloads.clone();
                let downloads_pending = self.downloads_pending.clone();
                let waker = self.waker.clone();
                let spawned = rune::task::spawn("plugin-video-download", move || {
                    let result = server.download_media_temp(&path, &ext);
                    {
                        let mut q = downloads.lock().unwrap_or_else(|e| e.into_inner());
                        q.push((id, attempt, result));
                        downloads_pending.store(true, Ordering::Release);
                    }
                    if let Some(w) = waker {
                        w();
                    }
                });
                if spawned.is_ok() {
                    VideoPhase::Downloading { attempt }
                } else {
                    VideoPhase::Failed { error: "failed to spawn video download worker".into(), transient: true }
                }
            }
            VideoSource::Invalid(error) => VideoPhase::Failed { error, transient: true },
        };

        let mut entry = Entry {
            plugin: plugin.to_owned(),
            vm,
            inline_key,
            intent,
            last_props: LastProps::default(),
            scrub: ScrubState::Idle,
            controls_active: false,
            controls_tick: 0,
            phase,
            last_snapshot: VideoSnapshot {
                has_player: false,
                status: VideoStatus::Loading,
                playing: false,
                muted: false,
                looping: false,
                volume_bits: 0,
                rate_bits: 1.0_f32.to_bits(),
                duration_bits: 0,
                size: (0, 0),
            },
        };
        entry.apply_intent();
        entry.last_snapshot = entry.snapshot();
        self.map.insert(id, entry);
        Some(id)
    }

    pub fn play(&mut self, plugin: &str, id: u32) {
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        entry.intent.playing = true;
        if let Some(p) = entry.player() {
            p.play();
        }
        self.record_if_changed(id);
        self.wake();
    }

    pub fn pause(&mut self, plugin: &str, id: u32) {
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        entry.intent.playing = false;
        if let Some(p) = entry.player() {
            p.pause();
        }
        self.record_if_changed(id);
        self.wake();
    }

    pub fn toggle_play(&mut self, plugin: &str, id: u32) {
        let playing = self
            .map
            .get(&id)
            .filter(|e| e.plugin == plugin)
            .is_some_and(|e| e.player().map_or(e.intent.playing, Player::is_playing));
        if playing {
            self.pause(plugin, id);
        } else {
            self.play(plugin, id);
        }
    }

    pub fn seek(&mut self, plugin: &str, id: u32, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        let secs = seconds.max(0.0);
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        if let Some(p) = entry.player() {
            p.seek(secs);
        } else {
            entry.intent.pending_seek = Some(secs);
        }
        entry.controls_tick = entry.current_tick();
        self.record_if_changed(id);
        self.wake();
    }

    /// Drives scrub bar drag transitions with pause-on-down, cancel-restore, and resume-on-up.
    pub fn scrub(&mut self, plugin: &str, id: u32, event: ScrubEvent) {
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        let (origin, playing) = match entry.player() {
            Some(p) => (p.time(), p.is_playing()),
            None => (0.0, entry.intent.playing),
        };
        let eff = step_scrub(&mut entry.scrub, event, origin, playing);
        if eff.pause {
            entry.intent.playing = false;
            if let Some(p) = entry.player() {
                p.pause();
            }
        }
        if let Some(to) = eff.seek
            && to.is_finite()
            && let Some(p) = entry.player()
        {
            p.seek(to.max(0.0));
        }
        if eff.play {
            entry.intent.playing = true;
            if let Some(p) = entry.player() {
                p.play();
            }
        }
        entry.controls_tick = entry.current_tick();
        self.record_if_changed(id);
        self.wake();
    }

    pub fn set_muted(&mut self, plugin: &str, id: u32, muted: bool) {
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        entry.intent.muted = muted;
        if let Some(p) = entry.player() {
            p.set_muted(muted);
        }
        self.record_if_changed(id);
        self.wake();
    }

    pub fn toggle_muted(&mut self, plugin: &str, id: u32) {
        let muted = self
            .map
            .get(&id)
            .filter(|e| e.plugin == plugin)
            .is_some_and(|e| e.player().map_or(e.intent.muted, Player::muted));
        self.set_muted(plugin, id, !muted);
    }

    pub fn set_volume(&mut self, plugin: &str, id: u32, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        let vol = volume.clamp(0.0, 1.0);
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        entry.intent.volume = vol;
        if let Some(p) = entry.player() {
            p.set_volume(vol);
        }
        self.record_if_changed(id);
        self.wake();
    }

    pub fn set_rate(&mut self, plugin: &str, id: u32, rate: f32) {
        if !rate.is_finite() || rate <= 0.0 {
            return;
        }
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        entry.intent.rate = rate;
        if let Some(p) = entry.player() {
            p.set_rate(rate);
        }
        self.record_if_changed(id);
        self.wake();
    }

    pub fn set_loop(&mut self, plugin: &str, id: u32, looping: bool) {
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        entry.intent.looping = looping;
        if let Some(p) = entry.player() {
            p.set_looping(looping);
        }
        self.record_if_changed(id);
        self.wake();
    }

    /// Edge-triggered sync of declarative `ui.video` props: only applies a prop when the prop
    /// itself changed from the previous render, so imperative `Video:Pause` / `controls` toggles
    /// are never overwritten by unchanged props.
    pub fn sync_props(
        &mut self,
        plugin: &str,
        id: u32,
        playing: Option<bool>,
        muted: Option<bool>,
        looping: Option<bool>,
        volume: Option<f32>,
    ) {
        let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) else { return };
        let mut applied = false;
        if muted != entry.last_props.muted {
            entry.last_props.muted = muted;
            if let Some(m) = muted {
                entry.intent.muted = m;
                if let Some(p) = entry.player() {
                    p.set_muted(m);
                }
                applied = true;
            }
        }
        if looping != entry.last_props.looping {
            entry.last_props.looping = looping;
            if let Some(l) = looping {
                entry.intent.looping = l;
                if let Some(p) = entry.player() {
                    p.set_looping(l);
                }
                applied = true;
            }
        }
        let vol_bits = volume.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0).to_bits());
        if vol_bits != entry.last_props.volume_bits {
            entry.last_props.volume_bits = vol_bits;
            if let Some(bits) = vol_bits {
                let v = f32::from_bits(bits);
                entry.intent.volume = v;
                if let Some(p) = entry.player() {
                    p.set_volume(v);
                }
                applied = true;
            }
        }
        if playing != entry.last_props.playing {
            entry.last_props.playing = playing;
            if let Some(play) = playing {
                entry.intent.playing = play;
                if let Some(p) = entry.player() {
                    if play { p.play() } else { p.pause() }
                }
                applied = true;
            }
        }
        if applied {
            self.record_if_changed(id);
        }
    }

    pub fn set_controls_active(&mut self, plugin: &str, id: u32, active: bool) {
        if let Some(entry) = self.map.get_mut(&id).filter(|e| e.plugin == plugin) {
            entry.controls_active = active;
        }
    }

    pub fn controls_tick(&self, plugin: &str, id: u32) -> u64 {
        self.map.get(&id).filter(|e| e.plugin == plugin).map_or(0, |e| e.controls_tick)
    }

    pub fn player(&self, plugin: &str, id: u32) -> Option<Player> {
        self.map.get(&id).filter(|e| e.plugin == plugin).and_then(Entry::player).cloned()
    }

    pub fn info(&self, plugin: &str, id: u32) -> Option<VideoInfo> {
        self.map.get(&id).filter(|e| e.plugin == plugin).map(Entry::info)
    }

    pub fn snapshot(&self, plugin: &str, id: u32) -> Option<VideoSnapshot> {
        self.map.get(&id).filter(|e| e.plugin == plugin).map(Entry::snapshot)
    }

    pub fn is_failed(&self, plugin: &str, id: u32) -> bool {
        self.map.get(&id).is_some_and(|e| e.plugin == plugin && e.failed())
    }

    pub fn inline_failed(&self, plugin: &str, src_key: &str) -> bool {
        self.by_src
            .get(&(plugin.to_owned(), src_key.to_owned()))
            .is_some_and(|&id| self.is_failed(plugin, id))
    }

    pub fn release(&mut self, plugin: &str, id: u32) {
        if self.map.get(&id).is_some_and(|e| e.plugin == plugin)
            && let Some(removed) = self.map.remove(&id)
        {
            if let Some(p) = removed.player() {
                p.pause();
            }
            if let Some(key) = removed.inline_key {
                self.by_src.remove(&(removed.plugin, key));
            }
            self.wake();
        }
    }

    pub fn reap_vm(&mut self, plugin: &str, keep_vm: Option<u64>) {
        let gone: Vec<u32> = self
            .map
            .iter()
            .filter(|(_, e)| e.plugin == plugin && e.vm != keep_vm)
            .map(|(&id, _)| id)
            .collect();
        for id in gone {
            self.release(plugin, id);
        }
    }

    pub fn forget(&mut self, plugin: &str) {
        let gone: Vec<u32> = self.map.iter().filter(|(_, e)| e.plugin == plugin).map(|(&id, _)| id).collect();
        for id in gone {
            self.release(plugin, id);
        }
        self.changed.retain(|(p, _)| p != plugin);
    }

    fn record_if_changed(&mut self, id: u32) -> bool {
        let Some(entry) = self.map.get_mut(&id) else { return false };
        let next = entry.snapshot();
        if next != entry.last_snapshot {
            entry.last_snapshot = next;
            self.changed.push((entry.plugin.clone(), id));
            true
        } else {
            false
        }
    }

    /// O(1) read-only check for active video entries, queued change notifications, or landed
    /// background downloads that require `poll()`.
    pub fn has_pending(&self) -> bool {
        if !self.map.is_empty() || !self.changed.is_empty() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.downloads_pending.load(Ordering::Acquire) {
            return true;
        }
        false
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        #[cfg(not(target_arch = "wasm32"))]
        if self.downloads_pending.load(Ordering::Acquire) {
            let landed = {
                let mut q = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
                let items = std::mem::take(&mut *q);
                self.downloads_pending.store(false, Ordering::Release);
                items
            };
            for (id, attempt, result) in landed {
                let waker = self.waker.clone();
                if let Some(entry) = self.map.get_mut(&id) {
                    let prev = std::mem::replace(&mut entry.phase, VideoPhase::Failed { error: String::new(), transient: false });
                    let (next, effect) = step_phase(prev, VideoEvent::Downloaded { attempt, result, waker });
                    entry.phase = next;
                    if effect == VideoEffect::ApplyIntentAndChanged {
                        entry.apply_intent();
                    }
                    if effect != VideoEffect::None {
                        self.record_if_changed(id);
                        changed = true;
                    }
                }
            }
        }
        if self.map.is_empty() {
            return changed;
        }
        for (&id, entry) in &mut self.map {
            if matches!(entry.scrub, ScrubState::Dragging { preview: PreviewSeek::Pending(_), .. }) {
                let eff = step_scrub(&mut entry.scrub, ScrubEvent::Frame, 0.0, false);
                if let Some(to) = eff.seek
                    && to.is_finite()
                    && let Some(p) = entry.player()
                {
                    p.seek(to.max(0.0));
                }
            }
            if let Some(state) = entry.player().map(Player::state) {
                let prev = std::mem::replace(&mut entry.phase, VideoPhase::Failed { error: String::new(), transient: false });
                let (next, eff) = step_phase(prev, VideoEvent::Polled(state));
                entry.phase = next;
                changed |= eff == VideoEffect::Changed;
            }
            let next = entry.snapshot();
            if next != entry.last_snapshot {
                entry.last_snapshot = next;
                self.changed.push((entry.plugin.clone(), id));
                changed = true;
            }
            if entry.controls_active {
                let tick = entry.current_tick();
                if tick != entry.controls_tick {
                    entry.controls_tick = tick;
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn take_changed(&mut self) -> Vec<(String, u32)> {
        std::mem::take(&mut self.changed)
    }
}
