//! Privacy-safe `.runecap` v1 observed diagnostic capture (`diag.save_capture` and
//! `diag.inspect_capture`).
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
//! # Destinations (`Save` vs `Inspect`)
//! - `CaptureDestination::Save` (`diag.save_capture`): prompts for an output `.runecap` path via
//!   the native OS Save dialog while holding only the bounded `<= 512 KiB` encoded buffer, then
//!   writes atomically off the UI thread (`"runecap-save"`).
//! - `CaptureDestination::Inspect` (`diag.inspect_capture` **"Inspect live capture"**): bypasses all file
//!   dialogs and hands the encoded `.runecap` bytes directly to `shell::diag::viewer::open_bytes`
//!   (decoded and checkpoint-indexed off the UI thread on `"runecap-viewer"`).
//!
//! # Zero extra idle overhead & bounded memory
//! This module never allocates a `Rewind` ring buffer or continuous `CaptureRecorder`, spawns no
//! worker threads, and arms no timers while idle. When invoked, it snapshots whatever `Rewind`
//! handle is already attached to the runtime (Settings › Developer › Rewind, `crate::glitch`,
//! off by default with a 60 s / 24 MB ring when enabled), or captures a strict semantic snapshot
//! alone (`0` timeline frames) when Rewind is turned off.

#[cfg(not(target_arch = "wasm32"))]
mod io;
#[cfg(not(target_arch = "wasm32"))]
mod machine;

#[cfg(target_arch = "wasm32")]
mod web {
    use rune::Tx;

    use super::super::host::DiagHost;

    #[derive(Default)]
    pub struct DiagCapture;

    pub fn on_close(_: &mut dyn DiagHost) {}

    pub fn poll(_: &mut dyn DiagHost, _: &mut Tx) -> bool {
        false
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::{DiagCapture, on_close, poll};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc::{self, TryRecvError};

    use opencode_i18n::t;
    use rune::rewind::capture::Runecap;
    use rune::{FileDialogOptions, FileDialogResult, Runtime, Tx};

    use super::io::{
        DestinationPath, EncodeWorker, FrozenCapture, PreparedResult, WakeOnDrop, WriteError,
        WriteFailure, default_file_name, ensure_runecap_extension, format_saved_description,
        format_write_failure, live_source_label, prepare_strict, reveal_label, write_capture_file,
    };
    use super::super::host::DiagHost;
    use super::machine::{
        BusyKind, CaptureDestination, CaptureFence, CaptureMachine, Effect, Event, FailDetail,
        FailOrigin, Phase, WriteOutcome, step,
    };

    /// Single-purpose interior-mutability handoff between `on_frame_drawn(&Runtime<H>)` (which
    /// only receives a shared reference to `H`) and `poll(&mut dyn DiagHost, &mut Tx)`.
    #[derive(Default)]
    enum FrameHandoff {
        #[default]
        Inactive,
        /// Armed to prepare the next drawn frame belonging to `fence`.
        Armed { fence: CaptureFence },
        /// Prepared by `on_frame_drawn` for `fence`; waiting for `poll` to enqueue off-UI encoding.
        Ready {
            fence: CaptureFence,
            result: PreparedResult,
        },
    }

    #[derive(Default)]
    pub struct DiagCapture {
        machine: CaptureMachine,
        worker: EncodeWorker,
        /// Per-window drawn frame count reported into `CaptureIdentity::presented_frame`.
        presented_frames: Cell<u64>,
        /// Typed handoff across the shared `&Runtime<H>` boundary of `on_frame_drawn`.
        handoff: RefCell<FrameHandoff>,
    }

    /// Untracked predicate for `escape.diag_capture_inspect`: `true` strictly while an in-flight
    /// live-inspect capture is arming or encoding.
    #[inline]
    pub fn has_active_inspect(s: &dyn DiagHost) -> bool {
        s.capture_untracked()
            .is_some_and(|slot| slot.machine.phase.has_active_inspect())
    }

    /// Cancels an in-flight live-inspect capture, clearing `FrameHandoff` and fencing off-UI
    /// encoding without disturbing any active `diag.save_capture` flow.
    pub fn cancel_inspect(s: &mut dyn DiagHost, tx: &mut Tx) {
        if step_abort(s, Event::CancelInspect) {
            tx.instant();
        }
    }

    /// Steps an existing capture machine with a cancel/close `event`, aborting the handoff and
    /// worker when asked (returns `true`) or dismissing any toast otherwise.
    fn step_abort(s: &mut dyn DiagHost, event: Event) -> bool {
        let effect = {
            let Some(slot) = s.capture_try_mut() else {
                return false;
            };
            step(&mut slot.machine, event)
        };
        match effect {
            Effect::AbortCapture { dismiss_toast } => {
                abort_handoff_and_worker(s, dismiss_toast);
                true
            }
            other => {
                dismiss_effect(s, other);
                false
            }
        }
    }

    fn machine_step(s: &mut dyn DiagHost, event: Event) -> Effect {
        step(&mut s.capture_or_default_mut().machine, event)
    }

    fn step_dismiss(s: &mut dyn DiagHost, event: Event) {
        let next = machine_step(s, event);
        dismiss_effect(s, next);
    }

    fn step_fail(s: &mut dyn DiagHost, event: Event) {
        let next = machine_step(s, event);
        apply_fail_or_dismiss(s, next);
    }

    /// Starts a strict privacy-safe `.runecap` v1 diagnostic capture saved to disk
    /// (`diag.save_capture`).
    ///
    /// Preparation runs once on the next drawn frame (`on_frame_drawn`), JSON encoding and
    /// byte-budget trimming run off the UI thread (`"runecap-encode"`), the native OS Save
    /// dialog prompts for the output path while holding `<= 512 KiB`, and atomic disk I/O runs
    /// off the UI thread (`"runecap-save"`).
    pub fn save_diagnostic_capture(s: &mut dyn DiagHost) {
        if s.window_hidden() {
            return;
        }
        let destination = CaptureDestination::Save;
        let effect = machine_step(s, Event::Request { destination });
        match effect {
            Effect::BeginSaveCapture { fence } => {
                // Showing the waiting toast mutates the host toast stack, guaranteeing a drawn
                // frame so `on_frame_drawn` runs promptly without polling or extra timers.
                let waiting_toast = s.toast_waiting(t!("rune.diagCapture.capturing"));
                let event = Event::SaveCaptureArmed { fence, waiting_toast };
                let armed = machine_step(s, event);
                arm_or_dismiss(s, armed);
            }
            Effect::PulseBusy(busy) => pulse_busy(s, busy),
            other => dismiss_effect(s, other),
        }
    }

    /// Starts a strict privacy-safe `.runecap` v1 live capture for main-window inspection
    /// (`diag.inspect_capture` **"Inspect live capture"**), opening `shell::diag::viewer` via
    /// `open_bytes` with zero dialogs once off-UI encoding completes.
    pub fn inspect_diagnostic_capture(
        s: &mut dyn DiagHost,
        return_focus: Option<String>,
        tx: &mut Tx,
    ) {
        if s.window_hidden() || s.window_is_settings() {
            return;
        }
        let destination = CaptureDestination::Inspect { return_focus };
        let effect = machine_step(s, Event::Request { destination });
        match effect {
            Effect::BeginInspectCapture { fence } => {
                // Showing the waiting toast mutates the host toast stack, guaranteeing a drawn
                // frame so `on_frame_drawn` runs promptly even on non-input command invocations.
                let waiting_toast = s.toast_waiting(t!("rune.diagCapture.capturing"));
                let armed = machine_step(s, Event::InspectCaptureArmed { fence, waiting_toast });
                arm_or_dismiss(s, armed);
                tx.instant();
            }
            Effect::PulseBusy(busy) => {
                pulse_busy(s, busy);
                tx.instant();
            }
            other => dismiss_effect(s, other),
        }
    }

    fn arm_or_dismiss(s: &mut dyn DiagHost, effect: Effect) {
        match effect {
            Effect::ArmFramePrepare { fence } => {
                if let Some(slot) = s.capture_untracked()
                    && let Ok(mut handoff) = slot.handoff.try_borrow_mut()
                {
                    *handoff = FrameHandoff::Armed { fence };
                }
            }
            other => dismiss_effect(s, other),
        }
    }

    fn pulse_busy(s: &mut dyn DiagHost, busy: BusyKind) {
        match busy {
            BusyKind::Capturing { fence } => {
                let toast_id = s.toast_waiting(t!("rune.diagCapture.capturing"));
                step_dismiss(s, Event::WaitingToastUpdated { fence, toast_id });
            }
            BusyKind::Picking { fence } => {
                let picking = t!("rune.diagCapture.picking").to_owned();
                let toast_id = s.toast_noted(picking, String::new());
                step_dismiss(s, Event::PickingToastUpdated { fence, toast_id });
            }
            BusyKind::Writing { fence } => {
                let toast_id = s.toast_waiting(t!("rune.diagCapture.saving"));
                step_dismiss(s, Event::WaitingToastUpdated { fence, toast_id });
            }
        }
    }

    /// Runs after each drawn frame on the UI thread; performs only a counter bump and one
    /// `FrameHandoff` check while idle (zero allocations, zero locks, zero `Tracked` reads).
    /// When armed for the active `CaptureFence`, snapshots a strict privacy-filtered `Runecap` via
    /// `prepare_from_runtime` and hands it off without running JSON encoding, trimming, or BLAKE3
    /// hashing on the UI thread.
    #[inline]
    pub fn on_frame_drawn<H: DiagHost + 'static>(rt: &Runtime<H>) {
        on_frame_drawn_in(&rt.state, &|frame| prepare_strict(rt, frame, rt.state.build_identity()));
    }

    #[inline(never)]
    fn on_frame_drawn_in(s: &dyn DiagHost, prepare: &dyn Fn(u64) -> PreparedResult) {
        let Some(slot) = s.capture_untracked() else {
            return;
        };
        let frame = slot.presented_frames.get().saturating_add(1);
        slot.presented_frames.set(frame);
        let armed_fence = {
            let Ok(mut handoff) = slot.handoff.try_borrow_mut() else {
                return;
            };
            match *handoff {
                FrameHandoff::Armed { fence } => {
                    *handoff = FrameHandoff::Inactive;
                    fence
                }
                FrameHandoff::Inactive | FrameHandoff::Ready { .. } => return,
            }
        };
        if !slot.machine.phase.matches_capturing(armed_fence) {
            return;
        }
        let result = prepare(frame);
        if !slot.machine.phase.matches_capturing(armed_fence) {
            return;
        }
        if let Ok(mut handoff) = slot.handoff.try_borrow_mut() {
            *handoff = FrameHandoff::Ready { fence: armed_fence, result };
        }
        if let Some(waker) = s.diag_waker_untracked() {
            waker();
        }
    }

    /// Advances window generation, cancels off-UI encoding, clears pending handoff state,
    /// dismisses any tracked capture toast, and enters terminal `Phase::Closed` when a window
    /// closes.
    pub fn on_close(s: &mut dyn DiagHost) {
        step_abort(s, Event::Close);
    }

    fn abort_handoff_and_worker(s: &mut dyn DiagHost, dismiss_toast: Option<u64>) {
        if let Some(slot) = s.capture_untracked() {
            slot.worker.cancel();
            if let Ok(mut handoff) = slot.handoff.try_borrow_mut() {
                *handoff = FrameHandoff::Inactive;
            }
        }
        if let Some(id) = dismiss_toast {
            s.toast_dismiss(id);
        }
    }

    /// Advances an in-flight diagnostic capture; returns immediately with zero work while idle.
    pub fn poll(s: &mut dyn DiagHost, tx: &mut Tx) -> bool {
        let event = {
            let Some(slot) = s.capture_untracked() else {
                return false;
            };
            match &slot.machine.phase {
                Phase::Idle
                | Phase::StartingCapture { .. }
                | Phase::StartingEncode { .. }
                | Phase::Picking(_)
                | Phase::StartingWrite { .. }
                | Phase::Closed => return false,
                Phase::Capturing { .. } => {
                    let ready = slot.handoff.try_borrow_mut().ok().and_then(|mut handoff| {
                        match std::mem::take(&mut *handoff) {
                            FrameHandoff::Ready { fence, result } => Some((fence, result)),
                            other => {
                                *handoff = other;
                                None
                            }
                        }
                    });
                    let Some((fence, result)) = ready else {
                        return false;
                    };
                    Event::Prepared { fence, result }
                }
                Phase::Encoding(enc) => match enc.rx.try_recv() {
                    Ok(outcome) => Event::EncodeFinished(outcome),
                    Err(TryRecvError::Empty) => return false,
                    Err(TryRecvError::Disconnected) => {
                        Event::EncodeChannelClosed { fence: enc.fence }
                    }
                },
                Phase::Writing(w) => match w.rx.try_recv() {
                    Ok(outcome) => Event::WriteFinished(outcome),
                    Err(TryRecvError::Empty) => return false,
                    Err(TryRecvError::Disconnected) => {
                        Event::WriteChannelClosed { fence: w.fence }
                    }
                },
            }
        };
        let effect = machine_step(s, event);
        match effect {
            Effect::BeginEncode { fence, prepared } => enqueue_encoder(s, fence, prepared),
            Effect::OpenSaveDialog { fence, waiting_toast } => {
                s.toast_dismiss(waiting_toast);
                if s.window_hidden() {
                    step_dismiss(s, Event::DialogCancelled { fence });
                    return true;
                }
                let options = FileDialogOptions {
                    title: t!("rune.diagCapture.saveTitle").to_owned(),
                    directory: s.capture_dialog_dir(),
                    file_name: Some(default_file_name(s.now_ms())),
                    filters: vec![(
                        t!("rune.diagCapture.filterLabel").to_owned(),
                        vec!["runecap".to_owned()],
                    )],
                    add_to_recent: false,
                    ..Default::default()
                };
                s.save_file_dialog(
                    options,
                    tx,
                    Box::new(move |s, answer, tx| {
                        on_dialog_answer(s, fence, answer, tx);
                    }),
                );
                true
            }
            Effect::OpenViewer { frozen, waiting_toast, return_focus } => {
                s.toast_dismiss(waiting_toast);
                if s.window_hidden() || s.window_is_settings() {
                    return true;
                }
                let (bytes, label) = (frozen.bytes, live_source_label(s.now_ms()));
                if return_focus.is_none() || return_focus.as_deref() == tx.focused() {
                    super::super::viewer::open_bytes(s, bytes, label, tx);
                } else {
                    super::super::viewer::open_bytes_with_focus(s, bytes, label, return_focus, tx);
                }
                true
            }
            effect @ Effect::Fail { .. } => {
                apply_fail_or_dismiss(s, effect);
                true
            }
            Effect::WriteComplete { waiting_toast, result } => {
                s.toast_dismiss(waiting_toast);
                match result {
                    Ok((path, meta)) => {
                        s.toast_saved_reveal(
                            t!("rune.diagCapture.done").to_owned(),
                            format_saved_description(&path, &meta),
                            reveal_label().to_owned(),
                            path,
                        );
                    }
                    Err(failure) => {
                        let detail = format_write_failure(&failure);
                        s.toast_fail(t!("rune.diagCapture.failed").to_owned(), detail);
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

    fn dismiss_effect(s: &mut dyn DiagHost, effect: Effect) {
        if let Effect::DismissToast(id) = effect {
            s.toast_dismiss(id);
        }
    }

    fn apply_fail_or_dismiss(s: &mut dyn DiagHost, effect: Effect) {
        match effect {
            Effect::Fail { origin, dismiss_toast, detail } => {
                if let Some(id) = dismiss_toast {
                    s.toast_dismiss(id);
                }
                let msg = match detail {
                    FailDetail::Plain(why) => opencode_ui::toast::plain(&why),
                    FailDetail::WorkerStopped => t!("rune.diagCapture.workerStopped").to_owned(),
                };
                let title = match origin {
                    FailOrigin::Save => t!("rune.diagCapture.failed"),
                    FailOrigin::Inspect => t!("rune.diagCapture.inspectFailed"),
                };
                s.toast_fail(title.to_owned(), msg);
            }
            other => dismiss_effect(s, other),
        }
    }

    fn enqueue_encoder(s: &mut dyn DiagHost, fence: CaptureFence, prepared: Box<Runecap>) -> bool {
        let waker = s.diag_waker();
        let res = s.capture_or_default_mut().worker.enqueue(fence, prepared, waker);
        match res {
            Ok(rx) => {
                step_dismiss(s, Event::EncodeStarted { fence, rx });
                false
            }
            Err(why) => {
                opencode_kernel::diag_eprintln!("diagnostic capture encode: {why}");
                step_fail(s, Event::EncodeSpawnFailed { fence, why });
                true
            }
        }
    }

    fn on_dialog_answer(
        s: &mut dyn DiagHost,
        fence: CaptureFence,
        answer: FileDialogResult,
        tx: &mut Tx,
    ) {
        let event = match answer {
            Ok(Some(raw)) => Event::DialogPicked { fence, dest: ensure_runecap_extension(raw) },
            Ok(None) => Event::DialogCancelled { fence },
            Err(err) => Event::DialogFailed { fence, why: err.to_string() },
        };
        match machine_step(s, event) {
            Effect::BeginWrite { fence, dest, frozen, dismiss_toast } => {
                if let Some(id) = dismiss_toast {
                    s.toast_dismiss(id);
                }
                spawn_writer(s, fence, dest, *frozen);
            }
            other => apply_fail_or_dismiss(s, other),
        }
        tx.instant();
    }

    fn spawn_writer(
        s: &mut dyn DiagHost,
        fence: CaptureFence,
        dest: DestinationPath,
        frozen: FrozenCapture,
    ) {
        let now_ms = s.now_ms();
        let waker = s.diag_waker();
        let (tx, rx) = mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name("runecap-save".into())
            .spawn(move || {
                // Declared first so LIFO drop invokes `waker()` AFTER `tx` closes and any `.part`
                // guard cleans up, including on panic unwind.
                let _wake = WakeOnDrop(waker);
                let outcome_tx = tx;
                let result = match write_capture_file(&dest, now_ms, fence.attempt, &frozen.bytes) {
                    Ok(()) => Ok((dest.into_path(), frozen.meta)),
                    Err(WriteError::ExistsAfterExtension) => {
                        Err(WriteFailure::exists_after_extension(dest.into_path()))
                    }
                    Err(WriteError::Io(err)) => {
                        opencode_kernel::diag_eprintln!("diagnostic capture save: {err}");
                        Err(WriteFailure::io(err.to_string()))
                    }
                };
                drop(outcome_tx.send(WriteOutcome { fence, result }));
                drop(outcome_tx);
            });
        match spawn {
            Ok(_) => {
                let waiting_toast = s.toast_waiting(t!("rune.diagCapture.saving"));
                step_dismiss(s, Event::WriteStarted { fence, waiting_toast, rx });
            }
            Err(err) => {
                opencode_kernel::diag_eprintln!("diagnostic capture save: {err}");
                step_fail(s, Event::WriteSpawnFailed { fence, why: err.to_string() });
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    DiagCapture, cancel_inspect, has_active_inspect, inspect_diagnostic_capture, on_close,
    on_frame_drawn, poll, save_diagnostic_capture,
};
