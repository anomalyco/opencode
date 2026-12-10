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

    const fn busy_kind(&self, fence: CaptureFence) -> BusyKind {
        match self {
            Self::Save { .. } => BusyKind::SaveCapturing { fence },
            Self::Inspect { .. } => BusyKind::InspectCapturing,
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

pub(super) struct EncodingPhase {
    pub(super) fence: CaptureFence,
    pub(super) target: ActiveTarget,
    pub(super) rx: mpsc::Receiver<EncodeOutcome>,
}

pub(super) struct PickingPhase {
    pub(super) fence: CaptureFence,
    pub(super) frozen: Box<FrozenCapture>,
    pub(super) picking_toast: PickingToast,
}

pub(super) struct WritingPhase {
    pub(super) fence: CaptureFence,
    pub(super) waiting_toast: u64,
    pub(super) rx: mpsc::Receiver<WriteOutcome>,
}

#[derive(Default)]
pub(super) enum Phase {
    #[default]
    Idle,
    /// Transitional state while creating any initial waiting toast and arming `FrameHandoff`.
    StartingCapture {
        fence: CaptureFence,
        destination: Box<CaptureDestination>,
    },
    /// Waiting for the next drawn frame so `on_frame_drawn` can run `prepare_from_runtime`.
    Capturing {
        fence: CaptureFence,
        target: Box<ActiveTarget>,
    },
    /// Transitional state while enqueuing `prepared` onto the `"runecap-encode"` worker.
    StartingEncode {
        fence: CaptureFence,
        target: Box<ActiveTarget>,
    },
    /// Background `"runecap-encode"` worker is running `encode_runecap` (streaming JSON +
    /// interval-preserving proportional trim + BLAKE3) so only `<= 512 KiB` returns.
    Encoding(Box<EncodingPhase>),
    /// Native Save dialog is open (`CaptureDestination::Save` only); holds the encoded capture
    /// (`<= 512 KiB`) until saved or cancelled so live frames do not drift while browsing folders.
    Picking(Box<PickingPhase>),
    /// Transitional state while spawning `"runecap-save"` and showing the saving toast.
    StartingWrite { fence: CaptureFence },
    /// Background `"runecap-save"` thread is writing the encoded `.runecap` v1 bundle.
    Writing(Box<WritingPhase>),
    /// Terminal state entered on window teardown (`on_close`); rejects all late completions.
    Closed,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Phase>() == 32);

impl Phase {
    #[inline]
    pub(super) fn live_inspect_status(&self) -> LiveInspectStatus {
        let target_status = |target: &ActiveTarget| match target {
            ActiveTarget::Inspect { .. } => LiveInspectStatus::Capturing,
            ActiveTarget::Save { .. } => LiveInspectStatus::SaveBusy,
        };
        match self {
            Self::Idle | Self::Closed => LiveInspectStatus::Idle,
            Self::StartingCapture { destination, .. } => match &**destination {
                CaptureDestination::Inspect { .. } => LiveInspectStatus::Capturing,
                CaptureDestination::Save => LiveInspectStatus::SaveBusy,
            },
            Self::Capturing { target, .. } | Self::StartingEncode { target, .. } => {
                target_status(target)
            }
            Self::Encoding(enc) => target_status(&enc.target),
            Self::Picking(_) | Self::StartingWrite { .. } | Self::Writing(_) => {
                LiveInspectStatus::SaveBusy
            }
        }
    }

    #[inline]
    pub(super) fn has_active_inspect(&self) -> bool {
        matches!(self.live_inspect_status(), LiveInspectStatus::Capturing)
    }

    #[inline]
    pub(super) fn matches_capturing(&self, expected: CaptureFence) -> bool {
        matches!(self, Self::Capturing { fence, .. } if *fence == expected)
    }

    fn busy_kind(&self) -> Option<BusyKind> {
        match self {
            Self::Capturing { fence, target } | Self::StartingEncode { fence, target } => {
                Some(target.busy_kind(*fence))
            }
            Self::Encoding(enc) => Some(enc.target.busy_kind(enc.fence)),
            Self::Picking(p) => Some(BusyKind::Picking { fence: p.fence }),
            Self::Writing(w) => Some(BusyKind::Writing { fence: w.fence }),
            Self::Idle | Self::StartingCapture { .. } | Self::StartingWrite { .. } | Self::Closed => {
                None
            }
        }
    }

    fn replace_waiting_toast(&mut self, expected: CaptureFence, toast_id: u64) -> Option<Option<u64>> {
        let slot = match self {
            Self::Capturing { fence, target } if *fence == expected => match &mut **target {
                ActiveTarget::Save { waiting_toast } => waiting_toast,
                ActiveTarget::Inspect { .. } => return None,
            },
            Self::Encoding(enc) if enc.fence == expected => match &mut enc.target {
                ActiveTarget::Save { waiting_toast } => waiting_toast,
                ActiveTarget::Inspect { .. } => return None,
            },
            Self::Writing(w) if w.fence == expected => &mut w.waiting_toast,
            _ => return None,
        };
        let prev = std::mem::replace(slot, toast_id);
        Some((prev != toast_id).then_some(prev))
    }

    fn active_toast(&self) -> Option<u64> {
        match self {
            Self::Capturing { target, .. } | Self::StartingEncode { target, .. } => {
                target.waiting_toast()
            }
            Self::Encoding(enc) => enc.target.waiting_toast(),
            Self::Picking(p) => p.picking_toast.id(),
            Self::Writing(w) => Some(w.waiting_toast),
            Self::Idle | Self::StartingCapture { .. } | Self::StartingWrite { .. } | Self::Closed => {
                None
            }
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

const fn dismiss_opt(id: Option<u64>) -> Effect {
    match id {
        Some(id) => Effect::DismissToast(id),
        None => Effect::None,
    }
}

fn fail_to_idle(
    phase: &mut Phase,
    origin: FailOrigin,
    dismiss_toast: Option<u64>,
    detail: FailDetail,
) -> Effect {
    *phase = Phase::Idle;
    Effect::Fail { origin, dismiss_toast, detail }
}

fn fail_target(phase: &mut Phase, target: &ActiveTarget, detail: FailDetail) -> Effect {
    fail_to_idle(phase, target.origin(), target.waiting_toast(), detail)
}

pub(super) fn step(state: &mut CaptureMachine, event: Event) -> Effect {
    match (std::mem::take(&mut state.phase), event) {
        (Phase::Closed, ev) => {
            state.phase = Phase::Closed;
            match ev {
                Event::SaveCaptureArmed { waiting_toast: id, .. }
                | Event::WriteStarted { waiting_toast: id, .. }
                | Event::WaitingToastUpdated { toast_id: id, .. }
                | Event::PickingToastUpdated { toast_id: id, .. } => Effect::DismissToast(id),
                _ => Effect::None,
            }
        }
        (Phase::Idle, Event::Request { destination }) => {
            let fence = state.alloc_fence();
            let effect = match &destination {
                CaptureDestination::Save => Effect::BeginSaveCapture { fence },
                CaptureDestination::Inspect { .. } => Effect::BeginInspectCapture { fence },
            };
            state.phase = Phase::StartingCapture { fence, destination: Box::new(destination) };
            effect
        }
        (phase, Event::Request { .. }) => {
            let effect = phase.busy_kind().map_or(Effect::None, Effect::PulseBusy);
            state.phase = phase;
            effect
        }
        (
            Phase::StartingCapture { fence, destination },
            Event::SaveCaptureArmed { fence: f, waiting_toast },
        ) if f == fence && matches!(&*destination, CaptureDestination::Save) => {
            state.phase = Phase::Capturing {
                fence,
                target: Box::new(ActiveTarget::Save { waiting_toast }),
            };
            Effect::ArmFramePrepare { fence }
        }
        (
            Phase::StartingCapture { fence, destination },
            Event::InspectCaptureArmed { fence: f },
        ) if f == fence && matches!(&*destination, CaptureDestination::Inspect { .. }) => {
            let CaptureDestination::Inspect { return_focus } = *destination else {
                return Effect::None;
            };
            state.phase = Phase::Capturing {
                fence,
                target: Box::new(ActiveTarget::Inspect { return_focus }),
            };
            Effect::ArmFramePrepare { fence }
        }
        (mut phase, Event::WaitingToastUpdated { fence, toast_id }) => {
            let effect = match phase.replace_waiting_toast(fence, toast_id) {
                Some(stale) => dismiss_opt(stale),
                None => Effect::DismissToast(toast_id),
            };
            state.phase = phase;
            effect
        }
        (
            Phase::Picking(mut p),
            Event::PickingToastUpdated { fence: f, toast_id },
        ) if f == p.fence => {
            let stale = p.picking_toast.id().filter(|&prev| prev != toast_id);
            p.picking_toast = PickingToast::Shown(toast_id);
            state.phase = Phase::Picking(p);
            dismiss_opt(stale)
        }
        (Phase::Capturing { fence, target }, Event::Prepared { fence: f, result }) if f == fence => {
            match result {
                Ok(prepared) => {
                    state.phase = Phase::StartingEncode { fence, target };
                    Effect::BeginEncode { fence, prepared }
                }
                Err(why) => fail_target(&mut state.phase, &target, FailDetail::Plain(why)),
            }
        }
        (Phase::StartingEncode { fence, target }, Event::EncodeStarted { fence: f, rx })
            if f == fence =>
        {
            state.phase = Phase::Encoding(Box::new(EncodingPhase { fence, target: *target, rx }));
            Effect::None
        }
        (Phase::StartingEncode { fence, target }, Event::EncodeSpawnFailed { fence: f, why })
            if f == fence =>
        {
            fail_target(&mut state.phase, &target, FailDetail::Plain(why))
        }
        (Phase::Encoding(enc), Event::EncodeFinished(outcome))
            if outcome.fence == enc.fence =>
        {
            let EncodingPhase { fence, target, .. } = *enc;
            match outcome.result {
                Ok(frozen) => match target {
                    ActiveTarget::Save { waiting_toast } => {
                        state.phase = Phase::Picking(Box::new(PickingPhase {
                            fence,
                            frozen,
                            picking_toast: PickingToast::None,
                        }));
                        Effect::OpenSaveDialog { fence, waiting_toast }
                    }
                    ActiveTarget::Inspect { return_focus } => {
                        state.phase = Phase::Idle;
                        Effect::OpenViewer { frozen, return_focus }
                    }
                },
                Err(why) => fail_target(&mut state.phase, &target, FailDetail::Plain(why)),
            }
        }
        (Phase::Encoding(enc), Event::EncodeChannelClosed { fence: f })
            if f == enc.fence =>
        {
            fail_target(&mut state.phase, &enc.target, FailDetail::WorkerStopped)
        }
        (Phase::Picking(p), Event::DialogPicked { fence: f, dest })
            if f == p.fence =>
        {
            let PickingPhase { fence, frozen, picking_toast } = *p;
            state.phase = Phase::StartingWrite { fence };
            Effect::BeginWrite { fence, dest, frozen, dismiss_toast: picking_toast.id() }
        }
        (Phase::Picking(p), Event::DialogCancelled { fence: f })
            if f == p.fence =>
        {
            state.phase = Phase::Idle;
            dismiss_opt(p.picking_toast.id())
        }
        (Phase::Picking(p), Event::DialogFailed { fence: f, why })
            if f == p.fence =>
        {
            fail_to_idle(&mut state.phase, FailOrigin::Save, p.picking_toast.id(), FailDetail::Plain(why))
        }
        (Phase::StartingWrite { fence }, Event::WriteStarted { fence: f, waiting_toast, rx })
            if f == fence =>
        {
            state.phase = Phase::Writing(Box::new(WritingPhase { fence, waiting_toast, rx }));
            Effect::None
        }
        (Phase::StartingWrite { fence }, Event::WriteSpawnFailed { fence: f, why })
            if f == fence =>
        {
            fail_to_idle(&mut state.phase, FailOrigin::Save, None, FailDetail::Plain(why))
        }
        (Phase::Writing(w), Event::WriteFinished(outcome))
            if outcome.fence == w.fence =>
        {
            state.phase = Phase::Idle;
            Effect::WriteComplete { waiting_toast: w.waiting_toast, result: outcome.result }
        }
        (Phase::Writing(w), Event::WriteChannelClosed { fence: f })
            if f == w.fence =>
        {
            state.phase = Phase::Idle;
            Effect::WriteComplete {
                waiting_toast: w.waiting_toast,
                result: Err(WriteFailure::worker_stopped()),
            }
        }
        (phase, Event::CancelInspect) if phase.has_active_inspect() => {
            state.bump_attempt();
            state.phase = Phase::Idle;
            Effect::AbortCapture { dismiss_toast: None }
        }
        (phase, Event::Close) => {
            let dismiss_toast = phase.active_toast();
            state.bump_window_gen();
            state.phase = Phase::Closed;
            Effect::AbortCapture { dismiss_toast }
        }
        (
            phase,
            Event::SaveCaptureArmed { waiting_toast: id, .. }
            | Event::WriteStarted { waiting_toast: id, .. }
            | Event::PickingToastUpdated { toast_id: id, .. },
        ) => {
            state.phase = phase;
            Effect::DismissToast(id)
        }
        (phase, _) => {
            state.phase = phase;
            Effect::None
        }
    }
}
