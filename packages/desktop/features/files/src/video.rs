//! A video file open in the Files panel: Desktop's `ArtifactVideo` (`@opencode/plugin` file
//! `artifact-view.tsx:508-690`). The clip sits in the stage's frame (`p-6`), as wide as the frame,
//! on black with 4 pt corners and the artifact shadow, under the controls Chromium draws for a
//! `<video controls>`: play, the time, the mute button with its slider, the overflow menu and the
//! timeline, over a gradient. They show while paused and while the pointer moves over a playing
//! clip, and fade once it rests or leaves (Desktop's `VideoOverlayState`,
//! `artifact-view-machine.ts:256-399`). Desktop's own expand button sits where Chromium's
//! fullscreen button would.
//!
//! The clip streams through Rune's `Player`: a file on this machine's server is read where it
//! lies, a remote one over the server's file route. Nothing of it is downloaded first.

use std::cell::Cell;
use std::hash::{Hash, Hasher};

#[cfg(not(target_arch = "wasm32"))]
mod auth;
mod controls;
mod locate;
mod scrub;

use rune::{Drag, Key, KeyEvent, Phase, Player, PlayerState, Tx};
pub use opencode_ui::video_overlay::{Effect, Event, Overlay, step};
pub use controls::{fullscreen_overlay, stage};
pub use locate::{is_open_web_video, remote_read_request, source};
pub use scrub::{PreviewSeek, Scrub};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use auth::AuthVideoDownloads;

use opencode_ui::video_overlay::{sound, speed};
use self::scrub::{ScrubEvent, step_scrub};
use crate::{FilesHost, FilesPane};

pub use opencode_kit::path::{is_audio, is_video};

/// How often a playing clip's time and timeline move: Chromium's `timeupdate`.
const TICK: f64 = 0.25;
/// The timeline's track: 16 pt in from each side.
pub(super) const TRACK_INSET: f32 = 16.0;

/// Explicit timer machine for Chromium's 0.25 s `timeupdate` cadence while controls are visible.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TimeUpdate {
    #[default]
    Idle,
    Scheduled { due: f64 },
}

#[derive(Clone, Copy, Debug)]
enum TimeUpdateEvent { Active { now: f64 }, Inactive }

#[derive(Clone, Copy, Debug, Default)]
struct TimeUpdateEffect { wake_at: Option<f64>, redraw: bool }

fn step_time_update(state: &mut TimeUpdate, event: TimeUpdateEvent) -> TimeUpdateEffect {
    match (*state, event) {
        (TimeUpdate::Idle, TimeUpdateEvent::Active { now }) => {
            let due = now + TICK;
            *state = TimeUpdate::Scheduled { due };
            TimeUpdateEffect { wake_at: Some(due), redraw: false }
        }
        (TimeUpdate::Scheduled { due }, TimeUpdateEvent::Active { now }) if now >= due => {
            let next = now + TICK;
            *state = TimeUpdate::Scheduled { due: next };
            TimeUpdateEffect { wake_at: Some(next), redraw: true }
        }
        (TimeUpdate::Scheduled { due }, TimeUpdateEvent::Active { .. }) => TimeUpdateEffect { wake_at: Some(due), redraw: false },
        (_, TimeUpdateEvent::Inactive) => {
            *state = TimeUpdate::Idle;
            TimeUpdateEffect::default()
        }
    }
}

/// Snapshot of visible video presentation state used to detect discrete updates (end-of-stream,
/// late metadata, mute/scrub/tick changes) without hashing idle deadlines or hidden timestamps.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Presentation {
    state: std::mem::Discriminant<PlayerState>,
    loading: bool,
    shown: bool,
    scrub_bits: Option<u64>,
    playing: bool,
    muted: bool,
    volume_bits: u32,
    speed: speed::State,
    rate_bits: u32,
    has_sound: Option<bool>,
    size: Option<(u32, u32)>,
    duration_bits: Option<u64>,
    tick: Option<u64>,
}

/// A video file's player and its controls' state.
pub struct FileVideo {
    pub player: Player,
    /// Control visibility machine (`Overlay`), stored in a `Cell` so timer renewals on pointer
    /// move don't bump the `FILES` slot or trigger panel rebuilds when visibility didn't change.
    overlay: Cell<Overlay>,
    speed: Cell<speed::State>,
    volume: Cell<sound::State>,
    /// Periodic `timeupdate` timer state while playing with controls visible.
    time_update: Cell<TimeUpdate>,
    /// Last presentation snapshot reported to the Files panel.
    reported: Cell<Option<Presentation>>,
    /// The timeline under a drag: the clip time it points at.
    scrub: Cell<Scrub>,
    /// Monotonic deadline when a signed read URL becomes stale (1 minute before expiry, anchored
    /// to the server `Date` header when exposed to avoid clock skew), so the next plain load
    /// fetches a fresh URL while keeping an already-open player visible (`opencode#68279`,
    /// `opencode#68381`).
    #[cfg(not(target_arch = "wasm32"))]
    ticket_expires_at: Option<rune::time::Instant>,
    /// Keeps an authenticated remote download alive on disk until this player drops.
    #[cfg(not(target_arch = "wasm32"))]
    _temp_file: Option<opencode_kit::client::TempMediaFile>,
}

impl FileVideo {
    /// A clip or audio file at `source` (a path or a URL), paused, as `preload="metadata"`.
    pub fn new(source: &str, audio: bool, waker: Option<rune::Waker>) -> FileVideo {
        let player = if audio { Player::audio(source) } else { Player::new(source.into()) };
        player.set_muted(false);
        if let Some(waker) = waker { player.set_waker(waker); }
        player.preload();
        let clip = Self::from_player(player);
        if audio {
            // Audio's metadata loads on play, not at creation: idle paused, not pending.
            clip.overlay.set(Overlay::Paused);
            clip.reported.set(Some(clip.presentation()));
        }
        clip
    }

    fn from_player(player: Player) -> FileVideo {
        FileVideo {
            player,
            overlay: Cell::default(),
            speed: Cell::default(),
            volume: Cell::default(),
            time_update: Cell::default(),
            reported: Cell::default(),
            scrub: Cell::new(Scrub::Idle),
            #[cfg(not(target_arch = "wasm32"))]
            ticket_expires_at: None,
            #[cfg(not(target_arch = "wasm32"))]
            _temp_file: None,
        }
    }

    /// A streamed clip authorized by a signed machine-file URL that goes stale after `expires_in`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_ticket(url: &str, expires_in: Option<std::time::Duration>, audio: bool, waker: Option<rune::Waker>) -> FileVideo {
        let mut clip = Self::new(url, audio, waker);
        clip.ticket_expires_at = expires_in.and_then(|d| rune::time::Instant::now().checked_add(d));
        clip
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_temp(temp: opencode_kit::client::TempMediaFile, audio: bool, waker: Option<rune::Waker>) -> Option<FileVideo> {
        let path = temp.path_str()?.to_owned();
        let mut clip = Self::new(&path, audio, waker);
        clip._temp_file = Some(temp);
        Some(clip)
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self._temp_file
                .as_ref()
                .and_then(|t| t.path_str())
                .map_or(0, str::len)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    /// Whether this clip's signed read URL has reached its refresh margin and should be re-issued
    /// on the next plain load (`content.expired`, `opencode#68279`, `opencode#68381`).
    pub fn ticket_expired(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.ticket_expires_at.is_some_and(|at| rune::time::Instant::now() >= at)
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// It can't play (Desktop's `decode.failed`).
    pub fn failed(&self) -> bool { matches!(self.player.state(), PlayerState::Failed(_)) }
    pub fn is_loading(&self) -> bool { self.overlay.get() == Overlay::Loading }
    /// True while playback, initial loading, an active seek/scrub, a pending overlay/timer
    /// transition, or an unreported presentation change (paused seek completion or late metadata)
    /// still needs `video::poll` on `PollMode::Quiet` ticks.
    pub fn has_pending_work(&self) -> bool {
        self.player.is_playing()
            || self.player.is_seeking()
            || (!self.player.is_audio() && matches!(self.player.state(), PlayerState::Loading))
            || self.overlay.get() != Overlay::Paused
            || self.scrub.get() != Scrub::Idle
            || self.time_update.get() != TimeUpdate::Idle
            || self.reported.get() != Some(self.presentation())
    }
    pub fn scrub(&self) -> Scrub { self.scrub.get() }
    /// Chromium's controls show (and so does Desktop's expand button); audio controls never hide.
    pub fn controls_shown(&self) -> bool { self.player.is_audio() || self.speed.get() == speed::State::Choosing || self.overlay.get().shown() || self.scrub.get() != Scrub::Idle }

    fn presentation(&self) -> Presentation {
        let p = &self.player;
        let shown = self.controls_shown();
        let scrub_bits = match self.scrub.get() { Scrub::Idle => None, Scrub::Dragging { preview, .. } => Some(preview.at().to_bits()) };
        Presentation {
            state: std::mem::discriminant(&p.state()),
            loading: self.is_loading(),
            shown,
            scrub_bits,
            playing: p.is_playing(),
            muted: p.muted(),
            volume_bits: p.volume().to_bits(),
            speed: self.speed.get(),
            rate_bits: p.rate().to_bits(),
            has_sound: p.has_sound(),
            size: p.natural_size(),
            duration_bits: p.duration().map(f64::to_bits),
            tick: shown.then(|| (p.time() * 4.0) as u64),
        }
    }

    /// Hashes only visible video presentation state (excluding idle-timer deadlines and hidden
    /// playback timestamps) so pointer moves and hidden playback don't rebuild the panel.
    pub fn version_hash(&self, h: &mut impl Hasher) { self.presentation().hash(h); }

    fn presentation_changed(&self) -> bool {
        let next = self.presentation();
        self.reported.replace(Some(next)) != Some(next)
    }

    fn step_overlay(&self, event: Event, tx: &mut Tx) -> bool {
        let mut state = self.overlay.get();
        let was_shown = state.shown();
        let was_loading = state == Overlay::Loading;
        if let Some(Effect::WakeAt(due)) = step(&mut state, event) { tx.wake_at(due); }
        self.overlay.set(state);
        was_shown != state.shown() || was_loading != (state == Overlay::Loading)
    }

    fn sync_time_update(&self, now: f64, tx: &mut Tx) -> bool {
        let mut state = self.time_update.get();
        let event = if self.player.is_playing() && self.controls_shown() { TimeUpdateEvent::Active { now } } else { TimeUpdateEvent::Inactive };
        let eff = step_time_update(&mut state, event);
        self.time_update.set(state);
        if let Some(due) = eff.wake_at { tx.wake_at(due); }
        eff.redraw
    }

    fn flush_pending_seek(&self) {
        let mut scrub = self.scrub.get();
        if matches!(scrub, Scrub::Dragging { preview: PreviewSeek::Pending(_), .. }) {
            let effects = step_scrub(&mut scrub, ScrubEvent::Frame);
            self.scrub.set(scrub);
            if let Some(to) = effects.seek { self.player.seek(to); }
        }
    }
}


enum Source {
    File { require_visible_tab: bool },
    // Timeline slots are weak. Keep the very same clip alive through window resizes
    // and row recycling, without opening the path again or creating a second decoder.
    Reply { video: Box<FileVideo>, _clip: std::rc::Rc<dyn AsRef<Player>> },
}

#[derive(Clone, Copy, PartialEq)]
enum Window {
    OverlayOnly,
    Entering,
    Owned,
    AlreadyFullscreen,
    Exited,
}

impl Window {
    fn owned(self) -> bool { matches!(self, Self::Entering | Self::Owned) }

    fn observed(self, full_screen: bool) -> Self {
        match (self, full_screen) {
            (Self::Entering, true) => Self::Owned,
            (Self::OverlayOnly, true) => Self::AlreadyFullscreen,
            (Self::Owned | Self::AlreadyFullscreen, false) => Self::Exited,
            _ => self,
        }
    }
}

pub struct FullscreenVideo {
    sid: String,
    path: String,
    source: Source,
    window: Cell<Window>,
}

impl FullscreenVideo {
    fn reply(&self) -> Option<&FileVideo> {
        match &self.source {
            Source::Reply { video, .. } => Some(video),
            Source::File { .. } => None,
        }
    }

    fn video<'a>(&'a self, pane: &'a FilesPane) -> Option<&'a FileVideo> {
        self.reply().or_else(|| pane.sessions.get(&self.sid)?.videos.get(&self.path))
    }

    fn visible(&self, pane: &FilesPane) -> bool {
        self.window.get() != Window::Exited && self.video(pane).is_some_and(|v| !v.failed())
    }
}

impl FilesPane {
    /// Whether `(sid, path)` is currently presented in the full-screen video overlay.
    pub fn is_fullscreen_video_path(&self, sid: &str, path: &str) -> bool {
        self.fullscreen_video.as_ref().is_some_and(|fs| {
            fs.reply().is_none() && fs.sid == sid && fs.path == path && fs.visible(self)
        })
    }

    pub fn has_fullscreen_video(&self) -> bool {
        self.fullscreen_video.as_ref().is_some_and(|fs| fs.visible(self))
    }

    /// Whether temporary video-owned OS full screen (or its in-flight exit transition) is active,
    /// so window placement persistence must not save `full_screen = true`.
    pub fn owns_window_full_screen(&self) -> bool {
        self.restoring_window_fs.get()
            || self.fullscreen_video.as_ref().is_some_and(|fs| fs.window.get().owned())
    }

    /// Records the host window's `Cx::is_full_screen()` state and marks an active full-screen
    /// video for immediate exit whenever OS/browser full screen is dismissed externally (both when
    /// video full screen toggled OS full screen and when the window was already full screen).
    pub fn observe_window_full_screen(&self, full_screen: bool) {
        self.window_full_screen.set(full_screen);
        if !full_screen {
            self.restoring_window_fs.set(false);
        }
        let Some(fs) = &self.fullscreen_video else { return };
        let next = fs.window.get().observed(full_screen);
        if fs.window.replace(next) != next && next == Window::Exited && let Some(w) = &self.waker {
            w();
        }
    }

    pub(crate) fn fullscreen_video_needs_reconcile(&self) -> bool {
        self.fullscreen_video.as_ref().is_some_and(|fs| {
            !fs.visible(self) || fs.reply().is_some_and(FileVideo::has_pending_work)
        })
    }
}

fn fullscreen_session_active(host: &dyn FilesHost, fs_sid: &str) -> bool {
    let Some(active) = host.active_session_id() else {
        return false;
    };
    active == fs_sid || host.panel_root(active) == host.panel_root(fs_sid)
}

fn is_video_tab_visible(host: &dyn FilesHost, fs_sid: &str, fs_path: &str) -> bool {
    let fs_root = host.panel_root(fs_sid);
    host.visible_file_tabs()
        .iter()
        .any(|(s, p)| p == fs_path && (s == fs_sid || host.panel_root(s) == fs_root))
}

fn fullscreen_video_alive(host: &dyn FilesHost, fs: &FullscreenVideo) -> bool {
    !host.fullscreen_blocked_by_overlay() && fs.visible(host.files()) && match fs.source {
        Source::Reply { .. } => host.active_session_id() == Some(&fs.sid),
        Source::File { require_visible_tab } => fullscreen_session_active(host, &fs.sid)
            && (!require_visible_tab || is_video_tab_visible(host, &fs.sid, &fs.path)),
    }
}

pub(super) fn is_fullscreen_video(host: &dyn FilesHost, sid: &str, path: &str) -> bool {
    host.files()
        .fullscreen_video
        .as_ref()
        .is_some_and(|fs| fs.reply().is_none() && fs.sid == sid && fs.path == path && fullscreen_video_alive(host, fs))
}

pub(super) fn active_fullscreen<'a>(host: &'a dyn FilesHost) -> Option<(&'a str, &'a str, &'a FileVideo)> {
    let pane = host.files();
    let fs = pane.fullscreen_video.as_ref()?;
    if !fullscreen_video_alive(host, fs) {
        return None;
    }
    let v = fs.video(pane)?;
    Some((&fs.sid, &fs.path, v))
}

fn active_fullscreen_target(host: &dyn FilesHost) -> Option<(String, String)> {
    let (sid, path, _) = active_fullscreen(host)?;
    Some((sid.to_owned(), path.to_owned()))
}

/// Expands the side-panel video at `(sid, path)` to fill the screen, entering OS/browser full
/// screen when the host window is not already full screen.
pub fn enter_fullscreen(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) -> bool {
    if video_ref(host, sid, path).is_none_or(|v| v.failed() || v.player.is_audio()) {
        return false;
    }
    let require_visible_tab = is_video_tab_visible(host, sid, path);
    present(host, sid, path, Source::File { require_visible_tab }, tx)
}

pub fn enter_reply_fullscreen(host: &mut dyn FilesHost, name: &str, clip: std::rc::Rc<dyn AsRef<Player>>, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let player: &Player = (*clip).as_ref();
    let video = Box::new(FileVideo::from_player(player.clone()));
    if !video.failed() {
        present(host, &sid, name, Source::Reply { video, _clip: clip }, tx);
    }
}

fn present(host: &mut dyn FilesHost, sid: &str, path: &str, source: Source, tx: &mut Tx) -> bool {
    if host.files().fullscreen_video.is_some() { return false; }
    let window = if host.files().window_full_screen.get() {
        Window::AlreadyFullscreen
    } else if host.can_toggle_window_full_screen() {
        Window::Entering
    } else {
        Window::OverlayOnly
    };
    let pane = host.files_mut();
    pane.restoring_window_fs.set(false);
    pane.fullscreen_video = Some(FullscreenVideo {
        sid: sid.to_owned(), path: path.to_owned(), source, window: Cell::new(window),
    });
    if let Some(v) = video_ref(host, sid, path) {
        let now = tx.clock();
        v.step_overlay(Event::Moved { now }, tx);
        v.sync_time_update(now, tx);
        v.presentation_changed();
    }
    if window == Window::Entering {
        tx.set_full_screen(true);
    }
    host.touch_files();
    tx.instant();
    true
}

/// Exits full-screen video presentation and restores the host window if entering full screen
/// toggled it.
pub fn exit_fullscreen(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let Some(fs) = host.files_mut().fullscreen_video.take() else {
        return false;
    };
    if let Some(v) = fs.video(host.files()) {
        let now = tx.clock();
        v.step_overlay(Event::Moved { now }, tx);
        v.sync_time_update(now, tx);
        v.presentation_changed();
    }
    if fs.window.get().owned() {
        let pane = host.files();
        if fs.window.get() == Window::Owned {
            pane.restoring_window_fs.set(true);
        }
        tx.set_full_screen(false);
    }
    host.touch_files();
    tx.instant();
    true
}

fn reconcile_fullscreen(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let should_exit = host
        .files()
        .fullscreen_video
        .as_ref()
        .is_some_and(|fs| !fullscreen_video_alive(host, fs));
    if should_exit { exit_fullscreen(host, tx) } else { false }
}

fn toggle_mute(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) -> bool {
    let Some(v) = video_ref(host, sid, path).filter(|v| !v.failed()) else {
        return false;
    };
    if v.player.has_sound() == Some(false) {
        return true;
    }
    v.player.set_muted(!v.player.muted());
    let now = tx.clock();
    let vis_changed = v.step_overlay(Event::Moved { now }, tx);
    commit_video_interaction(v, now, vis_changed, tx);
    host.touch_files();
    true
}

fn seek_by(host: &mut dyn FilesHost, sid: &str, path: &str, delta: f64, tx: &mut Tx) -> bool {
    let Some(v) = video_ref(host, sid, path).filter(|v| !v.failed()) else {
        return false;
    };
    let duration = v.player.duration().unwrap_or(0.0);
    if !duration.is_finite() || duration <= 0.0 {
        return true;
    }
    let to = (v.player.time() + delta).clamp(0.0, duration);
    v.player.seek(to);
    let now = tx.clock();
    let vis_changed = v.step_overlay(Event::Moved { now }, tx);
    commit_video_interaction(v, now, vis_changed, tx);
    host.touch_files();
    true
}

/// Handles keyboard controls while a video is presented full screen: Esc or `f` exits
/// full screen, Space toggles play/pause, `m` toggles mute, and Left/Right seek by 5 seconds.
/// Blocks other shortcuts so switchers, command palettes, and modals never open invisibly behind
/// the full-screen video overlay while allowing window full-screen, close, and quit accelerators through.
pub fn fullscreen_key(host: &mut dyn FilesHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some((sid, path)) = active_fullscreen_target(host) else {
        return false;
    };
    if matches!(ev.key, Key::Modifier { .. })
        || opencode_ui::keymap::Bind::WindowFullScreen.matches_tx(ev, tx)
        || opencode_ui::keymap::Bind::WindowClose.matches_tx(ev, tx)
        || opencode_ui::keymap::Bind::AppQuit.matches_tx(ev, tx)
    {
        return false;
    }
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    match &ev.key {
        Key::Escape => exit_fullscreen(host, tx),
        Key::Text(t) if plain && t == " " => toggle_play(host, &sid, &path, tx),
        Key::Text(t) if plain && t.eq_ignore_ascii_case("f") => exit_fullscreen(host, tx),
        Key::Text(t) if plain && t.eq_ignore_ascii_case("m") => toggle_mute(host, &sid, &path, tx),
        Key::Left if plain => seek_by(host, &sid, &path, -5.0, tx),
        Key::Right if plain => seek_by(host, &sid, &path, 5.0, tx),
        _ => true,
    }
}

fn video_ref<'a>(host: &'a dyn FilesHost, sid: &str, path: &str) -> Option<&'a FileVideo> {
    let pane = host.files();
    if let Some(fs) = &pane.fullscreen_video && fs.sid == sid && fs.path == path {
        return fs.video(pane);
    }
    pane.sessions.get(sid)?.videos.get(path)
}

/// Folds each open video's playback into its overlay, and moves a playing one's time on.
pub fn poll(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let fs_changed = reconcile_fullscreen(host, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let loaded_changed = auth::drain(host, tx);
    #[cfg(target_arch = "wasm32")]
    let loaded_changed = false;
    let reply = host.files().fullscreen_video.as_ref().and_then(FullscreenVideo::reply);
    if reply.is_none() && host.files().sessions.values().all(|ws| ws.videos.is_empty()) {
        if loaded_changed && !fs_changed { tx.animated(); }
        return fs_changed || loaded_changed;
    }
    let now = tx.clock();
    let mut overlay_changed = false;
    let mut state_changed = false;
    for v in host.files().sessions.values().flat_map(|ws| ws.videos.values()).chain(reply) {
        v.flush_pending_seek();
        let paused = !v.player.is_playing();
        let event = match (v.overlay.get(), v.player.state()) {
            (Overlay::Loading, PlayerState::Loading) => None,
            (Overlay::Loading, _) => Some(Event::Loaded { paused, now }),
            _ => Some(Event::Playback { paused, now }),
        };
        if let Some(event) = event {
            overlay_changed |= v.step_overlay(event, tx);
        }
        overlay_changed |= v.step_overlay(Event::Tick { now }, tx);
        state_changed |= v.sync_time_update(now, tx);
        state_changed |= v.presentation_changed();
    }
    if overlay_changed || state_changed {
        host.touch_files();
    }
    if (overlay_changed || state_changed || loaded_changed) && !fs_changed {
        // Playback ticks must not snap another feature's motion in the same frame.
        // The time and scrubber keep their immediate updates in the controls subtree.
        tx.animated();
    }
    fs_changed || overlay_changed || state_changed || loaded_changed
}

fn commit_video_interaction(v: &FileVideo, now: f64, vis_changed: bool, tx: &mut Tx) {
    v.sync_time_update(now, tx);
    v.presentation_changed();
    if vis_changed { tx.animated(); } else { tx.instant(); }
}

fn step_stage_overlay(host: &mut dyn FilesHost, sid: &str, path: &str, event: Event, tx: &mut Tx) {
    if let Some(v) = video_ref(host, sid, path) && v.step_overlay(event, tx) {
        commit_video_interaction(v, tx.clock(), true, tx);
        host.touch_files();
    } else {
        tx.live_only();
    }
}

/// Toggles play/pause for the video at `(sid, path)`; returns `true` if a live video was toggled.
pub(crate) fn toggle_play(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) -> bool {
    let Some(v) = video_ref(host, sid, path).filter(|v| !v.failed()) else { return false };
    if v.player.is_playing() { v.player.pause(); } else { v.player.play(); }
    let now = tx.clock();
    let vis_changed = v.step_overlay(Event::Playback { paused: !v.player.is_playing(), now }, tx);
    commit_video_interaction(v, now, vis_changed, tx);
    host.touch_files();
    true
}

fn speed_event(host: &mut dyn FilesHost, sid: &str, path: &str, event: speed::Event, tx: &mut Tx) {
    let Some(v) = video_ref(host, sid, path) else { return };
    let mut state = v.speed.get();
    if let Some(rate) = speed::step(&mut state, event) { v.player.set_rate(rate); }
    v.speed.set(state);
    let now = tx.clock();
    v.step_overlay(Event::Moved { now }, tx);
    commit_video_interaction(v, now, false, tx);
    host.touch_files();
}

fn cancel_speed(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) -> bool {
    if video_ref(host, sid, path).is_none_or(|v| v.speed.get() != speed::State::Choosing) { return false; }
    speed_event(host, sid, path, speed::Event::Cancel, tx);
    true
}

pub(super) fn on_stage_press(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    if !cancel_speed(host, sid, path, tx) { toggle_play(host, sid, path, tx); }
}

pub(super) fn on_stage_pointer_move(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    step_stage_overlay(host, sid, path, Event::Moved { now: tx.clock() }, tx);
}

pub(super) fn on_stage_hover_change(host: &mut dyn FilesHost, sid: &str, path: &str, inside: bool, tx: &mut Tx) {
    if inside { tx.live_only(); }
    else if cancel_speed(host, sid, path, tx) { tx.instant(); }
    else { step_stage_overlay(host, sid, path, Event::Left, tx); }
}

pub(super) fn on_button_press(host: &mut dyn FilesHost, sid: &str, path: &str, press: impl FnOnce(&FileVideo), tx: &mut Tx) {
    let Some(v) = video_ref(host, sid, path) else { return };
    let was_playing = v.player.is_playing();
    press(v);
    let now = tx.clock();
    let paused = !v.player.is_playing();
    let mut vis_changed = v.step_overlay(Event::Playback { paused, now }, tx);
    if was_playing && !paused {
        vis_changed |= v.step_overlay(Event::Moved { now }, tx);
    }
    commit_video_interaction(v, now, vis_changed, tx);
    host.touch_files();
}

pub(super) fn on_timeline_drag(host: &mut dyn FilesHost, sid: &str, path: &str, d: &Drag, tx: &mut Tx) {
    on_timeline_drag_at(host, sid, path, d, TRACK_INSET, tx);
}

pub(super) fn on_audio_timeline_drag(host: &mut dyn FilesHost, sid: &str, path: &str, d: &Drag, tx: &mut Tx) {
    on_timeline_drag_at(host, sid, path, d, 0.0, tx);
}

fn on_timeline_drag_at(host: &mut dyn FilesHost, sid: &str, path: &str, d: &Drag, inset: f32, tx: &mut Tx) {
    let Some(v) = video_ref(host, sid, path) else { return };
    let duration = v.player.duration().unwrap_or(0.0);
    if !duration.is_finite() || duration <= 0.0 {
        tx.live_only();
        return;
    }
    let track = (d.w - 2.0 * inset).max(1.0);
    let at = ((d.x - inset) / track).clamp(0.0, 1.0) as f64 * duration;
    let event = match d.phase {
        Phase::Down => ScrubEvent::Down { at, origin: v.player.time(), playing: v.player.is_playing() },
        Phase::Move => ScrubEvent::Move { at },
        Phase::Up => ScrubEvent::Up { at, cancelled: d.cancelled() },
    };
    let mut scrub = v.scrub.get();
    let effects = step_scrub(&mut scrub, event);
    v.scrub.set(scrub);
    if effects.pause { v.player.pause(); }
    if let Some(to) = effects.seek { v.player.seek(to); }
    if effects.play { v.player.play(); }
    let now = tx.clock();
    if d.phase == Phase::Move { tx.wake_at(now); }
    if d.phase == Phase::Up {
        let paused = !v.player.is_playing();
        v.step_overlay(Event::Playback { paused, now }, tx);
        if !paused { v.step_overlay(Event::Moved { now }, tx); }
    }
    commit_video_interaction(v, now, false, tx);
    host.touch_files();
}
