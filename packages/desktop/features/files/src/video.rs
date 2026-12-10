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

mod controls;

use rune::{Drag, Phase, Player, PlayerState, Tx};
#[cfg(not(target_arch = "wasm32"))]
use rustc_hash::FxHashMap;
pub use opencode_ui::video_overlay::{Effect, Event, Overlay, step};
pub use controls::stage;

use crate::FilesHost;

pub use opencode_kit::path::is_video;

/// Open-codec web video containers (`.webm`, `.ogv`) that the embedded Chromium browser can
/// decode natively (VP8/VP9/AV1, Opus/Vorbis/Theora) even when the OS native player cannot.
pub fn is_open_web_video(path: &str) -> bool {
    opencode_kit::path::basename(path)
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| {
            !stem.is_empty() && (ext.eq_ignore_ascii_case("webm") || ext.eq_ignore_ascii_case("ogv"))
        })
}

fn lowercase_ext(path: &str) -> String {
    let ext = opencode_kit::path::basename(path).rsplit('.').next().unwrap_or("");
    if ext.bytes().any(|b| b.is_ascii_uppercase()) {
        ext.to_ascii_lowercase()
    } else {
        ext.to_owned()
    }
}

/// Builds the `/api/fs/read/...` path and lowercase file extension for downloading remote media
/// via `Authorization` HTTP headers (never `auth_token` query parameters).
pub fn remote_read_request(directory: &str, path: &str) -> (String, String) {
    use opencode_search::query::{encode_fs_path, percent_encode};
    // A machine's file streams over the server's machine route, wherever the server is.
    if let Some(p) = opencode_kit::machine_path::parse(path) {
        return (opencode_kit::client::machine_file_route(path), lowercase_ext(p.path));
    }
    // Outside-workspace absolute paths are read with their own parent folder as the Location
    // (`packages/app/src/workspaces/files/model.tsx:169-175`, `features/files/src/data.rs:97-102`).
    let (directory, rel) = if let Some(rel) = opencode_kit::path::strip_dir(path, directory) {
        (directory, rel)
    } else if opencode_kit::path::is_absolute(path) {
        let folder = opencode_kit::path::parent(path);
        (if folder.is_empty() { "/" } else { folder }, opencode_kit::path::basename(path))
    } else {
        (directory, path)
    };
    let normalized = rel.replace('\\', "/");
    let req = format!(
        "/api/fs/read/{}?location%5Bdirectory%5D={}",
        encode_fs_path(&normalized),
        percent_encode(directory)
    );
    (req, lowercase_ext(rel))
}

/// Workspace movie source shared by the file viewer and chat; never fetch the entire file, never
/// embed credentials (`auth_token`) in URLs (`packages/app/src/runtime/server/api.ts:45-56`), and
/// verify local files stay inside `directory` without symlinks/junctions before handing a local
/// path to `rune::Player`. On native local servers (or with no server), a rejected path returns
/// `None` with no fallback to `/api/fs/read/...` so symlinks and junctions cannot bypass
/// confinement. On password-protected remote servers, returns `None` so callers download media
/// via `Authorization` headers (`TempMediaFile`) instead.
pub fn source(server: Option<&opencode_kit::client::Server>, directory: &str, path: &str) -> Option<String> {
    let stream_url = |s: &opencode_kit::client::Server| {
        let (req, _) = remote_read_request(directory, path);
        s.stream_url(&req)
    };
    // A machine's file is on no disk here, local server or not.
    if crate::data::is_machine_file(path) {
        return server.and_then(stream_url);
    }
    #[cfg(target_arch = "wasm32")]
    {
        return server.and_then(stream_url);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(s) = server.filter(|s| !s.is_local()) {
            return stream_url(s);
        }
        let candidate = std::path::Path::new(directory).join(path).to_string_lossy().into_owned();
        browser_policy::verify_within_root(&candidate, directory, true)
    }
}

/// Mark a ticketed machine-file stream URL stale one minute before expiry so reloads near the
/// deadline fetch a working ticket (`packages/app/src/workspaces/files/model.tsx:239,254`, `opencode#68279`).
const TICKET_REFRESH_MARGIN_MS: u64 = 60_000;

/// Resolved media source for an authenticated remote video: either a signed ticket stream URL
/// (for paired-machine files, `opencode#68279`) or an authenticated `TempMediaFile` download.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum AuthVideoSource {
    Stream { url: String, expires_in: Option<std::time::Duration> },
    Temp(opencode_kit::client::TempMediaFile),
}

#[cfg(not(target_arch = "wasm32"))]
type AuthVideoDone = (String, String, u64, Result<AuthVideoSource, String>);

/// Lifecycle of one authenticated remote video download.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthVideoState {
    Loading { attempt: u64 },
    Failed,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum AuthVideoEvent {
    Start,
    SpawnFailed { attempt: u64 },
    Landed { attempt: u64, ok: bool },
    Clear,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthVideoEffect {
    None,
    Spawn { attempt: u64 },
    Install,
    FallbackRead,
}

#[cfg(not(target_arch = "wasm32"))]
fn step_auth_video(
    state: Option<AuthVideoState>,
    event: AuthVideoEvent,
    next: u64,
) -> (Option<AuthVideoState>, AuthVideoEffect) {
    match (state, event) {
        (None, AuthVideoEvent::Start) => (Some(AuthVideoState::Loading { attempt: next }), AuthVideoEffect::Spawn { attempt: next }),
        (
            Some(AuthVideoState::Loading { attempt }),
            AuthVideoEvent::SpawnFailed { attempt: a } | AuthVideoEvent::Landed { attempt: a, ok: false },
        ) if attempt == a => (Some(AuthVideoState::Failed), AuthVideoEffect::FallbackRead),
        (Some(AuthVideoState::Loading { attempt }), AuthVideoEvent::Landed { attempt: a, ok: true }) if attempt == a => {
            (None, AuthVideoEffect::Install)
        }
        (_, AuthVideoEvent::Clear) => (None, AuthVideoEffect::None),
        (state, _) => (state, AuthVideoEffect::None),
    }
}

/// Background authenticated remote video downloads (`Authorization` header -> owner-only
/// `TempMediaFile`, never `auth_token` query parameters).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct AuthVideoDownloads {
    tx: std::sync::mpsc::Sender<AuthVideoDone>,
    rx: std::sync::mpsc::Receiver<AuthVideoDone>,
    states: FxHashMap<(String, String), AuthVideoState>,
    next: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for AuthVideoDownloads {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { tx, rx, states: FxHashMap::default(), next: 0 }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl AuthVideoDownloads {
    pub(crate) fn has_loading(&self) -> bool {
        self.states.values().any(|s| matches!(s, AuthVideoState::Loading { .. }))
    }

    fn step(&mut self, sid: &str, path: &str, event: AuthVideoEvent) -> AuthVideoEffect {
        let key = (sid.to_owned(), path.to_owned());
        let (next_state, effect) = step_auth_video(self.states.get(&key).copied(), event, self.next + 1);
        if matches!(effect, AuthVideoEffect::Spawn { .. }) {
            self.next += 1;
        }
        match next_state {
            Some(s) => { self.states.insert(key, s); }
            None => { self.states.remove(&key); }
        }
        effect
    }

    /// Starts downloading an authenticated remote video if not already loading or failed.
    /// Returns `true` if a download is running (newly started or already in flight), or `false`
    /// if spawning failed or the video already failed and should fall back to `read_file`.
    pub(crate) fn start(
        &mut self,
        server: &opencode_kit::client::Server,
        directory: &str,
        sid: &str,
        path: &str,
        waker: Option<rune::Waker>,
    ) -> bool {
        let attempt = match self.step(sid, path, AuthVideoEvent::Start) {
            AuthVideoEffect::Spawn { attempt } => attempt,
            _ => return self.is_loading(sid, path),
        };
        let srv = server.clone();
        let (req, ext) = remote_read_request(directory, path);
        let sid_owned = sid.to_owned();
        let path_owned = path.to_owned();
        let is_machine = crate::data::is_machine_file(path);
        let tx = self.tx.clone();
        if std::thread::Builder::new()
            .name("opencode-auth-video".into())
            .spawn(move || {
                // Paired-machine videos on password-protected servers stream via signed ticket URLs
                // when supported, falling back to full authenticated download on failure (`opencode#68279`).
                let res = if is_machine
                    && let Ok(ticket) = srv.machine_file_ticket(&path_owned)
                    && let Some(server_now_ms) = srv.head_ticket(&ticket.url)
                {
                    let expires_in = ticket.expires.map(|ms| {
                        let margin_ms = ms.saturating_sub(TICKET_REFRESH_MARGIN_MS);
                        let now_ms = server_now_ms.unwrap_or_else(|| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .ok()
                                .map_or(0, |d| d.as_millis() as u64)
                        });
                        std::time::Duration::from_millis(margin_ms.saturating_sub(now_ms))
                    });
                    Ok(AuthVideoSource::Stream { url: ticket.url, expires_in })
                } else {
                    srv.download_media_temp(&req, &ext).map(AuthVideoSource::Temp)
                };
                let _ = tx.send((sid_owned, path_owned, attempt, res));
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
        {
            self.step(sid, path, AuthVideoEvent::SpawnFailed { attempt });
            return false;
        }
        true
    }

    fn state_of(&self, sid: &str, path: &str) -> Option<AuthVideoState> {
        self.states.iter().find_map(|((s, p), &st)| (s == sid && p == path).then_some(st))
    }

    pub(crate) fn is_loading(&self, sid: &str, path: &str) -> bool {
        matches!(self.state_of(sid, path), Some(AuthVideoState::Loading { .. }))
    }

    pub(crate) fn has_failed(&self, sid: &str, path: &str) -> bool {
        self.state_of(sid, path) == Some(AuthVideoState::Failed)
    }

    pub(crate) fn clear(&mut self, sid: &str, path: &str) { self.step(sid, path, AuthVideoEvent::Clear); }
    pub(crate) fn forget_session(&mut self, sid: &str) { self.states.retain(|(s, _), _| s != sid); }
    /// Lock-free poll of completed downloads (`&self`), so `video::poll` never bumps `FILES`
    /// while downloads are in flight and always drops temp files for closed tabs/sessions.
    pub(crate) fn take(&self) -> Option<AuthVideoDone> { self.rx.try_recv().ok() }
    fn land(&mut self, sid: &str, path: &str, attempt: u64, ok: bool) -> AuthVideoEffect {
        self.step(sid, path, AuthVideoEvent::Landed { attempt, ok })
    }
}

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
enum TimeUpdateEvent {
    Active { now: f64 },
    Inactive,
}

#[derive(Clone, Copy, Debug, Default)]
struct TimeUpdateEffect {
    wake_at: Option<f64>,
    redraw: bool,
}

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
        (TimeUpdate::Scheduled { due }, TimeUpdateEvent::Active { .. }) => {
            TimeUpdateEffect { wake_at: Some(due), redraw: false }
        }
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
    ticket_expires_at: Option<std::time::Instant>,
    /// Keeps an authenticated remote download alive on disk until this player drops.
    #[cfg(not(target_arch = "wasm32"))]
    _temp_file: Option<opencode_kit::client::TempMediaFile>,
}

impl FileVideo {
    /// A clip at `source` (a path or a URL), paused at its first frame, as `preload="metadata"`.
    pub fn new(source: &str, waker: Option<rune::Waker>) -> FileVideo {
        let player = Player::new(source.into());
        player.set_muted(false);
        if let Some(waker) = waker {
            player.set_waker(waker);
        }
        player.preload();
        FileVideo {
            player,
            overlay: Cell::default(),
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
    pub fn with_ticket(url: &str, expires_in: Option<std::time::Duration>, waker: Option<rune::Waker>) -> FileVideo {
        let mut clip = Self::new(url, waker);
        clip.ticket_expires_at = expires_in.and_then(|d| std::time::Instant::now().checked_add(d));
        clip
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_temp(temp: opencode_kit::client::TempMediaFile, waker: Option<rune::Waker>) -> Option<FileVideo> {
        let path = temp.path_str()?.to_owned();
        let mut clip = Self::new(&path, waker);
        clip._temp_file = Some(temp);
        Some(clip)
    }

    /// Whether this clip's signed read URL has reached its refresh margin and should be re-issued
    /// on the next plain load (`content.expired`, `opencode#68279`, `opencode#68381`).
    pub fn ticket_expired(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.ticket_expires_at.is_some_and(|at| std::time::Instant::now() >= at)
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
            || matches!(self.player.state(), PlayerState::Loading)
            || self.overlay.get() != Overlay::Paused
            || self.scrub.get() != Scrub::Idle
            || self.time_update.get() != TimeUpdate::Idle
            || self.reported.get() != Some(self.presentation())
    }
    pub fn scrub(&self) -> Scrub { self.scrub.get() }
    /// Chromium's controls show (and so does Desktop's expand button).
    pub fn controls_shown(&self) -> bool { self.overlay.get().shown() || self.scrub.get() != Scrub::Idle }

    fn presentation(&self) -> Presentation {
        let p = &self.player;
        let shown = self.controls_shown();
        let scrub_bits = match self.scrub.get() {
            Scrub::Idle => None,
            Scrub::Dragging { preview, .. } => Some(preview.at().to_bits()),
        };
        Presentation {
            state: std::mem::discriminant(&p.state()),
            loading: self.is_loading(),
            shown,
            scrub_bits,
            playing: p.is_playing(),
            muted: p.muted(),
            has_sound: p.has_sound(),
            size: p.natural_size(),
            duration_bits: p.duration().map(f64::to_bits),
            tick: shown.then(|| (p.time() * 4.0) as u64),
        }
    }

    /// Hashes only visible video presentation state (excluding idle-timer deadlines and hidden
    /// playback timestamps) so pointer moves and hidden playback don't rebuild the panel.
    pub fn version_hash(&self, h: &mut impl Hasher) {
        self.presentation().hash(h);
    }

    fn presentation_changed(&self) -> bool {
        let next = self.presentation();
        self.reported.replace(Some(next)) != Some(next)
    }

    fn step_overlay(&self, event: Event, tx: &mut Tx) -> bool {
        let mut state = self.overlay.get();
        let was_shown = state.shown();
        let was_loading = state == Overlay::Loading;
        if let Some(Effect::WakeAt(due)) = step(&mut state, event) {
            tx.wake_at(due);
        }
        self.overlay.set(state);
        was_shown != state.shown() || was_loading != (state == Overlay::Loading)
    }

    fn sync_time_update(&self, now: f64, tx: &mut Tx) -> bool {
        let mut state = self.time_update.get();
        let event = if self.player.is_playing() && self.controls_shown() {
            TimeUpdateEvent::Active { now }
        } else {
            TimeUpdateEvent::Inactive
        };
        let eff = step_time_update(&mut state, event);
        self.time_update.set(state);
        if let Some(due) = eff.wake_at {
            tx.wake_at(due);
        }
        eff.redraw
    }

    fn flush_pending_seek(&self) {
        let mut scrub = self.scrub.get();
        if matches!(scrub, Scrub::Dragging { preview: PreviewSeek::Pending(_), .. }) {
            let effects = step_scrub(&mut scrub, ScrubEvent::Frame);
            self.scrub.set(scrub);
            if let Some(to) = effects.seek {
                self.player.seek(to);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewSeek {
    Sent(f64),
    Pending(f64),
}

impl PreviewSeek {
    pub fn at(self) -> f64 {
        match self {
            Self::Sent(t) | Self::Pending(t) => t,
        }
    }
}

/// The timeline's drag (Chromium's range input): where it points, where it started (for cancel),
/// and whether the clip played when it started, so it plays on once let go.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Scrub {
    #[default]
    Idle,
    Dragging { preview: PreviewSeek, origin: f64, resume: bool },
}

#[derive(Clone, Copy, Debug)]
enum ScrubEvent {
    Down { at: f64, origin: f64, playing: bool },
    Move { at: f64 },
    Frame,
    Up { at: f64, cancelled: bool },
}

#[derive(Clone, Copy, Debug, Default)]
struct ScrubEffects {
    pause: bool,
    play: bool,
    seek: Option<f64>,
}

fn step_scrub(state: &mut Scrub, event: ScrubEvent) -> ScrubEffects {
    match (*state, event) {
        (Scrub::Idle, ScrubEvent::Down { at, origin, playing }) => {
            *state = Scrub::Dragging { preview: PreviewSeek::Sent(at), origin, resume: playing };
            ScrubEffects { pause: playing, play: false, seek: Some(at) }
        }
        (Scrub::Dragging { preview, origin, resume }, ScrubEvent::Down { at, .. } | ScrubEvent::Move { at }) => {
            if at != preview.at() {
                *state = Scrub::Dragging { preview: PreviewSeek::Pending(at), origin, resume };
            }
            ScrubEffects::default()
        }
        (Scrub::Dragging { preview: PreviewSeek::Pending(at), origin, resume }, ScrubEvent::Frame) => {
            *state = Scrub::Dragging { preview: PreviewSeek::Sent(at), origin, resume };
            ScrubEffects { pause: false, play: false, seek: Some(at) }
        }
        (Scrub::Dragging { preview, origin, resume }, ScrubEvent::Up { at, cancelled }) => {
            let target = if cancelled { origin } else { at };
            *state = Scrub::Idle;
            let already_sent = matches!(preview, PreviewSeek::Sent(t) if t == target);
            ScrubEffects { pause: false, play: resume, seek: (!already_sent).then_some(target) }
        }
        _ => ScrubEffects::default(),
    }
}

fn video_ref<'a>(host: &'a dyn FilesHost, sid: &str, path: &str) -> Option<&'a FileVideo> {
    host.files().sessions.get(sid)?.videos.get(path)
}

fn video_mut<'a>(host: &'a mut dyn FilesHost, sid: &str, path: &str) -> Option<&'a mut FileVideo> {
    host.files_mut().sessions.get_mut(sid)?.videos.get_mut(path)
}

/// Folds each open video's playback into its overlay, and moves a playing one's time on.
pub fn poll(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let mut loaded_changed = false;
    #[cfg(not(target_arch = "wasm32"))]
    while let Some((sid, path, attempt, res)) = host.files().auth_videos.take() {
        let waker = host.files().waker.clone();
        let clip = res.ok().and_then(|src| match src {
            AuthVideoSource::Stream { url, expires_in } => Some(FileVideo::with_ticket(&url, expires_in, waker)),
            AuthVideoSource::Temp(temp) => FileVideo::with_temp(temp, waker),
        });
        let effect = host.files_mut().auth_videos.land(&sid, &path, attempt, clip.is_some());
        if !host.files().sessions.contains_key(&sid) {
            continue;
        }
        let wrap = host.files().wrap;
        match effect {
            AuthVideoEffect::Install => {
                if let Some(clip) = clip
                    && let Some(ws) = host.files_mut().sessions.get_mut(&sid)
                {
                    let mut doc = wrap.doc(&path, "");
                    doc.set_binary(0);
                    ws.docs.insert(path.clone(), doc);
                    ws.videos.insert(path, clip);
                    loaded_changed = true;
                }
            }
            AuthVideoEffect::FallbackRead => {
                if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
                    ws.docs.insert(path.clone(), wrap.doc(&path, ""));
                }
                crate::ops::read_file(host, &sid, &path, true);
                loaded_changed = true;
            }
            AuthVideoEffect::None | AuthVideoEffect::Spawn { .. } => {}
        }
    }
    if host.files().sessions.values().all(|ws| ws.videos.is_empty()) {
        if loaded_changed {
            tx.animated();
        }
        return loaded_changed;
    }
    let now = tx.clock();
    let mut overlay_changed = false;
    let mut state_changed = false;
    for ws in host.files().sessions.values() {
        for v in ws.videos.values() {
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
    }
    if overlay_changed || state_changed {
        host.touch_files();
    }
    if overlay_changed || state_changed || loaded_changed {
        // Playback ticks must not snap another feature's motion in the same frame.
        // The time and scrubber keep their immediate updates in the controls subtree.
        tx.animated();
    }
    overlay_changed || state_changed || loaded_changed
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

pub(super) fn on_stage_press(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    toggle_play(host, sid, path, tx);
}

pub(super) fn on_stage_pointer_move(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    step_stage_overlay(host, sid, path, Event::Moved { now: tx.clock() }, tx);
}

pub(super) fn on_stage_hover_change(host: &mut dyn FilesHost, sid: &str, path: &str, inside: bool, tx: &mut Tx) {
    if inside {
        tx.live_only();
    } else {
        step_stage_overlay(host, sid, path, Event::Left, tx);
    }
}

pub(super) fn on_button_press(host: &mut dyn FilesHost, sid: &str, path: &str, press: fn(&mut FileVideo), tx: &mut Tx) {
    let Some(v) = video_mut(host, sid, path) else { return };
    let was_playing = v.player.is_playing();
    press(v);
    let now = tx.clock();
    let paused = !v.player.is_playing();
    let mut vis_changed = v.step_overlay(Event::Playback { paused, now }, tx);
    if was_playing && !paused {
        vis_changed |= v.step_overlay(Event::Moved { now }, tx);
    }
    commit_video_interaction(v, now, vis_changed, tx);
}

pub(super) fn on_timeline_drag(host: &mut dyn FilesHost, sid: &str, path: &str, d: &Drag, tx: &mut Tx) {
    let Some(v) = video_mut(host, sid, path) else { return };
    let duration = v.player.duration().unwrap_or(0.0);
    if !duration.is_finite() || duration <= 0.0 {
        tx.live_only();
        return;
    }
    let track = (d.w - 2.0 * TRACK_INSET).max(1.0);
    let at = ((d.x - TRACK_INSET) / track).clamp(0.0, 1.0) as f64 * duration;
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
}
