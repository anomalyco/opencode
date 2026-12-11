//! Value types of the `.runecap` capture machine: the fence, destinations, per-phase payloads and
//! the [`Phase`] enum itself.

use std::path::PathBuf;
use std::sync::mpsc;

use super::super::io::{FrozenCapture, FrozenMeta, FrozenResult, WriteFailure};

/// Monotonic `(window_gen, attempt)` fence carried across `FrameHandoff`, off-UI encoding, OS Save
/// dialog callbacks, and off-UI disk writes so cancelled, superseded, or closed-window completions
/// are rejected deterministically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct CaptureFence {
    pub(in super::super) window_gen: u64,
    pub(in super::super) attempt: u64,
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
pub(in super::super) enum CaptureDestination {
    /// Prompt via the native OS Save dialog and write atomically to disk (`diag.save_capture`).
    Save,
    /// Open directly in `shell::diag::viewer` via `open_bytes` with zero dialogs.
    Inspect { return_focus: Option<String> },
}

/// Which workflow initiated a failed capture (selects the localized failure toast title).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum FailOrigin {
    Save,
    Inspect,
}

/// Validated destination state carried while a frame snapshot is being prepared or encoded.
pub(in super::super) enum ActiveTarget {
    Save { waiting_toast: u64 },
    Inspect { return_focus: Option<String> },
}

impl ActiveTarget {
    pub(super) const fn origin(&self) -> FailOrigin {
        match self {
            Self::Save { .. } => FailOrigin::Save,
            Self::Inspect { .. } => FailOrigin::Inspect,
        }
    }

    pub(super) const fn waiting_toast(&self) -> Option<u64> {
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
pub(in super::super) enum PickingToast {
    #[default]
    None,
    Shown(u64),
}

impl PickingToast {
    pub(super) const fn id(self) -> Option<u64> {
        match self {
            Self::None => None,
            Self::Shown(id) => Some(id),
        }
    }
}

pub(in super::super) struct EncodeOutcome {
    pub(in super::super) fence: CaptureFence,
    pub(in super::super) result: FrozenResult,
}

pub(in super::super) struct WriteOutcome {
    pub(in super::super) fence: CaptureFence,
    pub(in super::super) result: Result<(PathBuf, FrozenMeta), WriteFailure>,
}

pub(in super::super) enum FailDetail {
    Plain(String),
    WorkerStopped,
}

#[derive(Clone, Copy)]
pub(in super::super) enum BusyKind {
    SaveCapturing { fence: CaptureFence },
    InspectCapturing,
    Picking { fence: CaptureFence },
    Writing { fence: CaptureFence },
}

pub(in super::super) struct EncodingPhase {
    pub(in super::super) fence: CaptureFence,
    pub(in super::super) target: ActiveTarget,
    pub(in super::super) rx: mpsc::Receiver<EncodeOutcome>,
}

pub(in super::super) struct PickingPhase {
    pub(in super::super) fence: CaptureFence,
    pub(in super::super) frozen: Box<FrozenCapture>,
    pub(in super::super) picking_toast: PickingToast,
}

pub(in super::super) struct WritingPhase {
    pub(in super::super) fence: CaptureFence,
    pub(in super::super) waiting_toast: u64,
    pub(in super::super) rx: mpsc::Receiver<WriteOutcome>,
}

#[derive(Default)]
pub(in super::super) enum Phase {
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
    pub(in super::super) fn live_inspect_status(&self) -> LiveInspectStatus {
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
    pub(in super::super) fn has_active_inspect(&self) -> bool {
        matches!(self.live_inspect_status(), LiveInspectStatus::Capturing)
    }

    #[inline]
    pub(in super::super) fn matches_capturing(&self, expected: CaptureFence) -> bool {
        matches!(self, Self::Capturing { fence, .. } if *fence == expected)
    }

    pub(super) fn busy_kind(&self) -> Option<BusyKind> {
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

    pub(super) fn replace_waiting_toast(&mut self, expected: CaptureFence, toast_id: u64) -> Option<Option<u64>> {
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

    pub(super) fn active_toast(&self) -> Option<u64> {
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
