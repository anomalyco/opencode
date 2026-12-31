//! Inputs ([`Event`]) and outputs ([`Effect`]) of the `.runecap` capture machine.

use std::path::PathBuf;
use std::sync::mpsc;

use rune::rewind::capture::Runecap;

use super::super::io::{DestinationPath, FrozenCapture, FrozenMeta, PreparedResult, WriteFailure};
use super::types::{
    BusyKind, CaptureDestination, CaptureFence, EncodeOutcome, FailDetail, FailOrigin, WriteOutcome,
};

pub(in super::super) enum Event {
    Request {
        destination: CaptureDestination,
    },
    SaveCaptureArmed {
        fence: CaptureFence,
        waiting_toast: u64,
    },
    InspectCaptureArmed {
        fence: CaptureFence,
        waiting_toast: u64,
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

pub(in super::super) enum Effect {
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
        waiting_toast: u64,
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
