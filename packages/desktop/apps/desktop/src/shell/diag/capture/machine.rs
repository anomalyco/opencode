//! Pure explicit state machine for `.runecap` v1 diagnostic captures (`Save` and `Inspect`).
//!
//! Zero filesystem, thread, or UI calls: every phase carries only the fields valid in that phase,
//! `CaptureDestination::Inspect` never enters OS Save-dialog or disk-write phases, and every
//! asynchronous boundary (`FrameHandoff`, `"runecap-encode"`, OS Save dialog, `"runecap-save"`)
//! is fenced by `(window_gen, attempt)` ([`CaptureFence`]) plus terminal [`Phase::Closed`].

use super::io::WriteFailure;

mod events;
mod types;

pub(super) use events::*;
pub(super) use types::*;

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
                | Event::InspectCaptureArmed { waiting_toast: id, .. }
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
            Event::InspectCaptureArmed { fence: f, waiting_toast },
        ) if f == fence && matches!(&*destination, CaptureDestination::Inspect { .. }) => {
            let CaptureDestination::Inspect { return_focus } = *destination else {
                return Effect::DismissToast(waiting_toast);
            };
            state.phase = Phase::Capturing {
                fence,
                target: Box::new(ActiveTarget::Inspect { waiting_toast, return_focus }),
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
                    ActiveTarget::Inspect { waiting_toast, return_focus } => {
                        state.phase = Phase::Idle;
                        Effect::OpenViewer { frozen, waiting_toast, return_focus }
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
            let dismiss_toast = phase.active_toast();
            state.bump_attempt();
            state.phase = Phase::Idle;
            Effect::AbortCapture { dismiss_toast }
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
            | Event::InspectCaptureArmed { waiting_toast: id, .. }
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
