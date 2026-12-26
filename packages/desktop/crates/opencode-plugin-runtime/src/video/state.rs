//! Explicit lifecycle and scrub state machines for plugin video handles.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use rune::Waker;
use rune::{Player, PlayerState};

/// Resolved source handed to `Videos::open`.
pub enum VideoSource {
    Url(String),
    #[cfg(not(target_arch = "wasm32"))]
    File(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    AuthServer { server: opencode_kit::client::Server, path: String, ext: String },
    Invalid(String),
}

/// Caller's desired playback settings, applied immediately when active or once a download lands.
#[derive(Clone, Copy, Debug)]
pub struct VideoIntent {
    pub playing: bool,
    pub muted: bool,
    pub looping: bool,
    pub volume: f32,
    pub rate: f32,
    pub pending_seek: Option<f64>,
}

impl Default for VideoIntent {
    fn default() -> Self {
        Self { playing: false, muted: false, looping: false, volume: 1.0, rate: 1.0, pending_seek: None }
    }
}

impl VideoIntent {
    /// Legacy inline `ui.video({ src = ... })` defaults: playing, muted, looping.
    pub fn inline_defaults() -> Self {
        Self { playing: true, muted: true, looping: true, ..Self::default() }
    }
}

/// Last declarative `ui.video` prop values observed on a handle, enabling edge-triggered sync
/// that never fights imperative `Video:Pause` / `controls` button toggles.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LastProps {
    pub(super) playing: Option<bool>,
    pub(super) muted: Option<bool>,
    pub(super) looping: Option<bool>,
    pub(super) volume_bits: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PreviewSeek {
    Sent(f64),
    Pending(f64),
}

impl PreviewSeek {
    pub(super) fn at(self) -> f64 {
        match self {
            Self::Sent(t) | Self::Pending(t) => t,
        }
    }
}

/// Explicit scrub drag state machine for `ui.video({ controls = true })`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ScrubState {
    #[default]
    Idle,
    Dragging { preview: PreviewSeek, origin: f64, resume: bool },
}

/// Input event to `Videos::scrub`.
#[derive(Clone, Copy, Debug)]
pub enum ScrubEvent {
    Down { target: f64 },
    Move { target: f64 },
    Frame,
    Up { target: f64, cancelled: bool },
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ScrubEffects {
    pub(super) pause: bool,
    pub(super) play: bool,
    pub(super) seek: Option<f64>,
}

pub(super) fn step_scrub(state: &mut ScrubState, event: ScrubEvent, origin: f64, playing: bool) -> ScrubEffects {
    match (*state, event) {
        (ScrubState::Idle, ScrubEvent::Down { target }) => {
            *state = ScrubState::Dragging { preview: PreviewSeek::Sent(target), origin, resume: playing };
            ScrubEffects { pause: playing, play: false, seek: Some(target) }
        }
        (ScrubState::Dragging { preview, origin, resume }, ScrubEvent::Down { target } | ScrubEvent::Move { target }) => {
            if target != preview.at() {
                *state = ScrubState::Dragging { preview: PreviewSeek::Pending(target), origin, resume };
            }
            ScrubEffects::default()
        }
        (ScrubState::Dragging { preview: PreviewSeek::Pending(target), origin, resume }, ScrubEvent::Frame) => {
            *state = ScrubState::Dragging { preview: PreviewSeek::Sent(target), origin, resume };
            ScrubEffects { pause: false, play: false, seek: Some(target) }
        }
        (ScrubState::Dragging { preview, origin, resume }, ScrubEvent::Up { target, cancelled }) => {
            *state = ScrubState::Idle;
            let to = if cancelled { origin } else { target };
            let already_sent = matches!(preview, PreviewSeek::Sent(t) if t == to);
            ScrubEffects { pause: false, play: resume, seek: (!already_sent).then_some(to) }
        }
        _ => ScrubEffects::default(),
    }
}

/// Public status mapped directly to contract `VideoStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VideoStatus {
    Loading,
    Ready,
    Playing,
    Ended,
    Failed(String),
}

impl VideoStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Playing => "playing",
            Self::Ended => "ended",
            Self::Failed(_) => "failed",
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(err) => Some(err.as_str()),
            _ => None,
        }
    }

    pub(super) fn from_player(state: PlayerState) -> Self {
        match state {
            PlayerState::Loading => Self::Loading,
            PlayerState::Ready => Self::Ready,
            PlayerState::Playing => Self::Playing,
            PlayerState::Ended => Self::Ended,
            PlayerState::Failed(err) => Self::Failed(err),
            _ => Self::Loading,
        }
    }
}

/// Explicit lifecycle state machine for one plugin video handle.
pub(super) enum VideoPhase {
    #[cfg(not(target_arch = "wasm32"))]
    Downloading { attempt: u64 },
    Active {
        player: Player,
        status: VideoStatus,
        #[cfg(not(target_arch = "wasm32"))]
        _temp: Option<opencode_kit::client::TempMediaFile>,
    },
    Failed { error: String, transient: bool },
}

pub(super) enum VideoEvent {
    #[cfg(not(target_arch = "wasm32"))]
    Downloaded {
        attempt: u64,
        result: Result<opencode_kit::client::TempMediaFile, String>,
        waker: Option<Waker>,
    },
    Polled(PlayerState),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VideoEffect {
    None,
    Changed,
    #[cfg(not(target_arch = "wasm32"))]
    ApplyIntentAndChanged,
}

pub(super) fn step_phase(phase: VideoPhase, event: VideoEvent) -> (VideoPhase, VideoEffect) {
    match (phase, event) {
        #[cfg(not(target_arch = "wasm32"))]
        (VideoPhase::Downloading { attempt }, VideoEvent::Downloaded { attempt: a, result, waker }) if attempt == a => {
            match result {
                Ok(temp) => match temp.path_str() {
                    Some(path) => {
                        let player = Player::file(path);
                        if let Some(w) = waker {
                            player.set_waker(w);
                        }
                        let status = VideoStatus::from_player(player.state());
                        (
                            VideoPhase::Active { player, status, _temp: Some(temp) },
                            VideoEffect::ApplyIntentAndChanged,
                        )
                    }
                    None => (
                        VideoPhase::Failed { error: "invalid downloaded media path".into(), transient: false },
                        VideoEffect::Changed,
                    ),
                },
                Err(error) => (VideoPhase::Failed { error, transient: false }, VideoEffect::Changed),
            }
        }
        (
            VideoPhase::Active {
                player,
                status,
                #[cfg(not(target_arch = "wasm32"))]
                _temp,
            },
            VideoEvent::Polled(next_state),
        ) => {
            let next_status = VideoStatus::from_player(next_state);
            let eff = if next_status != status { VideoEffect::Changed } else { VideoEffect::None };
            (
                VideoPhase::Active {
                    player,
                    status: next_status,
                    #[cfg(not(target_arch = "wasm32"))]
                    _temp,
                },
                eff,
            )
        }
        (phase, _) => (phase, VideoEffect::None),
    }
}

/// Discrete presentation snapshot used for `Dep::VideoHandle` and `Video.Changed`.
/// Excludes continuous playback time so playing videos never cause 4 Hz VM redraw storms.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VideoSnapshot {
    pub has_player: bool,
    pub status: VideoStatus,
    pub playing: bool,
    pub muted: bool,
    pub looping: bool,
    pub volume_bits: u32,
    pub rate_bits: u32,
    pub duration_bits: u64,
    pub size: (u32, u32),
}

/// Read-only view returned to `Video:State`.
pub struct VideoInfo {
    pub status: VideoStatus,
    pub playing: bool,
    pub muted: bool,
    pub looping: bool,
    pub volume: f32,
    pub rate: f32,
    pub time: f64,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
}
