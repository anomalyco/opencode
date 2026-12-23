//! Pure explicit state machine for the offline `.runecap` time-travel viewer drawer.
//!
//! Zero `std::fs` or wall-clock dependencies so state transitions and in-memory decode compile
//! identically on desktop and `wasm32`. Every phase carries only the data valid in that phase,
//! and monotonic `seq` generations ensure closing or reopening while a background read/decode is
//! in flight can never resurrect a stale capture.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::Receiver;

use opencode_i18n::t;
use rune::rewind::capture::MAX_DECODE_BYTES;
#[cfg(not(target_arch = "wasm32"))]
use rune::rewind::capture::viewer::ViewerEvent;
use rune::rewind::capture::viewer::{CaptureViewer, ViewerState};

/// Input source for a bounded background viewer load.
#[cfg(not(target_arch = "wasm32"))]
pub(super) enum LoadSource {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

/// Typed load failure produced off the UI thread and formatted via `I18N` on the UI thread.
pub(super) enum LoadError {
    #[cfg(not(target_arch = "wasm32"))]
    NotRegularFile,
    TooLarge,
    #[cfg(not(target_arch = "wasm32"))]
    Io(Box<str>),
    Decode(Box<str>),
    #[cfg(not(target_arch = "wasm32"))]
    WorkerStopped,
    #[cfg(not(target_arch = "wasm32"))]
    Spawn(Box<str>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<LoadError>() <= 24);

impl LoadError {
    pub(super) fn format_message(&self) -> String {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::NotRegularFile => t!("rune.diagViewer.notRegularFile").to_owned(),
            Self::TooLarge => t!("rune.diagViewer.tooLarge").to_owned(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Io(msg) | Self::Spawn(msg) => msg.as_ref().to_owned(),
            Self::Decode(msg) => msg.as_ref().to_owned(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::WorkerStopped => t!("rune.diagViewer.workerStopped").to_owned(),
        }
    }
}

/// Result delivered by the single bounded off-UI decode/index worker.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct LoadOutcome {
    pub(super) seq: u64,
    pub(super) source_label: String,
    pub(super) result: Result<Box<CaptureViewer>, LoadError>,
}

/// Previously visible drawer content preserved only while an OS file picker is open from inside
/// an already-open drawer, so cancelling the picker returns cleanly to what was open.
#[cfg(not(target_arch = "wasm32"))]
pub(super) enum OpenContent {
    Open {
        source_label: String,
        viewer: Box<CaptureViewer>,
    },
    Failed {
        source_label: String,
        message: String,
    },
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct PickingState {
    pub(super) seq: u64,
    pub(super) return_focus: Option<String>,
    pub(super) previous: Option<Box<OpenContent>>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct LoadingState {
    pub(super) seq: u64,
    pub(super) return_focus: Option<String>,
    pub(super) source_label: String,
    pub(super) rx: Option<Receiver<LoadOutcome>>,
}

pub(super) struct OpenState {
    pub(super) return_focus: Option<String>,
    pub(super) source_label: String,
    pub(super) viewer: Box<CaptureViewer>,
}

pub(super) struct FailedState {
    pub(super) return_focus: Option<String>,
    pub(super) source_label: String,
    pub(super) message: String,
}

/// Explicit per-window state for the offline `.runecap` time-travel viewer drawer.
#[derive(Default)]
pub(crate) enum CaptureDrawerState {
    #[default]
    Closed,
    #[cfg(not(target_arch = "wasm32"))]
    Picking(Box<PickingState>),
    #[cfg(not(target_arch = "wasm32"))]
    Loading(Box<LoadingState>),
    Open(Box<OpenState>),
    Failed(Box<FailedState>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CaptureDrawerState>() <= 16);

impl CaptureDrawerState {
    /// Whether the modal drawer surface is currently visible in the window.
    #[inline]
    pub(crate) fn is_modal_visible(&self) -> bool {
        match self {
            Self::Closed => false,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Picking(p) => p.previous.is_some(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Loading(_) => true,
            Self::Open(_) | Self::Failed(_) => true,
        }
    }

    pub(super) fn active_viewer(&self) -> Option<&CaptureViewer> {
        match self {
            Self::Open(o) => Some(&o.viewer),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Picking(p) => match p.previous.as_deref() {
                Some(OpenContent::Open { viewer, .. }) => Some(viewer),
                Some(OpenContent::Failed { .. }) | None => None,
            },
            _ => None,
        }
    }

    fn take_return_focus(&mut self) -> Option<String> {
        match self {
            Self::Closed => None,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Picking(p) => p.return_focus.take(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Loading(l) => l.return_focus.take(),
            Self::Open(o) => o.return_focus.take(),
            Self::Failed(f) => f.return_focus.take(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_picking_seq(&self, expected: u64) -> bool {
        matches!(self, Self::Picking(p) if p.seq == expected)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_loading_seq(&self, expected: u64) -> bool {
        matches!(self, Self::Loading(l) if l.seq == expected)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct PickerPickedPayload {
    pub(super) seq: u64,
    pub(super) path: PathBuf,
    pub(super) source_label: String,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct OpenPathPayload {
    pub(super) path: PathBuf,
    pub(super) source_label: String,
    pub(super) return_focus: Option<String>,
}

pub(super) struct OpenBytesPayload {
    pub(super) bytes: Vec<u8>,
    pub(super) source_label: String,
    pub(super) return_focus: Option<String>,
}

/// Inputs driving the `.runecap` viewer drawer state machine.
pub(super) enum Event {
    #[cfg(not(target_arch = "wasm32"))]
    RequestPicker {
        return_focus: Option<String>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    PickerPicked(Box<PickerPickedPayload>),
    #[cfg(not(target_arch = "wasm32"))]
    PickerCancelled {
        seq: u64,
    },
    #[cfg(not(target_arch = "wasm32"))]
    PickerFailed {
        seq: u64,
        message: String,
    },
    #[cfg(not(target_arch = "wasm32"))]
    OpenPath(Box<OpenPathPayload>),
    OpenBytes(Box<OpenBytesPayload>),
    #[cfg(not(target_arch = "wasm32"))]
    LoadStarted {
        seq: u64,
        rx: Receiver<LoadOutcome>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    LoadFinished(Box<LoadOutcome>),
    #[cfg(not(target_arch = "wasm32"))]
    LoadChannelClosed {
        seq: u64,
    },
    #[cfg(not(target_arch = "wasm32"))]
    LoadSpawnFailed {
        seq: u64,
        message: String,
    },
    Close,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Event>() <= 48);

/// Side effects requested by [`step`] for the desktop host to execute.
pub(super) enum Effect {
    #[cfg(not(target_arch = "wasm32"))]
    CancelWorker {
        min_seq: u64,
    },
    #[cfg(not(target_arch = "wasm32"))]
    OpenPicker {
        seq: u64,
    },
    #[cfg(not(target_arch = "wasm32"))]
    SpawnLoad {
        seq: u64,
        source: LoadSource,
        source_label: String,
    },
    OverlayOpened {
        return_focus: Option<String>,
    },
    OverlayClosed {
        return_focus: Option<String>,
    },
    Redraw,
}

/// Decodes and indexes bounded untrusted `.runecap` v1 bytes into a live [`CaptureViewer`].
pub(super) fn decode_bytes(
    bytes: Vec<u8>,
    source_label: &str,
) -> Result<Box<CaptureViewer>, LoadError> {
    if bytes.len() > MAX_DECODE_BYTES {
        return Err(LoadError::TooLarge);
    }
    let viewer = CaptureViewer::from_bytes(bytes, Some(source_label.to_owned()));
    match viewer.state() {
        ViewerState::Loaded(_) => Ok(Box::new(viewer)),
        ViewerState::Error { message, .. } => Err(LoadError::Decode(message.clone().into_boxed_str())),
        ViewerState::Empty => Err(LoadError::Decode(
            "Capture viewer produced empty state".into(),
        )),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn alloc_seq(next_seq: &mut u64) -> u64 {
    *next_seq = next_seq.wrapping_add(1).max(1);
    *next_seq
}

fn kept_return_focus(state: &mut CaptureDrawerState, fallback: Option<String>) -> (bool, Option<String>) {
    let was_visible = state.is_modal_visible();
    let focus = if was_visible { state.take_return_focus() } else { fallback };
    (was_visible, focus)
}

fn push_open_redraw(effects: &mut Vec<Effect>, was_visible: bool, return_focus: Option<String>) {
    if !was_visible {
        effects.push(Effect::OverlayOpened { return_focus });
    }
    effects.push(Effect::Redraw);
}

#[cfg(not(target_arch = "wasm32"))]
fn begin_loading(
    next_seq: &mut u64,
    state: &mut CaptureDrawerState,
    was_visible: bool,
    return_focus: Option<String>,
    source_label: String,
    source: LoadSource,
) -> Vec<Effect> {
    let seq = alloc_seq(next_seq);
    *state = CaptureDrawerState::Loading(Box::new(LoadingState {
        seq,
        return_focus: return_focus.clone(),
        source_label: source_label.clone(),
        rx: None,
    }));
    let mut effects = vec![Effect::CancelWorker { min_seq: seq }];
    if !was_visible {
        effects.push(Effect::OverlayOpened { return_focus });
    }
    effects.push(Effect::SpawnLoad { seq, source, source_label });
    effects.push(Effect::Redraw);
    effects
}

#[cfg(not(target_arch = "wasm32"))]
fn fail_loading(state: &mut CaptureDrawerState, seq: u64, err: LoadError) -> Vec<Effect> {
    if !state.is_loading_seq(seq) {
        return Vec::new();
    }
    let CaptureDrawerState::Loading(loading) = std::mem::take(state) else {
        return Vec::new();
    };
    let LoadingState { return_focus, source_label, .. } = *loading;
    *state = CaptureDrawerState::Failed(Box::new(FailedState {
        return_focus,
        source_label,
        message: err.format_message(),
    }));
    vec![Effect::Redraw]
}

/// Pure transition function for the offline `.runecap` viewer drawer.
pub(super) fn step(
    #[cfg(not(target_arch = "wasm32"))] next_seq: &mut u64,
    state: &mut CaptureDrawerState,
    event: Event,
) -> Vec<Effect> {
    match event {
        #[cfg(not(target_arch = "wasm32"))]
        Event::RequestPicker { return_focus } => {
            if matches!(state, CaptureDrawerState::Picking(_)) {
                return Vec::new();
            }
            let was_visible = state.is_modal_visible();
            let seq = alloc_seq(next_seq);
            let prev_state = std::mem::take(state);
            let mut effects = Vec::new();
            let (kept_focus, previous) = match prev_state {
                CaptureDrawerState::Closed => (return_focus, None),
                CaptureDrawerState::Picking(_) => unreachable!(),
                CaptureDrawerState::Loading(loading) => {
                    let rf = loading.return_focus;
                    effects.push(Effect::CancelWorker { min_seq: seq });
                    if was_visible {
                        effects.push(Effect::OverlayClosed {
                            return_focus: rf.clone(),
                        });
                    }
                    (rf, None)
                }
                CaptureDrawerState::Open(open) => {
                    let OpenState {
                        return_focus: rf,
                        source_label,
                        mut viewer,
                    } = *open;
                    // Pause playback while the OS file dialog is on top.
                    let _ = viewer.dispatch(ViewerEvent::Pause, None);
                    (
                        rf,
                        Some(Box::new(OpenContent::Open {
                            source_label,
                            viewer,
                        })),
                    )
                }
                CaptureDrawerState::Failed(failed) => {
                    let FailedState {
                        return_focus: rf,
                        source_label,
                        message,
                    } = *failed;
                    (
                        rf,
                        Some(Box::new(OpenContent::Failed {
                            source_label,
                            message,
                        })),
                    )
                }
            };
            *state = CaptureDrawerState::Picking(Box::new(PickingState {
                seq,
                return_focus: kept_focus,
                previous,
            }));
            effects.push(Effect::OpenPicker { seq });
            effects.push(Effect::Redraw);
            effects
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::PickerPicked(picked) => {
            let PickerPickedPayload { seq, path, source_label } = *picked;
            if !state.is_picking_seq(seq) {
                return Vec::new();
            }
            let was_visible = state.is_modal_visible();
            let return_focus = state.take_return_focus();
            begin_loading(next_seq, state, was_visible, return_focus, source_label, LoadSource::Path(path))
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::PickerCancelled { seq } => {
            if !state.is_picking_seq(seq) {
                return Vec::new();
            }
            let CaptureDrawerState::Picking(picking) = std::mem::take(state) else {
                return Vec::new();
            };
            let PickingState { return_focus, previous, .. } = *picking;
            *state = match previous {
                Some(prev) => match *prev {
                    OpenContent::Open { source_label, viewer } => {
                        CaptureDrawerState::Open(Box::new(OpenState { return_focus, source_label, viewer }))
                    }
                    OpenContent::Failed { source_label, message } => {
                        CaptureDrawerState::Failed(Box::new(FailedState { return_focus, source_label, message }))
                    }
                },
                None => CaptureDrawerState::Closed,
            };
            vec![Effect::Redraw]
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::PickerFailed { seq, message } => {
            if !state.is_picking_seq(seq) {
                return Vec::new();
            }
            let was_visible = state.is_modal_visible();
            let return_focus = state.take_return_focus();
            *state = CaptureDrawerState::Failed(Box::new(FailedState {
                return_focus: return_focus.clone(),
                source_label: String::new(),
                message,
            }));
            let mut effects = Vec::new();
            push_open_redraw(&mut effects, was_visible, return_focus);
            effects
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::OpenPath(open) => {
            let OpenPathPayload { path, source_label, return_focus } = *open;
            let (was_visible, kept_focus) = kept_return_focus(state, return_focus);
            begin_loading(next_seq, state, was_visible, kept_focus, source_label, LoadSource::Path(path))
        }
        Event::OpenBytes(open) => {
            let OpenBytesPayload { bytes, source_label, return_focus } = *open;
            let (was_visible, kept_focus) = kept_return_focus(state, return_focus);
            #[cfg(not(target_arch = "wasm32"))]
            {
                if bytes.len() > MAX_DECODE_BYTES {
                    let load_seq = alloc_seq(next_seq);
                    *state = CaptureDrawerState::Failed(Box::new(FailedState {
                        return_focus: kept_focus.clone(),
                        source_label,
                        message: LoadError::TooLarge.format_message(),
                    }));
                    let mut effects = vec![Effect::CancelWorker { min_seq: load_seq }];
                    push_open_redraw(&mut effects, was_visible, kept_focus);
                    return effects;
                }
                begin_loading(next_seq, state, was_visible, kept_focus, source_label, LoadSource::Bytes(bytes))
            }
            #[cfg(target_arch = "wasm32")]
            {
                *state = match decode_bytes(bytes, &source_label) {
                    Ok(viewer) => CaptureDrawerState::Open(Box::new(OpenState {
                        return_focus: kept_focus.clone(),
                        source_label,
                        viewer,
                    })),
                    Err(err) => CaptureDrawerState::Failed(Box::new(FailedState {
                        return_focus: kept_focus.clone(),
                        source_label,
                        message: err.format_message(),
                    })),
                };
                let mut effects = Vec::new();
                push_open_redraw(&mut effects, was_visible, kept_focus);
                effects
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadStarted { seq, rx } => {
            if let CaptureDrawerState::Loading(loading) = state
                && loading.seq == seq
            {
                loading.rx = Some(rx);
            }
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadFinished(outcome) => {
            if !state.is_loading_seq(outcome.seq) {
                return Vec::new();
            }
            let return_focus = state.take_return_focus();
            let outcome = *outcome;
            *state = match outcome.result {
                Ok(viewer) => CaptureDrawerState::Open(Box::new(OpenState {
                    return_focus,
                    source_label: outcome.source_label,
                    viewer,
                })),
                Err(err) => CaptureDrawerState::Failed(Box::new(FailedState {
                    return_focus,
                    source_label: outcome.source_label,
                    message: err.format_message(),
                })),
            };
            vec![Effect::Redraw]
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadChannelClosed { seq } => fail_loading(state, seq, LoadError::WorkerStopped),
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadSpawnFailed { seq, message } => {
            fail_loading(state, seq, LoadError::Spawn(message.into_boxed_str()))
        }
        Event::Close => {
            let was_visible = state.is_modal_visible();
            let was_closed = matches!(state, CaptureDrawerState::Closed);
            let return_focus = state.take_return_focus();
            *state = CaptureDrawerState::Closed;
            let mut effects = Vec::new();
            #[cfg(not(target_arch = "wasm32"))]
            {
                let cancel_seq = alloc_seq(next_seq);
                effects.push(Effect::CancelWorker {
                    min_seq: cancel_seq,
                });
            }
            if was_visible {
                effects.push(Effect::OverlayClosed { return_focus });
            }
            if !was_closed {
                effects.push(Effect::Redraw);
            }
            effects
        }
    }
}
