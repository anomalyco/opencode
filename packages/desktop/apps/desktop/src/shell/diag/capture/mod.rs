//! Privacy-safe `.runecap` v1 observed diagnostic capture command (`diag.save_capture`).
//!
//! Snapshots already-materialized observations from a single window on the UI thread via upstream
//! [`rune::rewind::capture::prepare_from_runtime`] under
//! [`rune::rewind::capture::PrivacyPolicy::Strict`], then runs fast streaming JSON encoding,
//! interval-preserving proportional byte-budget trimming, and BLAKE3 hashing off the UI thread via
//! [`rune::rewind::capture::encode_runecap`]:
//! - Zero raw prompt text, element labels, tooltips, descriptions, or selected text
//! - Zero dynamic/unmarked element keys or full element paths (only compile-time `El::trace_name`)
//! - Zero secure/password input values or secure node names
//! - Zero window keys (`window_label: None`)
//! - Zero pre-routing IME/keyboard `WindowEvent` payloads or external network/IPC payloads
//!
//! # Zero extra idle overhead & bounded memory
//! This module never allocates a `Rewind` ring buffer or continuous `CaptureRecorder`, spawns no
//! worker threads, and arms no timers while idle. When invoked, it snapshots whatever `Rewind`
//! handle is already attached to the runtime (Settings › Developer › Rewind, `crate::glitch`,
//! which defaults to on with a 60 s / 24 MB ring), or captures a strict semantic snapshot alone
//! (`0` timeline frames) when Rewind is turned off.
//!
//! On the native UI thread, `on_frame_drawn` only increments a `Cell<u64>` frame counter and checks
//! a single-purpose `FrameHandoff` enum until `diag.save_capture` is invoked. All encoding/trimming
//! (`"runecap-encode"`) and filesystem writes (`"runecap-save"`) run off the UI thread (`io.rs`),
//! dropping the unencoded `Runecap` before the OS Save dialog opens so `Phase::Picking` holds only
//! the bounded `<= 512 KiB` encoded buffer.
//!
//! For live tooling access (`--inspect-socket`, including Windows named pipes `\\.\pipe\<name>`)
//! and the opt-in deterministic fixture replay contract (`rune::rewind::replay` / `rune replay`),
//! see `docs/diagnostic-capture.md`.

#[cfg(not(target_arch = "wasm32"))]
mod io;

#[cfg(target_arch = "wasm32")]
mod web {
    use opencode_kernel::Slot;
    use rune::Tx;

    use crate::App;

    #[derive(Default)]
    pub(crate) struct DiagCapture;

    pub(crate) static DIAG_CAPTURE: Slot<DiagCapture> = Slot::new();

    pub(crate) fn on_frame_drawn(_: &rune::Runtime<App>) {}

    pub(crate) fn on_close(_: &mut App) {}

    pub(crate) fn poll(_: &mut App, _: &mut Tx) -> bool {
        false
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{DIAG_CAPTURE, on_close, on_frame_drawn, poll};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::sync::mpsc::{self, TryRecvError};

    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use rune::rewind::capture::Runecap;
    use rune::{FileDialogOptions, FileDialogResult, Runtime, Tx};

    use super::io::{
        DestinationPath, FrozenCapture, FrozenMeta, FrozenResult, PreparedResult, WakeOnDrop,
        WriteError, WriteFailure, default_file_name, encode_strict, ensure_runecap_extension,
        format_saved_description, format_write_failure, prepare_strict, reveal_label,
        write_capture_file,
    };
    use crate::{App, status_toast};

    /// Per-window `.runecap` capture state machine slot.
    pub(crate) static DIAG_CAPTURE: Slot<DiagCapture> = Slot::new();

    /// Single-purpose interior-mutability handoff between `on_frame_drawn(&Runtime<App>)` (which
    /// only receives a shared reference to `App`) and `poll(&mut App, &mut Tx)`.
    #[derive(Default)]
    enum FrameHandoff {
        #[default]
        Inactive,
        /// Armed to prepare the next drawn frame belonging to `attempt`.
        Armed { attempt: u64 },
        /// Prepared by `on_frame_drawn` for `attempt`; waiting for `poll` to spawn off-UI encoding.
        Ready { attempt: u64, result: PreparedResult },
    }

    #[derive(Default)]
    pub(crate) struct DiagCapture {
        next_attempt: u64,
        phase: Phase,
        /// Per-window drawn frame count reported into `CaptureIdentity::presented_frame`.
        presented_frames: Cell<u64>,
        /// Typed handoff across the shared `&Runtime<App>` boundary of `on_frame_drawn`.
        handoff: RefCell<FrameHandoff>,
    }

    struct EncodeOutcome {
        attempt: u64,
        result: FrozenResult,
    }

    struct WriteOutcome {
        attempt: u64,
        result: Result<(PathBuf, FrozenMeta), WriteFailure>,
    }

    enum FailDetail {
        Plain(String),
        WorkerStopped,
    }

    #[derive(Clone, Copy)]
    enum BusyKind {
        Capturing { attempt: u64 },
        Picking { attempt: u64 },
        Writing { attempt: u64 },
    }

    #[derive(Default)]
    enum Phase {
        #[default]
        Idle,
        /// Transitional state while creating the initial waiting toast and arming `FrameHandoff`.
        StartingCapture { attempt: u64 },
        /// Waiting for the next drawn frame so `on_frame_drawn` can run `prepare_from_runtime`.
        Capturing { attempt: u64, waiting_toast: u64 },
        /// Transitional state while spawning `"runecap-encode"` for off-UI-thread encoding.
        StartingEncode { attempt: u64, waiting_toast: u64 },
        /// Background `"runecap-encode"` thread is running `encode_runecap` (streaming JSON +
        /// interval-preserving proportional trim + BLAKE3) so only `<= 512 KiB` returns.
        Encoding {
            attempt: u64,
            waiting_toast: u64,
            rx: mpsc::Receiver<EncodeOutcome>,
        },
        /// Native Save dialog is open; holds the encoded capture (`<= 512 KiB`) until saved or
        /// cancelled so live frames do not drift while browsing folders.
        Picking {
            attempt: u64,
            frozen: Box<FrozenCapture>,
            picking_toast: Option<u64>,
        },
        /// Transitional state while spawning `"runecap-save"` and showing the saving toast.
        StartingWrite { attempt: u64 },
        /// Background `"runecap-save"` thread is writing the encoded `.runecap` v1 bundle.
        Writing {
            attempt: u64,
            waiting_toast: u64,
            rx: mpsc::Receiver<WriteOutcome>,
        },
    }

    enum Event {
        Request,
        CaptureArmed { attempt: u64, waiting_toast: u64 },
        WaitingToastUpdated { attempt: u64, toast_id: u64 },
        PickingToastUpdated { attempt: u64, toast_id: u64 },
        Prepared { attempt: u64, result: PreparedResult },
        EncodeStarted { attempt: u64, rx: mpsc::Receiver<EncodeOutcome> },
        EncodeSpawnFailed { attempt: u64, why: String },
        EncodeFinished(EncodeOutcome),
        EncodeChannelClosed { attempt: u64 },
        DialogPicked { attempt: u64, dest: DestinationPath },
        DialogCancelled { attempt: u64 },
        DialogFailed { attempt: u64, why: String },
        WriteStarted {
            attempt: u64,
            waiting_toast: u64,
            rx: mpsc::Receiver<WriteOutcome>,
        },
        WriteSpawnFailed { attempt: u64, why: String },
        WriteFinished(WriteOutcome),
        WriteChannelClosed { attempt: u64 },
        Close,
    }

    enum Effect {
        None,
        DismissToast(u64),
        ClearHandoff { dismiss_toast: Option<u64> },
        BeginCapture { attempt: u64 },
        ArmFramePrepare { attempt: u64 },
        BeginEncode { attempt: u64, prepared: Box<Runecap> },
        PulseBusy(BusyKind),
        OpenSaveDialog { attempt: u64, waiting_toast: u64 },
        BeginWrite {
            attempt: u64,
            dest: DestinationPath,
            frozen: Box<FrozenCapture>,
            dismiss_toast: Option<u64>,
        },
        Fail { dismiss_toast: Option<u64>, detail: FailDetail },
        WriteComplete {
            waiting_toast: u64,
            result: Result<(PathBuf, FrozenMeta), WriteFailure>,
        },
    }

    fn step(state: &mut DiagCapture, event: Event) -> Effect {
        match (std::mem::take(&mut state.phase), event) {
            (Phase::Idle, Event::Request) => {
                state.next_attempt = state.next_attempt.wrapping_add(1).max(1);
                let attempt = state.next_attempt;
                state.phase = Phase::StartingCapture { attempt };
                Effect::BeginCapture { attempt }
            }
            (phase @ Phase::Capturing { attempt, .. }, Event::Request) => {
                state.phase = phase;
                Effect::PulseBusy(BusyKind::Capturing { attempt })
            }
            (phase @ Phase::Encoding { attempt, .. }, Event::Request) => {
                state.phase = phase;
                Effect::PulseBusy(BusyKind::Capturing { attempt })
            }
            (phase @ Phase::Picking { attempt, .. }, Event::Request) => {
                state.phase = phase;
                Effect::PulseBusy(BusyKind::Picking { attempt })
            }
            (phase @ Phase::Writing { attempt, .. }, Event::Request) => {
                state.phase = phase;
                Effect::PulseBusy(BusyKind::Writing { attempt })
            }
            (Phase::StartingCapture { attempt }, Event::CaptureArmed { attempt: a, waiting_toast })
                if a == attempt =>
            {
                state.phase = Phase::Capturing { attempt, waiting_toast };
                Effect::ArmFramePrepare { attempt }
            }
            (phase, Event::CaptureArmed { waiting_toast, .. }) => {
                state.phase = phase;
                Effect::DismissToast(waiting_toast)
            }
            (
                Phase::Capturing { attempt, waiting_toast },
                Event::WaitingToastUpdated { attempt: a, toast_id },
            ) if a == attempt => {
                let stale = (waiting_toast != toast_id).then_some(waiting_toast);
                state.phase = Phase::Capturing { attempt, waiting_toast: toast_id };
                stale.map_or(Effect::None, Effect::DismissToast)
            }
            (
                Phase::Encoding { attempt, waiting_toast, rx },
                Event::WaitingToastUpdated { attempt: a, toast_id },
            ) if a == attempt => {
                let stale = (waiting_toast != toast_id).then_some(waiting_toast);
                state.phase = Phase::Encoding { attempt, waiting_toast: toast_id, rx };
                stale.map_or(Effect::None, Effect::DismissToast)
            }
            (
                Phase::Writing { attempt, waiting_toast, rx },
                Event::WaitingToastUpdated { attempt: a, toast_id },
            ) if a == attempt => {
                let stale = (waiting_toast != toast_id).then_some(waiting_toast);
                state.phase = Phase::Writing { attempt, waiting_toast: toast_id, rx };
                stale.map_or(Effect::None, Effect::DismissToast)
            }
            (phase, Event::WaitingToastUpdated { toast_id, .. }) => {
                state.phase = phase;
                Effect::DismissToast(toast_id)
            }
            (
                Phase::Picking { attempt, frozen, picking_toast },
                Event::PickingToastUpdated { attempt: a, toast_id },
            ) if a == attempt => {
                let stale = picking_toast.filter(|&prev| prev != toast_id);
                state.phase = Phase::Picking { attempt, frozen, picking_toast: Some(toast_id) };
                stale.map_or(Effect::None, Effect::DismissToast)
            }
            (phase, Event::PickingToastUpdated { toast_id, .. }) => {
                state.phase = phase;
                Effect::DismissToast(toast_id)
            }
            (
                Phase::Capturing { attempt, waiting_toast },
                Event::Prepared { attempt: a, result },
            ) if a == attempt => match result {
                Ok(prepared) => {
                    state.phase = Phase::StartingEncode { attempt, waiting_toast };
                    Effect::BeginEncode { attempt, prepared }
                }
                Err(why) => {
                    state.phase = Phase::Idle;
                    Effect::Fail {
                        dismiss_toast: Some(waiting_toast),
                        detail: FailDetail::Plain(why),
                    }
                }
            },
            (
                Phase::StartingEncode { attempt, waiting_toast },
                Event::EncodeStarted { attempt: a, rx },
            ) if a == attempt => {
                state.phase = Phase::Encoding { attempt, waiting_toast, rx };
                Effect::None
            }
            (
                Phase::StartingEncode { attempt, waiting_toast },
                Event::EncodeSpawnFailed { attempt: a, why },
            ) if a == attempt => {
                state.phase = Phase::Idle;
                Effect::Fail {
                    dismiss_toast: Some(waiting_toast),
                    detail: FailDetail::Plain(why),
                }
            }
            (Phase::Encoding { attempt, waiting_toast, .. }, Event::EncodeFinished(outcome))
                if outcome.attempt == attempt =>
            {
                match outcome.result {
                    Ok(frozen) => {
                        state.phase = Phase::Picking { attempt, frozen, picking_toast: None };
                        Effect::OpenSaveDialog { attempt, waiting_toast }
                    }
                    Err(why) => {
                        state.phase = Phase::Idle;
                        Effect::Fail {
                            dismiss_toast: Some(waiting_toast),
                            detail: FailDetail::Plain(why),
                        }
                    }
                }
            }
            (
                Phase::Encoding { attempt, waiting_toast, .. },
                Event::EncodeChannelClosed { attempt: a },
            ) if a == attempt => {
                state.phase = Phase::Idle;
                Effect::Fail {
                    dismiss_toast: Some(waiting_toast),
                    detail: FailDetail::WorkerStopped,
                }
            }
            (
                Phase::Picking { attempt, frozen, picking_toast },
                Event::DialogPicked { attempt: a, dest },
            ) if a == attempt => {
                state.phase = Phase::StartingWrite { attempt };
                Effect::BeginWrite { attempt, dest, frozen, dismiss_toast: picking_toast }
            }
            (
                Phase::Picking { attempt, picking_toast, .. },
                Event::DialogCancelled { attempt: a },
            ) if a == attempt => {
                state.phase = Phase::Idle;
                picking_toast.map_or(Effect::None, Effect::DismissToast)
            }
            (
                Phase::Picking { attempt, picking_toast, .. },
                Event::DialogFailed { attempt: a, why },
            ) if a == attempt => {
                state.phase = Phase::Idle;
                Effect::Fail { dismiss_toast: picking_toast, detail: FailDetail::Plain(why) }
            }
            (
                Phase::StartingWrite { attempt },
                Event::WriteStarted { attempt: a, waiting_toast, rx },
            ) if a == attempt => {
                state.phase = Phase::Writing { attempt, waiting_toast, rx };
                Effect::None
            }
            (phase, Event::WriteStarted { waiting_toast, .. }) => {
                state.phase = phase;
                Effect::DismissToast(waiting_toast)
            }
            (Phase::StartingWrite { attempt }, Event::WriteSpawnFailed { attempt: a, why })
                if a == attempt =>
            {
                state.phase = Phase::Idle;
                Effect::Fail { dismiss_toast: None, detail: FailDetail::Plain(why) }
            }
            (Phase::Writing { attempt, waiting_toast, .. }, Event::WriteFinished(outcome))
                if outcome.attempt == attempt =>
            {
                state.phase = Phase::Idle;
                Effect::WriteComplete { waiting_toast, result: outcome.result }
            }
            (
                Phase::Writing { attempt, waiting_toast, .. },
                Event::WriteChannelClosed { attempt: a },
            ) if a == attempt => {
                state.phase = Phase::Idle;
                Effect::WriteComplete { waiting_toast, result: Err(WriteFailure::WorkerStopped) }
            }
            (phase, Event::Close) => {
                let dismiss_toast = match phase {
                    Phase::Capturing { waiting_toast, .. }
                    | Phase::StartingEncode { waiting_toast, .. }
                    | Phase::Encoding { waiting_toast, .. }
                    | Phase::Writing { waiting_toast, .. } => Some(waiting_toast),
                    Phase::Picking { picking_toast, .. } => picking_toast,
                    Phase::Idle | Phase::StartingCapture { .. } | Phase::StartingWrite { .. } => {
                        None
                    }
                };
                state.phase = Phase::Idle;
                Effect::ClearHandoff { dismiss_toast }
            }
            (phase, _) => {
                state.phase = phase;
                Effect::None
            }
        }
    }

    impl App {
        /// Starts a strict privacy-safe `.runecap` v1 diagnostic capture for this window.
        ///
        /// Preparation runs once on the next drawn frame (`on_frame_drawn`), JSON encoding and
        /// byte-budget trimming run off the UI thread (`"runecap-encode"`), the native OS Save
        /// dialog prompts for the output path while holding `<= 512 KiB`, and atomic disk I/O runs
        /// off the UI thread (`"runecap-save"`).
        pub(crate) fn save_diagnostic_capture(&mut self) {
            let effect = step(self.kernel.slots.get_mut(&DIAG_CAPTURE), Event::Request);
            match effect {
                Effect::PulseBusy(BusyKind::Capturing { attempt }) => {
                    let toast_id = status_toast::waiting(self, t!("rune.diagCapture.capturing"));
                    let next = step(
                        self.kernel.slots.get_mut(&DIAG_CAPTURE),
                        Event::WaitingToastUpdated { attempt, toast_id },
                    );
                    dismiss_effect(self, next);
                }
                Effect::PulseBusy(BusyKind::Picking { attempt }) => {
                    let (title, description) = status_toast::noted(
                        self,
                        t!("rune.diagCapture.picking").to_owned(),
                        String::new(),
                    );
                    let toast_id = status_toast::show(
                        self,
                        status_toast::Entry::new(title, description, false),
                        Some(status_toast::DURATION),
                    );
                    let next = step(
                        self.kernel.slots.get_mut(&DIAG_CAPTURE),
                        Event::PickingToastUpdated { attempt, toast_id },
                    );
                    dismiss_effect(self, next);
                }
                Effect::PulseBusy(BusyKind::Writing { attempt }) => {
                    let toast_id = status_toast::waiting(self, t!("rune.diagCapture.saving"));
                    let next = step(
                        self.kernel.slots.get_mut(&DIAG_CAPTURE),
                        Event::WaitingToastUpdated { attempt, toast_id },
                    );
                    dismiss_effect(self, next);
                }
                Effect::BeginCapture { attempt } => {
                    // Showing the waiting toast mutates `self.toast`, guaranteeing a drawn frame
                    // so `on_frame_drawn` runs promptly without polling or extra timers.
                    let waiting_toast =
                        status_toast::waiting(self, t!("rune.diagCapture.capturing"));
                    let armed = step(
                        self.kernel.slots.get_mut(&DIAG_CAPTURE),
                        Event::CaptureArmed { attempt, waiting_toast },
                    );
                    match armed {
                        Effect::ArmFramePrepare { attempt } => {
                            let slot = self.kernel.slots.untracked(&DIAG_CAPTURE);
                            if let Ok(mut handoff) = slot.handoff.try_borrow_mut() {
                                *handoff = FrameHandoff::Armed { attempt };
                            }
                        }
                        other => dismiss_effect(self, other),
                    }
                }
                other => dismiss_effect(self, other),
            }
        }
    }

    /// Runs after each drawn frame on the UI thread; performs only a counter bump and one
    /// `FrameHandoff` check while idle (zero allocations, zero locks, zero `Tracked` reads).
    /// When armed, snapshots a strict privacy-filtered `Runecap` via `prepare_from_runtime` and
    /// hands it off without running JSON encoding, trimming, or BLAKE3 hashing on the UI thread.
    pub(crate) fn on_frame_drawn(rt: &Runtime<App>) {
        let Some(slot) = rt.state.kernel.slots.try_untracked(&DIAG_CAPTURE) else {
            return;
        };
        let frame = slot.presented_frames.get().saturating_add(1);
        slot.presented_frames.set(frame);
        let armed_attempt = {
            let Ok(mut handoff) = slot.handoff.try_borrow_mut() else {
                return;
            };
            match *handoff {
                FrameHandoff::Armed { attempt } => {
                    *handoff = FrameHandoff::Inactive;
                    attempt
                }
                FrameHandoff::Inactive | FrameHandoff::Ready { .. } => return,
            }
        };
        let result = prepare_strict(rt, frame);
        if let Ok(mut handoff) = slot.handoff.try_borrow_mut() {
            *handoff = FrameHandoff::Ready { attempt: armed_attempt, result };
        }
        if let Some(waker) = rune::Tracked::untracked(&rt.state.waker).as_ref() {
            waker();
        }
    }

    /// Clears pending handoff state, dismisses any tracked capture toast, and drops buffered bytes
    /// when a window closes.
    pub(crate) fn on_close(s: &mut App) {
        let Some(slot) = s.kernel.slots.try_get_mut(&DIAG_CAPTURE) else {
            return;
        };
        let effect = step(slot, Event::Close);
        if let Effect::ClearHandoff { dismiss_toast } = effect {
            if let Ok(mut handoff) =
                s.kernel.slots.untracked(&DIAG_CAPTURE).handoff.try_borrow_mut()
            {
                *handoff = FrameHandoff::Inactive;
            }
            if let Some(id) = dismiss_toast {
                status_toast::dismiss_id(s, id);
            }
        }
    }

    /// Advances an in-flight diagnostic capture; returns immediately with zero work while idle.
    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let event = {
            let slot = s.kernel.slots.untracked(&DIAG_CAPTURE);
            match &slot.phase {
                Phase::Idle
                | Phase::StartingCapture { .. }
                | Phase::StartingEncode { .. }
                | Phase::Picking { .. }
                | Phase::StartingWrite { .. } => return false,
                Phase::Capturing { .. } => {
                    let ready = slot.handoff.try_borrow_mut().ok().and_then(|mut handoff| {
                        match std::mem::take(&mut *handoff) {
                            FrameHandoff::Ready { attempt, result } => Some((attempt, result)),
                            other => {
                                *handoff = other;
                                None
                            }
                        }
                    });
                    let Some((attempt, result)) = ready else {
                        return false;
                    };
                    Event::Prepared { attempt, result }
                }
                Phase::Encoding { attempt, rx, .. } => match rx.try_recv() {
                    Ok(outcome) => Event::EncodeFinished(outcome),
                    Err(TryRecvError::Empty) => return false,
                    Err(TryRecvError::Disconnected) => {
                        Event::EncodeChannelClosed { attempt: *attempt }
                    }
                },
                Phase::Writing { attempt, rx, .. } => match rx.try_recv() {
                    Ok(outcome) => Event::WriteFinished(outcome),
                    Err(TryRecvError::Empty) => return false,
                    Err(TryRecvError::Disconnected) => {
                        Event::WriteChannelClosed { attempt: *attempt }
                    }
                },
            }
        };
        let effect = step(s.kernel.slots.get_mut(&DIAG_CAPTURE), event);
        match effect {
            Effect::BeginEncode { attempt, prepared } => spawn_encoder(s, attempt, prepared),
            Effect::OpenSaveDialog { attempt, waiting_toast } => {
                status_toast::dismiss_id(s, waiting_toast);
                let options = FileDialogOptions {
                    title: t!("rune.diagCapture.saveTitle").to_owned(),
                    directory: crate::dirs::downloads().or_else(crate::dirs::logs),
                    file_name: Some(default_file_name(*s.now_ms)),
                    filters: vec![(
                        t!("rune.diagCapture.filterLabel").to_owned(),
                        vec!["runecap".to_owned()],
                    )],
                    add_to_recent: false,
                    ..Default::default()
                };
                tx.save_file(options, move |s: &mut App, answer, _| {
                    on_dialog_answer(s, attempt, answer);
                });
                true
            }
            effect @ Effect::Fail { .. } => {
                apply_fail_or_dismiss(s, effect);
                true
            }
            Effect::WriteComplete { waiting_toast, result } => {
                status_toast::dismiss_id(s, waiting_toast);
                match result {
                    Ok((path, meta)) => {
                        let (title, description) = status_toast::noted(
                            s,
                            t!("rune.diagCapture.done").to_owned(),
                            format_saved_description(&path, &meta),
                        );
                        let entry = status_toast::Entry {
                            icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                            action: Some(status_toast::ToastAction::Reveal(
                                reveal_label().to_owned(),
                                path,
                            )),
                            ..status_toast::Entry::new(title, description, false)
                        };
                        status_toast::show(s, entry, Some(status_toast::DURATION));
                    }
                    Err(failure) => {
                        let detail = format_write_failure(&failure);
                        status_toast::fail(s, t!("rune.diagCapture.failed"), detail);
                    }
                }
                true
            }
            other => {
                dismiss_effect(s, other);
                false
            }
        }
    }

    fn dismiss_effect(s: &mut App, effect: Effect) {
        if let Effect::DismissToast(id) = effect {
            status_toast::dismiss_id(s, id);
        }
    }

    fn apply_fail_or_dismiss(s: &mut App, effect: Effect) {
        match effect {
            Effect::Fail { dismiss_toast, detail } => {
                if let Some(id) = dismiss_toast {
                    status_toast::dismiss_id(s, id);
                }
                let msg = match detail {
                    FailDetail::Plain(why) => status_toast::plain(&why),
                    FailDetail::WorkerStopped => t!("rune.diagCapture.workerStopped").to_owned(),
                };
                status_toast::fail(s, t!("rune.diagCapture.failed"), msg);
            }
            other => dismiss_effect(s, other),
        }
    }

    fn spawn_encoder(s: &mut App, attempt: u64, prepared: Box<Runecap>) -> bool {
        let waker = (*s.waker).clone();
        let (tx, rx) = mpsc::channel();
        let spawn = std::thread::Builder::new().name("runecap-encode".into()).spawn(move || {
            // Declared first so LIFO drop invokes `waker()` AFTER `tx` closes, including on unwind.
            let _wake = WakeOnDrop(waker);
            let outcome_tx = tx;
            let result = encode_strict(prepared);
            drop(outcome_tx.send(EncodeOutcome { attempt, result }));
            drop(outcome_tx);
        });
        match spawn {
            Ok(_) => {
                let next = step(
                    s.kernel.slots.get_mut(&DIAG_CAPTURE),
                    Event::EncodeStarted { attempt, rx },
                );
                dismiss_effect(s, next);
                false
            }
            Err(err) => {
                eprintln!("diagnostic capture encode: {err}");
                let next = step(
                    s.kernel.slots.get_mut(&DIAG_CAPTURE),
                    Event::EncodeSpawnFailed { attempt, why: err.to_string() },
                );
                apply_fail_or_dismiss(s, next);
                true
            }
        }
    }

    fn on_dialog_answer(s: &mut App, attempt: u64, answer: FileDialogResult) {
        let event = match answer {
            Ok(Some(raw_path)) => {
                Event::DialogPicked { attempt, dest: ensure_runecap_extension(raw_path) }
            }
            Ok(None) => Event::DialogCancelled { attempt },
            Err(err) => Event::DialogFailed { attempt, why: err.to_string() },
        };
        let effect = step(s.kernel.slots.get_mut(&DIAG_CAPTURE), event);
        match effect {
            Effect::BeginWrite { attempt, dest, frozen, dismiss_toast } => {
                if let Some(id) = dismiss_toast {
                    status_toast::dismiss_id(s, id);
                }
                spawn_writer(s, attempt, dest, *frozen);
            }
            other => apply_fail_or_dismiss(s, other),
        }
    }

    fn spawn_writer(s: &mut App, attempt: u64, dest: DestinationPath, frozen: FrozenCapture) {
        let now_ms = *s.now_ms;
        let waker = (*s.waker).clone();
        let (tx, rx) = mpsc::channel();
        let spawn = std::thread::Builder::new().name("runecap-save".into()).spawn(move || {
            // Declared first so LIFO drop invokes `waker()` AFTER `tx` closes and any `.part`
            // guard cleans up, including on panic unwind.
            let _wake = WakeOnDrop(waker);
            let outcome_tx = tx;
            let result = match write_capture_file(&dest, now_ms, attempt, &frozen.bytes) {
                Ok(()) => Ok((dest.into_path(), frozen.meta)),
                Err(WriteError::ExistsAfterExtension) => {
                    Err(WriteFailure::ExistsAfterExtension(dest.into_path()))
                }
                Err(WriteError::Io(err)) => {
                    eprintln!("diagnostic capture save: {err}");
                    Err(WriteFailure::Io(err.to_string()))
                }
            };
            drop(outcome_tx.send(WriteOutcome { attempt, result }));
            drop(outcome_tx);
        });
        match spawn {
            Ok(_) => {
                let waiting_toast = status_toast::waiting(s, t!("rune.diagCapture.saving"));
                let next = step(
                    s.kernel.slots.get_mut(&DIAG_CAPTURE),
                    Event::WriteStarted { attempt, waiting_toast, rx },
                );
                dismiss_effect(s, next);
            }
            Err(err) => {
                eprintln!("diagnostic capture save: {err}");
                let next = step(
                    s.kernel.slots.get_mut(&DIAG_CAPTURE),
                    Event::WriteSpawnFailed { attempt, why: err.to_string() },
                );
                apply_fail_or_dismiss(s, next);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{DIAG_CAPTURE, on_close, on_frame_drawn, poll};
