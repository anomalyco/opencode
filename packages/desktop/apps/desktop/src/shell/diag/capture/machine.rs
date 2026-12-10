//! Pure explicit state machine for `.runecap` v1 diagnostic captures (`Save` and `Inspect`).
//!
//! Zero filesystem, thread, or UI calls: every phase carries only the fields valid in that phase,
//! `CaptureDestination::Inspect` never enters OS Save-dialog or disk-write phases, and every
//! asynchronous boundary (`FrameHandoff`, `"runecap-encode"`, OS Save dialog, `"runecap-save"`)
//! is fenced by `(window_gen, attempt)` ([`CaptureFence`]) plus terminal [`Phase::Closed`].

use std::path::PathBuf;
use std::sync::mpsc;

use rune::rewind::capture::Runecap;

use super::io::{
    DestinationPath, FrozenCapture, FrozenMeta, FrozenResult, PreparedResult, WriteFailure,
};

/// Monotonic `(window_gen, attempt)` fence carried across `FrameHandoff`, off-UI encoding, OS Save
/// dialog callbacks, and off-UI disk writes so cancelled, superseded, or closed-window completions
/// are rejected deterministically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CaptureFence {
    pub(super) window_gen: u64,
    pub(super) attempt: u64,
}

/// Narrow UI status projected to `PerfPanel`'s main-window wrapper (`3` discrete states; constant
/// [`Self::Idle`] across all ordinary frames).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LiveInspectStatus {
    #[default]
    Idle,
    /// Waiting for the next presented frame or off-UI `encode_strict` for live inspection.
    Capturing,
    /// A `diag.save_capture` flow is currently active in this window.
    SaveBusy,
}

/// Requested destination for a newly armed `.runecap` capture.
pub(super) enum CaptureDestination {
    /// Prompt via the native OS Save dialog and write atomically to disk (`diag.save_capture`).
    Save,
    /// Open directly in `shell::diag::viewer` via `open_bytes` with zero dialogs.
    Inspect { return_focus: Option<String> },
}

/// Which workflow initiated a failed capture (selects the localized failure toast title).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FailOrigin {
    Save,
    Inspect,
}

/// Validated destination state carried while a frame snapshot is being prepared or encoded.
pub(super) enum ActiveTarget {
    Save { waiting_toast: u64 },
    Inspect { return_focus: Option<String> },
}

impl ActiveTarget {
    const fn origin(&self) -> FailOrigin {
        match self {
            Self::Save { .. } => FailOrigin::Save,
            Self::Inspect { .. } => FailOrigin::Inspect,
        }
    }

    const fn waiting_toast(&self) -> Option<u64> {
        match self {
            Self::Save { waiting_toast } => Some(*waiting_toast),
            Self::Inspect { .. } => None,
        }
    }
}

/// Explicit toast handle for busy-pulse reminders while the native Save dialog is open.
#[derive(Clone, Copy, Default)]
pub(super) enum PickingToast {
    #[default]
    None,
    Shown(u64),
}

impl PickingToast {
    const fn id(self) -> Option<u64> {
        match self {
            Self::None => None,
            Self::Shown(id) => Some(id),
        }
    }
}

pub(super) struct EncodeOutcome {
    pub(super) fence: CaptureFence,
    pub(super) result: FrozenResult,
}

pub(super) struct WriteOutcome {
    pub(super) fence: CaptureFence,
    pub(super) result: Result<(PathBuf, FrozenMeta), WriteFailure>,
}

pub(super) enum FailDetail {
    Plain(String),
    WorkerStopped,
}

#[derive(Clone, Copy)]
pub(super) enum BusyKind {
    SaveCapturing { fence: CaptureFence },
    InspectCapturing,
    Picking { fence: CaptureFence },
    Writing { fence: CaptureFence },
}

#[derive(Default)]
pub(super) enum Phase {
    #[default]
    Idle,
    /// Transitional state while creating any initial waiting toast and arming `FrameHandoff`.
    StartingCapture {
        fence: CaptureFence,
        destination: CaptureDestination,
    },
    /// Waiting for the next drawn frame so `on_frame_drawn` can run `prepare_from_runtime`.
    Capturing {
        fence: CaptureFence,
        target: ActiveTarget,
    },
    /// Transitional state while enqueuing `prepared` onto the `"runecap-encode"` worker.
    StartingEncode {
        fence: CaptureFence,
        target: ActiveTarget,
    },
    /// Background `"runecap-encode"` worker is running `encode_runecap` (streaming JSON +
    /// interval-preserving proportional trim + BLAKE3) so only `<= 512 KiB` returns.
    Encoding {
        fence: CaptureFence,
        target: ActiveTarget,
        rx: mpsc::Receiver<EncodeOutcome>,
    },
    /// Native Save dialog is open (`CaptureDestination::Save` only); holds the encoded capture
    /// (`<= 512 KiB`) until saved or cancelled so live frames do not drift while browsing folders.
    Picking {
        fence: CaptureFence,
        frozen: Box<FrozenCapture>,
        picking_toast: PickingToast,
    },
    /// Transitional state while spawning `"runecap-save"` and showing the saving toast.
    StartingWrite { fence: CaptureFence },
    /// Background `"runecap-save"` thread is writing the encoded `.runecap` v1 bundle.
    Writing {
        fence: CaptureFence,
        waiting_toast: u64,
        rx: mpsc::Receiver<WriteOutcome>,
    },
    /// Terminal state entered on window teardown (`on_close`); rejects all late completions.
    Closed,
}

impl Phase {
    #[inline]
    pub(super) const fn live_inspect_status(&self) -> LiveInspectStatus {
        match self {
            Self::Idle | Self::Closed => LiveInspectStatus::Idle,
            Self::StartingCapture {
                destination: CaptureDestination::Inspect { .. },
                ..
            }
            | Self::Capturing {
                target: ActiveTarget::Inspect { .. },
                ..
            }
            | Self::StartingEncode {
                target: ActiveTarget::Inspect { .. },
                ..
            }
            | Self::Encoding {
                target: ActiveTarget::Inspect { .. },
                ..
            } => LiveInspectStatus::Capturing,
            Self::StartingCapture {
                destination: CaptureDestination::Save,
                ..
            }
            | Self::Capturing {
                target: ActiveTarget::Save { .. },
                ..
            }
            | Self::StartingEncode {
                target: ActiveTarget::Save { .. },
                ..
            }
            | Self::Encoding {
                target: ActiveTarget::Save { .. },
                ..
            }
            | Self::Picking { .. }
            | Self::StartingWrite { .. }
            | Self::Writing { .. } => LiveInspectStatus::SaveBusy,
        }
    }

    #[inline]
    pub(super) const fn has_active_inspect(&self) -> bool {
        matches!(self.live_inspect_status(), LiveInspectStatus::Capturing)
    }

    #[inline]
    pub(super) fn matches_capturing(&self, expected: CaptureFence) -> bool {
        matches!(self, Self::Capturing { fence, .. } if *fence == expected)
    }

    const fn active_toast(&self) -> Option<u64> {
        match self {
            Self::Capturing { target, .. }
            | Self::StartingEncode { target, .. }
            | Self::Encoding { target, .. } => target.waiting_toast(),
            Self::Picking { picking_toast, .. } => picking_toast.id(),
            Self::Writing { waiting_toast, .. } => Some(*waiting_toast),
            Self::Idle
            | Self::StartingCapture { .. }
            | Self::StartingWrite { .. }
            | Self::Closed => None,
        }
    }
}

#[derive(Default)]
pub(super) struct CaptureMachine {
    window_epoch: u64,
    next_attempt: u64,
    pub(super) phase: Phase,
}

impl CaptureMachine {
    fn alloc_fence(&mut self) -> CaptureFence {
        let window_gen = self.window_epoch.wrapping_add(1).max(1);
        self.next_attempt = self.next_attempt.wrapping_add(1).max(1);
        CaptureFence {
            window_gen,
            attempt: self.next_attempt,
        }
    }

    fn bump_attempt(&mut self) {
        self.next_attempt = self.next_attempt.wrapping_add(1).max(1);
    }

    fn bump_window_gen(&mut self) {
        self.window_epoch = self.window_epoch.wrapping_add(1);
        self.bump_attempt();
    }
}

pub(super) enum Event {
    Request {
        destination: CaptureDestination,
    },
    SaveCaptureArmed {
        fence: CaptureFence,
        waiting_toast: u64,
    },
    InspectCaptureArmed {
        fence: CaptureFence,
    },
    WaitingToastUpdated {
        fence: CaptureFence,
        toast_id: u64,
    },
    PickingToastUpdated {
        fence: CaptureFence,
        toast_id: u64,
    },
    Prepared {
        fence: CaptureFence,
        result: PreparedResult,
    },
    EncodeStarted {
        fence: CaptureFence,
        rx: mpsc::Receiver<EncodeOutcome>,
    },
    EncodeSpawnFailed {
        fence: CaptureFence,
        why: String,
    },
    EncodeFinished(EncodeOutcome),
    EncodeChannelClosed {
        fence: CaptureFence,
    },
    DialogPicked {
        fence: CaptureFence,
        dest: DestinationPath,
    },
    DialogCancelled {
        fence: CaptureFence,
    },
    DialogFailed {
        fence: CaptureFence,
        why: String,
    },
    WriteStarted {
        fence: CaptureFence,
        waiting_toast: u64,
        rx: mpsc::Receiver<WriteOutcome>,
    },
    WriteSpawnFailed {
        fence: CaptureFence,
        why: String,
    },
    WriteFinished(WriteOutcome),
    WriteChannelClosed {
        fence: CaptureFence,
    },
    CancelInspect,
    Close,
}

pub(super) enum Effect {
    None,
    DismissToast(u64),
    AbortCapture {
        dismiss_toast: Option<u64>,
    },
    BeginSaveCapture {
        fence: CaptureFence,
    },
    BeginInspectCapture {
        fence: CaptureFence,
    },
    ArmFramePrepare {
        fence: CaptureFence,
    },
    BeginEncode {
        fence: CaptureFence,
        prepared: Box<Runecap>,
    },
    PulseBusy(BusyKind),
    OpenSaveDialog {
        fence: CaptureFence,
        waiting_toast: u64,
    },
    OpenViewer {
        frozen: Box<FrozenCapture>,
        return_focus: Option<String>,
    },
    BeginWrite {
        fence: CaptureFence,
        dest: DestinationPath,
        frozen: Box<FrozenCapture>,
        dismiss_toast: Option<u64>,
    },
    Fail {
        origin: FailOrigin,
        dismiss_toast: Option<u64>,
        detail: FailDetail,
    },
    WriteComplete {
        waiting_toast: u64,
        result: Result<(PathBuf, FrozenMeta), WriteFailure>,
    },
}

pub(super) fn step(state: &mut CaptureMachine, event: Event) -> Effect {
    match (std::mem::take(&mut state.phase), event) {
        (Phase::Closed, ev) => {
            state.phase = Phase::Closed;
            match ev {
                Event::SaveCaptureArmed { waiting_toast, .. }
                | Event::WriteStarted { waiting_toast, .. } => Effect::DismissToast(waiting_toast),
                Event::WaitingToastUpdated { toast_id, .. }
                | Event::PickingToastUpdated { toast_id, .. } => Effect::DismissToast(toast_id),
                _ => Effect::None,
            }
        }
        (Phase::Idle, Event::Request { destination }) => {
            let fence = state.alloc_fence();
            let effect = match &destination {
                CaptureDestination::Save => Effect::BeginSaveCapture { fence },
                CaptureDestination::Inspect { .. } => Effect::BeginInspectCapture { fence },
            };
            state.phase = Phase::StartingCapture { fence, destination };
            effect
        }
        (Phase::Capturing { fence, target }, Event::Request { .. }) => {
            let busy = match &target {
                ActiveTarget::Save { .. } => BusyKind::SaveCapturing { fence },
                ActiveTarget::Inspect { .. } => BusyKind::InspectCapturing,
            };
            state.phase = Phase::Capturing { fence, target };
            Effect::PulseBusy(busy)
        }
        (Phase::StartingEncode { fence, target }, Event::Request { .. }) => {
            let busy = match &target {
                ActiveTarget::Save { .. } => BusyKind::SaveCapturing { fence },
                ActiveTarget::Inspect { .. } => BusyKind::InspectCapturing,
            };
            state.phase = Phase::StartingEncode { fence, target };
            Effect::PulseBusy(busy)
        }
        (Phase::Encoding { fence, target, rx }, Event::Request { .. }) => {
            let busy = match &target {
                ActiveTarget::Save { .. } => BusyKind::SaveCapturing { fence },
                ActiveTarget::Inspect { .. } => BusyKind::InspectCapturing,
            };
            state.phase = Phase::Encoding { fence, target, rx };
            Effect::PulseBusy(busy)
        }
        (phase @ Phase::Picking { fence, .. }, Event::Request { .. }) => {
            state.phase = phase;
            Effect::PulseBusy(BusyKind::Picking { fence })
        }
        (phase @ Phase::Writing { fence, .. }, Event::Request { .. }) => {
            state.phase = phase;
            Effect::PulseBusy(BusyKind::Writing { fence })
        }
        (
            Phase::StartingCapture {
                fence,
                destination: CaptureDestination::Save,
            },
            Event::SaveCaptureArmed {
                fence: f,
                waiting_toast,
            },
        ) if f == fence => {
            state.phase = Phase::Capturing {
                fence,
                target: ActiveTarget::Save { waiting_toast },
            };
            Effect::ArmFramePrepare { fence }
        }
        (phase, Event::SaveCaptureArmed { waiting_toast, .. }) => {
            state.phase = phase;
            Effect::DismissToast(waiting_toast)
        }
        (
            Phase::StartingCapture {
                fence,
                destination: CaptureDestination::Inspect { return_focus },
            },
            Event::InspectCaptureArmed { fence: f },
        ) if f == fence => {
            state.phase = Phase::Capturing {
                fence,
                target: ActiveTarget::Inspect { return_focus },
            };
            Effect::ArmFramePrepare { fence }
        }
        (
            Phase::Capturing {
                fence,
                target: ActiveTarget::Save { waiting_toast },
            },
            Event::WaitingToastUpdated { fence: f, toast_id },
        ) if f == fence => {
            let stale = (waiting_toast != toast_id).then_some(waiting_toast);
            state.phase = Phase::Capturing {
                fence,
                target: ActiveTarget::Save {
                    waiting_toast: toast_id,
                },
            };
            stale.map_or(Effect::None, Effect::DismissToast)
        }
        (
            Phase::Encoding {
                fence,
                target: ActiveTarget::Save { waiting_toast },
                rx,
            },
            Event::WaitingToastUpdated { fence: f, toast_id },
        ) if f == fence => {
            let stale = (waiting_toast != toast_id).then_some(waiting_toast);
            state.phase = Phase::Encoding {
                fence,
                target: ActiveTarget::Save {
                    waiting_toast: toast_id,
                },
                rx,
            };
            stale.map_or(Effect::None, Effect::DismissToast)
        }
        (
            Phase::Writing {
                fence,
                waiting_toast,
                rx,
            },
            Event::WaitingToastUpdated { fence: f, toast_id },
        ) if f == fence => {
            let stale = (waiting_toast != toast_id).then_some(waiting_toast);
            state.phase = Phase::Writing {
                fence,
                waiting_toast: toast_id,
                rx,
            };
            stale.map_or(Effect::None, Effect::DismissToast)
        }
        (phase, Event::WaitingToastUpdated { toast_id, .. }) => {
            state.phase = phase;
            Effect::DismissToast(toast_id)
        }
        (
            Phase::Picking {
                fence,
                frozen,
                picking_toast,
            },
            Event::PickingToastUpdated { fence: f, toast_id },
        ) if f == fence => {
            let stale = picking_toast.id().filter(|&prev| prev != toast_id);
            state.phase = Phase::Picking {
                fence,
                frozen,
                picking_toast: PickingToast::Shown(toast_id),
            };
            stale.map_or(Effect::None, Effect::DismissToast)
        }
        (phase, Event::PickingToastUpdated { toast_id, .. }) => {
            state.phase = phase;
            Effect::DismissToast(toast_id)
        }
        (Phase::Capturing { fence, target }, Event::Prepared { fence: f, result })
            if f == fence =>
        {
            match result {
                Ok(prepared) => {
                    state.phase = Phase::StartingEncode { fence, target };
                    Effect::BeginEncode { fence, prepared }
                }
                Err(why) => {
                    let origin = target.origin();
                    let dismiss_toast = target.waiting_toast();
                    state.phase = Phase::Idle;
                    Effect::Fail {
                        origin,
                        dismiss_toast,
                        detail: FailDetail::Plain(why),
                    }
                }
            }
        }
        (Phase::StartingEncode { fence, target }, Event::EncodeStarted { fence: f, rx })
            if f == fence =>
        {
            state.phase = Phase::Encoding { fence, target, rx };
            Effect::None
        }
        (Phase::StartingEncode { fence, target }, Event::EncodeSpawnFailed { fence: f, why })
            if f == fence =>
        {
            let origin = target.origin();
            let dismiss_toast = target.waiting_toast();
            state.phase = Phase::Idle;
            Effect::Fail {
                origin,
                dismiss_toast,
                detail: FailDetail::Plain(why),
            }
        }
        (Phase::Encoding { fence, target, .. }, Event::EncodeFinished(outcome))
            if outcome.fence == fence =>
        {
            match outcome.result {
                Ok(frozen) => match target {
                    ActiveTarget::Save { waiting_toast } => {
                        state.phase = Phase::Picking {
                            fence,
                            frozen,
                            picking_toast: PickingToast::None,
                        };
                        Effect::OpenSaveDialog {
                            fence,
                            waiting_toast,
                        }
                    }
                    ActiveTarget::Inspect { return_focus } => {
                        state.phase = Phase::Idle;
                        Effect::OpenViewer {
                            frozen,
                            return_focus,
                        }
                    }
                },
                Err(why) => {
                    let origin = target.origin();
                    let dismiss_toast = target.waiting_toast();
                    state.phase = Phase::Idle;
                    Effect::Fail {
                        origin,
                        dismiss_toast,
                        detail: FailDetail::Plain(why),
                    }
                }
            }
        }
        (Phase::Encoding { fence, target, .. }, Event::EncodeChannelClosed { fence: f })
            if f == fence =>
        {
            let origin = target.origin();
            let dismiss_toast = target.waiting_toast();
            state.phase = Phase::Idle;
            Effect::Fail {
                origin,
                dismiss_toast,
                detail: FailDetail::WorkerStopped,
            }
        }
        (
            Phase::Picking {
                fence,
                frozen,
                picking_toast,
            },
            Event::DialogPicked { fence: f, dest },
        ) if f == fence => {
            state.phase = Phase::StartingWrite { fence };
            Effect::BeginWrite {
                fence,
                dest,
                frozen,
                dismiss_toast: picking_toast.id(),
            }
        }
        (
            Phase::Picking {
                fence,
                picking_toast,
                ..
            },
            Event::DialogCancelled { fence: f },
        ) if f == fence => {
            state.phase = Phase::Idle;
            picking_toast
                .id()
                .map_or(Effect::None, Effect::DismissToast)
        }
        (
            Phase::Picking {
                fence,
                picking_toast,
                ..
            },
            Event::DialogFailed { fence: f, why },
        ) if f == fence => {
            state.phase = Phase::Idle;
            Effect::Fail {
                origin: FailOrigin::Save,
                dismiss_toast: picking_toast.id(),
                detail: FailDetail::Plain(why),
            }
        }
        (
            Phase::StartingWrite { fence },
            Event::WriteStarted {
                fence: f,
                waiting_toast,
                rx,
            },
        ) if f == fence => {
            state.phase = Phase::Writing {
                fence,
                waiting_toast,
                rx,
            };
            Effect::None
        }
        (phase, Event::WriteStarted { waiting_toast, .. }) => {
            state.phase = phase;
            Effect::DismissToast(waiting_toast)
        }
        (Phase::StartingWrite { fence }, Event::WriteSpawnFailed { fence: f, why })
            if f == fence =>
        {
            state.phase = Phase::Idle;
            Effect::Fail {
                origin: FailOrigin::Save,
                dismiss_toast: None,
                detail: FailDetail::Plain(why),
            }
        }
        (
            Phase::Writing {
                fence,
                waiting_toast,
                ..
            },
            Event::WriteFinished(outcome),
        ) if outcome.fence == fence => {
            state.phase = Phase::Idle;
            Effect::WriteComplete {
                waiting_toast,
                result: outcome.result,
            }
        }
        (
            Phase::Writing {
                fence,
                waiting_toast,
                ..
            },
            Event::WriteChannelClosed { fence: f },
        ) if f == fence => {
            state.phase = Phase::Idle;
            Effect::WriteComplete {
                waiting_toast,
                result: Err(WriteFailure::WorkerStopped),
            }
        }
        (
            Phase::StartingCapture {
                destination: CaptureDestination::Inspect { .. },
                ..
            }
            | Phase::Capturing {
                target: ActiveTarget::Inspect { .. },
                ..
            }
            | Phase::StartingEncode {
                target: ActiveTarget::Inspect { .. },
                ..
            }
            | Phase::Encoding {
                target: ActiveTarget::Inspect { .. },
                ..
            },
            Event::CancelInspect,
        ) => {
            state.bump_attempt();
            state.phase = Phase::Idle;
            Effect::AbortCapture {
                dismiss_toast: None,
            }
        }
        (phase, Event::Close) => {
            let dismiss_toast = phase.active_toast();
            state.bump_window_gen();
            state.phase = Phase::Closed;
            Effect::AbortCapture { dismiss_toast }
        }
        (phase, _) => {
            state.phase = phase;
            Effect::None
        }
    }
}
