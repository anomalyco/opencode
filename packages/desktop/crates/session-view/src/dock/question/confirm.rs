//! Explicit confirmation-beat state machine for single-select question picks: keeps the picked
//! row and keycap visibly highlighted for [`CONFIRM_BEAT_SECS`] before advancing or submitting so
//! clicks and number keys feel confirmed without requiring a radio button or separate submit step.

use std::rc::Rc;

use rune::{Tx, WakeKey};

use crate::dock::BoundRequest;

/// Confirmation hold before single-select picks advance or submit (skipped under reduced motion).
pub const CONFIRM_BEAT_SECS: f64 = 0.12;

/// Stable wake key for the single-select confirmation beat (`"q_confir"`).
const CONFIRM_WAKE_KEY: WakeKey = WakeKey::new(0x715f_636f_6e66_6972);

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ConfirmState {
    #[default]
    Idle,
    Pending {
        bound: Rc<BoundRequest>,
        tab: usize,
        value: String,
        due: f64,
    },
}

impl ConfirmState {
    #[inline]
    pub(crate) fn is_armed(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    #[inline]
    pub(crate) fn is_for(&self, form: &str) -> bool {
        matches!(self, Self::Pending { bound, .. } if bound.id == form)
    }

    #[inline]
    pub(crate) fn needs_tick(&self, now: f64, valid: bool) -> bool {
        match self {
            Self::Idle => false,
            Self::Pending { due, .. } => !valid || now >= *due,
        }
    }
}

pub(crate) enum ConfirmEvent<'a> {
    Arm {
        bound: Rc<BoundRequest>,
        tab: usize,
        value: String,
        due: f64,
    },
    Tick {
        now: f64,
        valid: bool,
    },
    Cancel,
    Forget(&'a str),
}

pub(crate) enum ConfirmEffect {
    WakeAt(f64),
    CancelWake,
    Advance(Rc<BoundRequest>),
}

/// Pure transition function for [`ConfirmState`].
pub(crate) fn step(state: &mut ConfirmState, event: ConfirmEvent<'_>) -> Option<ConfirmEffect> {
    match event {
        ConfirmEvent::Arm { bound, tab, value, due } => {
            *state = ConfirmState::Pending { bound, tab, value, due };
            Some(ConfirmEffect::WakeAt(due))
        }
        ConfirmEvent::Tick { now, valid } => match state {
            ConfirmState::Idle => None,
            ConfirmState::Pending { due, .. } => {
                if !valid {
                    *state = ConfirmState::Idle;
                    Some(ConfirmEffect::CancelWake)
                } else if now >= *due {
                    let ConfirmState::Pending { bound, .. } = std::mem::take(state) else {
                        unreachable!();
                    };
                    Some(ConfirmEffect::Advance(bound))
                } else {
                    Some(ConfirmEffect::WakeAt(*due))
                }
            }
        },
        ConfirmEvent::Cancel => match state {
            ConfirmState::Idle => None,
            ConfirmState::Pending { .. } => {
                *state = ConfirmState::Idle;
                Some(ConfirmEffect::CancelWake)
            }
        },
        ConfirmEvent::Forget(form) => match state {
            ConfirmState::Pending { bound, .. } if bound.id == form => {
                *state = ConfirmState::Idle;
                Some(ConfirmEffect::CancelWake)
            }
            _ => None,
        },
    }
}

pub(crate) fn apply_effect(effect: Option<ConfirmEffect>, tx: &mut Tx) -> Option<Rc<BoundRequest>> {
    match effect {
        Some(ConfirmEffect::WakeAt(due)) => {
            if due.is_finite() {
                tx.wake_at_key(CONFIRM_WAKE_KEY, due);
            }
            None
        }
        Some(ConfirmEffect::CancelWake) => {
            tx.cancel_wake(CONFIRM_WAKE_KEY);
            None
        }
        Some(ConfirmEffect::Advance(bound)) => {
            tx.cancel_wake(CONFIRM_WAKE_KEY);
            Some(bound)
        }
        None => None,
    }
}
