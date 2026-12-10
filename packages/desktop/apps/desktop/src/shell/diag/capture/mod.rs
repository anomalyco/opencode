//! Privacy-safe `.runecap` v1 observed diagnostic capture (`diag.save_capture` and 1-click live
//! `PerfPanel` inspection).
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
//! - `CaptureDestination::Inspect` (`PerfPanel` **"Inspect live capture"**): bypasses all file
//!   dialogs and hands the encoded `.runecap` bytes directly to `shell::diag::viewer::open_bytes`
//!   (decoded and checkpoint-indexed off the UI thread on `"runecap-viewer"`).
//!
//! # Zero extra idle overhead & bounded memory
//! This module never allocates a `Rewind` ring buffer or continuous `CaptureRecorder`, spawns no
//! worker threads, and arms no timers while idle. When invoked, it snapshots whatever `Rewind`
//! handle is already attached to the runtime (Settings › Developer › Rewind, `crate::glitch`,
//! which defaults to on with a 60 s / 24 MB ring), or captures a strict semantic snapshot alone
//! (`0` timeline frames) when Rewind is turned off.

#[cfg(not(target_arch = "wasm32"))]
mod io;
#[cfg(not(target_arch = "wasm32"))]
mod machine;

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
    use std::sync::mpsc::{self, TryRecvError};

    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use rune::rewind::capture::Runecap;
    use rune::{FileDialogOptions, FileDialogResult, Runtime, Tx};

    use super::io::{
        DestinationPath, EncodeWorker, FrozenCapture, PreparedResult, WakeOnDrop, WriteError,
        WriteFailure, default_file_name, ensure_runecap_extension, format_saved_description,
        format_write_failure, live_source_label, prepare_strict, reveal_label, write_capture_file,
    };
    pub(crate) use super::machine::LiveInspectStatus;
    use super::machine::{
        BusyKind, CaptureDestination, CaptureFence, CaptureMachine, Effect, Event, FailDetail,
        FailOrigin, Phase, WriteOutcome, step,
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
        /// Armed to prepare the next drawn frame belonging to `fence`.
        Armed { fence: CaptureFence },
        /// Prepared by `on_frame_drawn` for `fence`; waiting for `poll` to enqueue off-UI encoding.
        Ready {
            fence: CaptureFence,
            result: PreparedResult,
        },
    }

    #[derive(Default)]
    pub(crate) struct DiagCapture {
        machine: CaptureMachine,
        worker: EncodeWorker,
        /// Per-window drawn frame count reported into `CaptureIdentity::presented_frame`.
        presented_frames: Cell<u64>,
        /// Typed handoff across the shared `&Runtime<App>` boundary of `on_frame_drawn`.
        handoff: RefCell<FrameHandoff>,
    }

    /// Projected capture status passed into `PerfPanel`'s `region_with` inputs (`try_untracked`
    /// avoids `Tracked` invalidations across intermediate `Capturing -> Encoding` transitions).
    #[inline]
    pub(crate) fn live_inspect_status(s: &App) -> LiveInspectStatus {
        s.kernel
            .slots
            .try_untracked(&DIAG_CAPTURE)
            .map_or(LiveInspectStatus::Idle, |slot| {
                slot.machine.phase.live_inspect_status()
            })
    }

    /// Untracked predicate for `escape.diag_capture_inspect`: `true` strictly while an in-flight
    /// live-inspect capture is arming or encoding.
    #[inline]
    pub(crate) fn has_active_inspect(s: &App) -> bool {
        s.kernel
            .slots
            .try_untracked(&DIAG_CAPTURE)
            .is_some_and(|slot| slot.machine.phase.has_active_inspect())
    }

    /// Cancels an in-flight live-inspect capture, clearing `FrameHandoff` and fencing off-UI
    /// encoding without disturbing any active `diag.save_capture` flow.
    pub(crate) fn cancel_inspect(s: &mut App, tx: &mut Tx) {
        let Some(slot) = s.kernel.slots.try_get_mut(&DIAG_CAPTURE) else {
            return;
        };
        let effect = step(&mut slot.machine, Event::CancelInspect);
        if let Effect::AbortCapture { dismiss_toast } = effect {
            abort_handoff_and_worker(s, dismiss_toast);
            tx.instant();
        } else {
            dismiss_effect(s, effect);
        }
    }

    impl App {
        /// Starts a strict privacy-safe `.runecap` v1 diagnostic capture saved to disk
        /// (`diag.save_capture`).
        ///
        /// Preparation runs once on the next drawn frame (`on_frame_drawn`), JSON encoding and
        /// byte-budget trimming run off the UI thread (`"runecap-encode"`), the native OS Save
        /// dialog prompts for the output path while holding `<= 512 KiB`, and atomic disk I/O runs
        /// off the UI thread (`"runecap-save"`).
        pub(crate) fn save_diagnostic_capture(&mut self) {
            if self.window.hidden {
                return;
            }
            let effect = step(
                &mut self.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                Event::Request {
                    destination: CaptureDestination::Save,
                },
            );
            match effect {
                Effect::BeginSaveCapture { fence } => {
                    // Showing the waiting toast mutates `self.toast`, guaranteeing a drawn frame
                    // so `on_frame_drawn` runs promptly without polling or extra timers.
                    let waiting_toast =
                        status_toast::waiting(self, t!("rune.diagCapture.capturing"));
                    let armed = step(
                        &mut self.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                        Event::SaveCaptureArmed {
                            fence,
                            waiting_toast,
                        },
                    );
                    arm_or_dismiss(self, armed);
                }
                Effect::PulseBusy(busy) => pulse_busy(self, busy),
                other => dismiss_effect(self, other),
            }
        }

        /// Starts a 1-click strict privacy-safe `.runecap` v1 live capture for main-window
        /// inspection (`PerfPanel` **"Inspect live capture"**), opening `shell::diag::viewer` via
        /// `open_bytes` with zero dialogs once off-UI encoding completes.
        pub(crate) fn inspect_diagnostic_capture(
            &mut self,
            return_focus: Option<String>,
            tx: &mut Tx,
        ) {
            if self.window.hidden || self.window.is_settings() {
                return;
            }
            let effect = step(
                &mut self.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                Event::Request {
                    destination: CaptureDestination::Inspect { return_focus },
                },
            );
            match effect {
                Effect::BeginInspectCapture { fence } => {
                    let armed = step(
                        &mut self.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                        Event::InspectCaptureArmed { fence },
                    );
                    arm_or_dismiss(self, armed);
                    tx.instant();
                }
                Effect::PulseBusy(busy) => {
                    pulse_busy(self, busy);
                    tx.instant();
                }
                other => dismiss_effect(self, other),
            }
        }
    }

    fn arm_or_dismiss(s: &mut App, effect: Effect) {
        match effect {
            Effect::ArmFramePrepare { fence } => {
                if let Some(slot) = s.kernel.slots.try_untracked(&DIAG_CAPTURE)
                    && let Ok(mut handoff) = slot.handoff.try_borrow_mut()
                {
                    *handoff = FrameHandoff::Armed { fence };
                }
            }
            other => dismiss_effect(s, other),
        }
    }

    fn pulse_busy(s: &mut App, busy: BusyKind) {
        match busy {
            BusyKind::SaveCapturing { fence } => {
                let toast_id = status_toast::waiting(s, t!("rune.diagCapture.capturing"));
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::WaitingToastUpdated { fence, toast_id },
                );
                dismiss_effect(s, next);
            }
            BusyKind::InspectCapturing => {
                status_toast::say(s, t!("rune.diagCapture.capturing"), "");
            }
            BusyKind::Picking { fence } => {
                let (title, description) = status_toast::noted(
                    s,
                    t!("rune.diagCapture.picking").to_owned(),
                    String::new(),
                );
                let toast_id = status_toast::show(
                    s,
                    status_toast::Entry::new(title, description, false),
                    Some(status_toast::DURATION),
                );
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::PickingToastUpdated { fence, toast_id },
                );
                dismiss_effect(s, next);
            }
            BusyKind::Writing { fence } => {
                let toast_id = status_toast::waiting(s, t!("rune.diagCapture.saving"));
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::WaitingToastUpdated { fence, toast_id },
                );
                dismiss_effect(s, next);
            }
        }
    }

    /// Runs after each drawn frame on the UI thread; performs only a counter bump and one
    /// `FrameHandoff` check while idle (zero allocations, zero locks, zero `Tracked` reads).
    /// When armed for the active `CaptureFence`, snapshots a strict privacy-filtered `Runecap` via
    /// `prepare_from_runtime` and hands it off without running JSON encoding, trimming, or BLAKE3
    /// hashing on the UI thread.
    pub(crate) fn on_frame_drawn(rt: &Runtime<App>) {
        let Some(slot) = rt.state.kernel.slots.try_untracked(&DIAG_CAPTURE) else {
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
        let result = prepare_strict(rt, frame);
        if !slot.machine.phase.matches_capturing(armed_fence) {
            return;
        }
        if let Ok(mut handoff) = slot.handoff.try_borrow_mut() {
            *handoff = FrameHandoff::Ready {
                fence: armed_fence,
                result,
            };
        }
        if let Some(waker) = rune::Tracked::untracked(&rt.state.waker).as_ref() {
            waker();
        }
    }

    /// Advances window generation, cancels off-UI encoding, clears pending handoff state,
    /// dismisses any tracked capture toast, and enters terminal `Phase::Closed` when a window
    /// closes.
    pub(crate) fn on_close(s: &mut App) {
        let Some(slot) = s.kernel.slots.try_get_mut(&DIAG_CAPTURE) else {
            return;
        };
        let effect = step(&mut slot.machine, Event::Close);
        if let Effect::AbortCapture { dismiss_toast } = effect {
            abort_handoff_and_worker(s, dismiss_toast);
        } else {
            dismiss_effect(s, effect);
        }
    }

    fn abort_handoff_and_worker(s: &mut App, dismiss_toast: Option<u64>) {
        if let Some(slot) = s.kernel.slots.try_untracked(&DIAG_CAPTURE) {
            slot.worker.cancel();
            if let Ok(mut handoff) = slot.handoff.try_borrow_mut() {
                *handoff = FrameHandoff::Inactive;
            }
        }
        if let Some(id) = dismiss_toast {
            status_toast::dismiss_id(s, id);
        }
    }

    /// Advances an in-flight diagnostic capture; returns immediately with zero work while idle.
    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let event = {
            let Some(slot) = s.kernel.slots.try_untracked(&DIAG_CAPTURE) else {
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
        let effect = step(
            &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
            event,
        );
        match effect {
            Effect::BeginEncode { fence, prepared } => enqueue_encoder(s, fence, prepared),
            Effect::OpenSaveDialog {
                fence,
                waiting_toast,
            } => {
                status_toast::dismiss_id(s, waiting_toast);
                if s.window.hidden {
                    let cancel = step(
                        &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                        Event::DialogCancelled { fence },
                    );
                    dismiss_effect(s, cancel);
                    return true;
                }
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
                tx.save_file(options, move |s: &mut App, answer, tx: &mut Tx| {
                    on_dialog_answer(s, fence, answer, tx);
                });
                true
            }
            Effect::OpenViewer {
                frozen,
                return_focus,
            } => {
                if s.window.hidden || s.window.is_settings() {
                    return true;
                }
                let label = live_source_label(*s.now_ms);
                if return_focus.is_none() || return_focus.as_deref() == tx.focused() {
                    crate::diag_viewer::open_bytes(s, frozen.bytes, label, tx);
                } else {
                    crate::diag_viewer::open_bytes_with_focus(
                        s,
                        frozen.bytes,
                        label,
                        return_focus,
                        tx,
                    );
                }
                true
            }
            effect @ Effect::Fail { .. } => {
                apply_fail_or_dismiss(s, effect);
                true
            }
            Effect::WriteComplete {
                waiting_toast,
                result,
            } => {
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
            Effect::Fail {
                origin,
                dismiss_toast,
                detail,
            } => {
                if let Some(id) = dismiss_toast {
                    status_toast::dismiss_id(s, id);
                }
                let msg = match detail {
                    FailDetail::Plain(why) => status_toast::plain(&why),
                    FailDetail::WorkerStopped => t!("rune.diagCapture.workerStopped").to_owned(),
                };
                let title = match origin {
                    FailOrigin::Save => t!("rune.diagCapture.failed"),
                    FailOrigin::Inspect => t!("rune.diagCapture.inspectFailed"),
                };
                status_toast::fail(s, title, msg);
            }
            other => dismiss_effect(s, other),
        }
    }

    fn enqueue_encoder(s: &mut App, fence: CaptureFence, prepared: Box<Runecap>) -> bool {
        let waker = (*s.waker).clone();
        let res = s
            .kernel
            .slots
            .get_or_default(&DIAG_CAPTURE)
            .worker
            .enqueue(fence, prepared, waker);
        match res {
            Ok(rx) => {
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::EncodeStarted { fence, rx },
                );
                dismiss_effect(s, next);
                false
            }
            Err(why) => {
                eprintln!("diagnostic capture encode: {why}");
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::EncodeSpawnFailed { fence, why },
                );
                apply_fail_or_dismiss(s, next);
                true
            }
        }
    }

    fn on_dialog_answer(s: &mut App, fence: CaptureFence, answer: FileDialogResult, tx: &mut Tx) {
        let event = match answer {
            Ok(Some(raw_path)) => Event::DialogPicked {
                fence,
                dest: ensure_runecap_extension(raw_path),
            },
            Ok(None) => Event::DialogCancelled { fence },
            Err(err) => Event::DialogFailed {
                fence,
                why: err.to_string(),
            },
        };
        let effect = step(
            &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
            event,
        );
        match effect {
            Effect::BeginWrite {
                fence,
                dest,
                frozen,
                dismiss_toast,
            } => {
                if let Some(id) = dismiss_toast {
                    status_toast::dismiss_id(s, id);
                }
                spawn_writer(s, fence, dest, *frozen);
            }
            other => apply_fail_or_dismiss(s, other),
        }
        tx.instant();
    }

    fn spawn_writer(
        s: &mut App,
        fence: CaptureFence,
        dest: DestinationPath,
        frozen: FrozenCapture,
    ) {
        let now_ms = *s.now_ms;
        let waker = (*s.waker).clone();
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
                        eprintln!("diagnostic capture save: {err}");
                        Err(WriteFailure::io(err.to_string()))
                    }
                };
                drop(outcome_tx.send(WriteOutcome { fence, result }));
                drop(outcome_tx);
            });
        match spawn {
            Ok(_) => {
                let waiting_toast = status_toast::waiting(s, t!("rune.diagCapture.saving"));
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::WriteStarted {
                        fence,
                        waiting_toast,
                        rx,
                    },
                );
                dismiss_effect(s, next);
            }
            Err(err) => {
                eprintln!("diagnostic capture save: {err}");
                let next = step(
                    &mut s.kernel.slots.get_or_default(&DIAG_CAPTURE).machine,
                    Event::WriteSpawnFailed {
                        fence,
                        why: err.to_string(),
                    },
                );
                apply_fail_or_dismiss(s, next);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{
    DIAG_CAPTURE, LiveInspectStatus, cancel_inspect, has_active_inspect, live_inspect_status,
    on_close, on_frame_drawn, poll,
};
