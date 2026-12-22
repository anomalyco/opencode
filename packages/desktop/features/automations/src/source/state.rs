//! Explicit polling wake, list-fetch, and command-probe state machines for Automations.

use std::sync::Arc;

/// Explicit timer-arming state machine for automations polling so each due deadline is
/// scheduled once instead of pushing a fresh relative `wake_after` on every poll (which creates a
/// self-sustaining idle wake echo chamber).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PollWake {
    #[default]
    Idle,
    Armed {
        due: f64,
    },
}

pub(super) enum WakeEvent {
    Sync { now: f64, want_due: Option<f64> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WakeEffect {
    None,
    Arm(f64),
    Cancel,
}

pub(super) fn step_wake(state: &mut PollWake, event: WakeEvent) -> WakeEffect {
    let WakeEvent::Sync { now, want_due } = event;
    match (*state, want_due) {
        (PollWake::Idle, None) => WakeEffect::None,
        (PollWake::Armed { .. }, None) => {
            *state = PollWake::Idle;
            WakeEffect::Cancel
        }
        (PollWake::Armed { due: prev }, Some(due)) if prev > now + 1e-6 && prev <= due + 1e-6 => {
            WakeEffect::None
        }
        (_, Some(due)) => {
            *state = PollWake::Armed { due };
            WakeEffect::Arm(due)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FetchPhase {
    #[default]
    Idle,
    Pending,
    PendingRevalidate,
    Loaded {
        last_at: f64,
    },
    Unsupported,
    Failed {
        last_at: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FetchEvent {
    Start,
    SpawnFailed,
    InvalidateCommands,
    InvalidateList,
    Revalidate,
    Mutated,
    ListSupported { rows_changed: bool, now: f64 },
    ListUnsupported { had_rows: bool },
    ListFailed { now: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FetchEffect {
    None,
    Changed,
    ReplaceRows,
    ClearRows,
}

pub(super) fn step_fetch(phase: &mut FetchPhase, event: FetchEvent) -> FetchEffect {
    let prev = *phase;
    match (prev, event) {
        (
            FetchPhase::Idle | FetchPhase::Loaded { .. } | FetchPhase::Failed { .. },
            FetchEvent::Start,
        ) => {
            *phase = FetchPhase::Pending;
            FetchEffect::Changed
        }
        (FetchPhase::Pending | FetchPhase::PendingRevalidate, FetchEvent::SpawnFailed)
        | (FetchPhase::Unsupported, FetchEvent::InvalidateCommands | FetchEvent::InvalidateList)
        | (FetchPhase::Loaded { .. }, FetchEvent::InvalidateList | FetchEvent::Revalidate)
        | (FetchPhase::Failed { .. }, FetchEvent::Revalidate)
        | (
            FetchPhase::PendingRevalidate,
            FetchEvent::ListUnsupported { .. } | FetchEvent::ListFailed { .. },
        ) => {
            *phase = FetchPhase::Idle;
            FetchEffect::Changed
        }
        (FetchPhase::Pending, FetchEvent::InvalidateList | FetchEvent::Revalidate) => {
            *phase = FetchPhase::PendingRevalidate;
            FetchEffect::Changed
        }
        (FetchPhase::Idle, FetchEvent::Mutated) => FetchEffect::None,
        (_, FetchEvent::Mutated) => {
            *phase = FetchPhase::Idle;
            FetchEffect::Changed
        }
        (FetchPhase::PendingRevalidate, FetchEvent::ListSupported { rows_changed, .. }) => {
            *phase = FetchPhase::Idle;
            if rows_changed {
                FetchEffect::ReplaceRows
            } else {
                FetchEffect::Changed
            }
        }
        (_, FetchEvent::ListSupported { rows_changed, now }) => {
            *phase = FetchPhase::Loaded { last_at: now };
            if rows_changed {
                FetchEffect::ReplaceRows
            } else if matches!(prev, FetchPhase::Loaded { .. }) {
                FetchEffect::None
            } else {
                FetchEffect::Changed
            }
        }
        (_, FetchEvent::ListUnsupported { had_rows }) => {
            *phase = FetchPhase::Unsupported;
            if had_rows {
                FetchEffect::ClearRows
            } else if matches!(prev, FetchPhase::Unsupported) {
                FetchEffect::None
            } else {
                FetchEffect::Changed
            }
        }
        (_, FetchEvent::ListFailed { now }) => {
            *phase = FetchPhase::Failed { last_at: now };
            if matches!(prev, FetchPhase::Failed { .. }) {
                FetchEffect::None
            } else {
                FetchEffect::Changed
            }
        }
        _ => FetchEffect::None,
    }
}

pub(super) fn fetch_would_change(mut phase: FetchPhase, event: FetchEvent) -> bool {
    step_fetch(&mut phase, event) != FetchEffect::None
}

/// Opaque identity token for an in-flight `/automation` command probe.
/// Each token owns a distinct `Arc` allocation, so dropping or replacing a `CmdOffer::Pending`
/// entry rejects older in-flight probe results without a separate counter.
#[derive(Clone, Debug)]
pub struct ProbeToken(Arc<()>);

impl ProbeToken {
    pub(in super::super) fn new() -> Self {
        Self(Arc::new(()))
    }
}

impl PartialEq for ProbeToken {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ProbeToken {}

#[derive(Clone, Debug, PartialEq)]
pub enum CmdOffer {
    Pending(ProbeToken),
    Offered,
    Absent,
    Failed { last_at: f64 },
}
