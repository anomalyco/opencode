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
    Io(String),
    Decode(String),
    #[cfg(not(target_arch = "wasm32"))]
    WorkerStopped,
    #[cfg(not(target_arch = "wasm32"))]
    Spawn(String),
}

impl LoadError {
    pub(super) fn format_message(&self) -> String {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::NotRegularFile => t!("rune.diagViewer.notRegularFile").to_owned(),
            Self::TooLarge => t!("rune.diagViewer.tooLarge").to_owned(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Io(msg) | Self::Spawn(msg) => msg.clone(),
            Self::Decode(msg) => msg.clone(),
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

/// Explicit per-window state for the offline `.runecap` time-travel viewer drawer.
#[derive(Default)]
pub(crate) enum CaptureDrawerState {
    #[default]
    Closed,
    #[cfg(not(target_arch = "wasm32"))]
    Picking {
        seq: u64,
        return_focus: Option<String>,
        previous: Option<Box<OpenContent>>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Loading {
        seq: u64,
        return_focus: Option<String>,
        source_label: String,
        rx: Option<Receiver<LoadOutcome>>,
    },
    Open {
        return_focus: Option<String>,
        source_label: String,
        viewer: Box<CaptureViewer>,
    },
    Failed {
        return_focus: Option<String>,
        source_label: String,
        message: String,
    },
}

impl CaptureDrawerState {
    /// Whether the modal drawer surface is currently visible in the window.
    #[inline]
    pub(crate) fn is_modal_visible(&self) -> bool {
        match self {
            Self::Closed => false,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Picking { previous, .. } => previous.is_some(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Loading { .. } => true,
            Self::Open { .. } | Self::Failed { .. } => true,
        }
    }

    pub(super) fn active_viewer(&self) -> Option<&CaptureViewer> {
        match self {
            Self::Open { viewer, .. } => Some(viewer),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Picking {
                previous: Some(prev),
                ..
            } => match prev.as_ref() {
                OpenContent::Open { viewer, .. } => Some(viewer),
                OpenContent::Failed { .. } => None,
            },
            _ => None,
        }
    }

    fn take_return_focus(&mut self) -> Option<String> {
        match self {
            Self::Closed => None,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Picking { return_focus, .. } | Self::Loading { return_focus, .. } => {
                return_focus.take()
            }
            Self::Open { return_focus, .. } | Self::Failed { return_focus, .. } => {
                return_focus.take()
            }
        }
    }
}

/// Inputs driving the `.runecap` viewer drawer state machine.
pub(super) enum Event {
    #[cfg(not(target_arch = "wasm32"))]
    RequestPicker {
        return_focus: Option<String>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    PickerPicked {
        seq: u64,
        path: PathBuf,
        source_label: String,
    },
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
    OpenPath {
        path: PathBuf,
        source_label: String,
        return_focus: Option<String>,
    },
    OpenBytes {
        bytes: Vec<u8>,
        source_label: String,
        return_focus: Option<String>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    LoadStarted {
        seq: u64,
        rx: Receiver<LoadOutcome>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    LoadFinished(LoadOutcome),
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
        ViewerState::Error { message, .. } => Err(LoadError::Decode(message.clone())),
        ViewerState::Empty => Err(LoadError::Decode(
            "Capture viewer produced empty state".to_owned(),
        )),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn alloc_seq(next_seq: &mut u64) -> u64 {
    *next_seq = next_seq.wrapping_add(1).max(1);
    *next_seq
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
            if matches!(state, CaptureDrawerState::Picking { .. }) {
                return Vec::new();
            }
            let was_visible = state.is_modal_visible();
            let seq = alloc_seq(next_seq);
            let prev_state = std::mem::take(state);
            let mut effects = Vec::new();
            let (kept_focus, previous) = match prev_state {
                CaptureDrawerState::Closed => (return_focus, None),
                CaptureDrawerState::Picking { .. } => unreachable!(),
                CaptureDrawerState::Loading {
                    return_focus: rf, ..
                } => {
                    effects.push(Effect::CancelWorker { min_seq: seq });
                    if was_visible {
                        effects.push(Effect::OverlayClosed {
                            return_focus: rf.clone(),
                        });
                    }
                    (rf, None)
                }
                CaptureDrawerState::Open {
                    return_focus: rf,
                    source_label,
                    mut viewer,
                } => {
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
                CaptureDrawerState::Failed {
                    return_focus: rf,
                    source_label,
                    message,
                } => (
                    rf,
                    Some(Box::new(OpenContent::Failed {
                        source_label,
                        message,
                    })),
                ),
            };
            *state = CaptureDrawerState::Picking {
                seq,
                return_focus: kept_focus,
                previous,
            };
            effects.push(Effect::OpenPicker { seq });
            effects.push(Effect::Redraw);
            effects
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::PickerPicked {
            seq,
            path,
            source_label,
        } => {
            let matches_seq =
                matches!(state, CaptureDrawerState::Picking { seq: cur, .. } if *cur == seq);
            if !matches_seq {
                return Vec::new();
            }
            let was_visible = state.is_modal_visible();
            let return_focus = state.take_return_focus();
            let load_seq = alloc_seq(next_seq);
            *state = CaptureDrawerState::Loading {
                seq: load_seq,
                return_focus: return_focus.clone(),
                source_label: source_label.clone(),
                rx: None,
            };
            let mut effects = vec![Effect::CancelWorker { min_seq: load_seq }];
            if !was_visible {
                effects.push(Effect::OverlayOpened { return_focus });
            }
            effects.push(Effect::SpawnLoad {
                seq: load_seq,
                source: LoadSource::Path(path),
                source_label,
            });
            effects.push(Effect::Redraw);
            effects
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::PickerCancelled { seq } => {
            let matches_seq =
                matches!(state, CaptureDrawerState::Picking { seq: cur, .. } if *cur == seq);
            if !matches_seq {
                return Vec::new();
            }
            let CaptureDrawerState::Picking {
                return_focus,
                previous,
                ..
            } = std::mem::take(state)
            else {
                return Vec::new();
            };
            *state = match previous {
                Some(prev) => match *prev {
                    OpenContent::Open {
                        source_label,
                        viewer,
                    } => CaptureDrawerState::Open {
                        return_focus,
                        source_label,
                        viewer,
                    },
                    OpenContent::Failed {
                        source_label,
                        message,
                    } => CaptureDrawerState::Failed {
                        return_focus,
                        source_label,
                        message,
                    },
                },
                None => CaptureDrawerState::Closed,
            };
            vec![Effect::Redraw]
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::PickerFailed { seq, message } => {
            let matches_seq =
                matches!(state, CaptureDrawerState::Picking { seq: cur, .. } if *cur == seq);
            if !matches_seq {
                return Vec::new();
            }
            let was_visible = state.is_modal_visible();
            let return_focus = state.take_return_focus();
            *state = CaptureDrawerState::Failed {
                return_focus: return_focus.clone(),
                source_label: String::new(),
                message,
            };
            let mut effects = Vec::new();
            if !was_visible {
                effects.push(Effect::OverlayOpened { return_focus });
            }
            effects.push(Effect::Redraw);
            effects
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::OpenPath {
            path,
            source_label,
            return_focus,
        } => {
            let was_visible = state.is_modal_visible();
            let kept_focus = if was_visible {
                state.take_return_focus()
            } else {
                return_focus
            };
            let load_seq = alloc_seq(next_seq);
            *state = CaptureDrawerState::Loading {
                seq: load_seq,
                return_focus: kept_focus.clone(),
                source_label: source_label.clone(),
                rx: None,
            };
            let mut effects = vec![Effect::CancelWorker { min_seq: load_seq }];
            if !was_visible {
                effects.push(Effect::OverlayOpened {
                    return_focus: kept_focus,
                });
            }
            effects.push(Effect::SpawnLoad {
                seq: load_seq,
                source: LoadSource::Path(path),
                source_label,
            });
            effects.push(Effect::Redraw);
            effects
        }
        Event::OpenBytes {
            bytes,
            source_label,
            return_focus,
        } => {
            let was_visible = state.is_modal_visible();
            let kept_focus = if was_visible {
                state.take_return_focus()
            } else {
                return_focus
            };
            let mut effects = Vec::new();
            #[cfg(not(target_arch = "wasm32"))]
            {
                let load_seq = alloc_seq(next_seq);
                effects.push(Effect::CancelWorker { min_seq: load_seq });
                if bytes.len() > MAX_DECODE_BYTES {
                    *state = CaptureDrawerState::Failed {
                        return_focus: kept_focus.clone(),
                        source_label,
                        message: LoadError::TooLarge.format_message(),
                    };
                    if !was_visible {
                        effects.push(Effect::OverlayOpened {
                            return_focus: kept_focus,
                        });
                    }
                    effects.push(Effect::Redraw);
                    return effects;
                }
                *state = CaptureDrawerState::Loading {
                    seq: load_seq,
                    return_focus: kept_focus.clone(),
                    source_label: source_label.clone(),
                    rx: None,
                };
                if !was_visible {
                    effects.push(Effect::OverlayOpened {
                        return_focus: kept_focus,
                    });
                }
                effects.push(Effect::SpawnLoad {
                    seq: load_seq,
                    source: LoadSource::Bytes(bytes),
                    source_label,
                });
                effects.push(Effect::Redraw);
            }
            #[cfg(target_arch = "wasm32")]
            {
                match decode_bytes(bytes, &source_label) {
                    Ok(viewer) => {
                        *state = CaptureDrawerState::Open {
                            return_focus: kept_focus.clone(),
                            source_label,
                            viewer,
                        };
                    }
                    Err(err) => {
                        *state = CaptureDrawerState::Failed {
                            return_focus: kept_focus.clone(),
                            source_label,
                            message: err.format_message(),
                        };
                    }
                }
                if !was_visible {
                    effects.push(Effect::OverlayOpened {
                        return_focus: kept_focus,
                    });
                }
                effects.push(Effect::Redraw);
            }
            effects
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadStarted { seq, rx } => {
            if let CaptureDrawerState::Loading {
                seq: cur,
                rx: slot_rx,
                ..
            } = state
                && *cur == seq
            {
                *slot_rx = Some(rx);
            }
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadFinished(outcome) => {
            let matches_seq = matches!(state, CaptureDrawerState::Loading { seq: cur, .. } if *cur == outcome.seq);
            if !matches_seq {
                return Vec::new();
            }
            let return_focus = state.take_return_focus();
            *state = match outcome.result {
                Ok(viewer) => CaptureDrawerState::Open {
                    return_focus,
                    source_label: outcome.source_label,
                    viewer,
                },
                Err(err) => CaptureDrawerState::Failed {
                    return_focus,
                    source_label: outcome.source_label,
                    message: err.format_message(),
                },
            };
            vec![Effect::Redraw]
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadChannelClosed { seq } => {
            let matches_seq =
                matches!(state, CaptureDrawerState::Loading { seq: cur, .. } if *cur == seq);
            if !matches_seq {
                return Vec::new();
            }
            let CaptureDrawerState::Loading {
                return_focus,
                source_label,
                ..
            } = std::mem::take(state)
            else {
                return Vec::new();
            };
            *state = CaptureDrawerState::Failed {
                return_focus,
                source_label,
                message: LoadError::WorkerStopped.format_message(),
            };
            vec![Effect::Redraw]
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::LoadSpawnFailed { seq, message } => {
            let matches_seq =
                matches!(state, CaptureDrawerState::Loading { seq: cur, .. } if *cur == seq);
            if !matches_seq {
                return Vec::new();
            }
            let CaptureDrawerState::Loading {
                return_focus,
                source_label,
                ..
            } = std::mem::take(state)
            else {
                return Vec::new();
            };
            *state = CaptureDrawerState::Failed {
                return_focus,
                source_label,
                message: LoadError::Spawn(message).format_message(),
            };
            vec![Effect::Redraw]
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
