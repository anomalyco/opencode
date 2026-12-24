//! Explicit scroll-suppression state machine for the session-tab hover preview card.

#![forbid(unsafe_code)]

/// Settle delay after the last tab-strip scroll tick before opening a warm preview card.
pub(super) const SCROLL_SETTLE_SECS: f64 = 0.14;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WheelLatch {
    #[default]
    Free,
    StillPointer,
}

/// Keeps slow wheel scrolls across wide tabs and native/momentum scrolling suppressed until scroll
/// settles or the pointer physically moves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ScrollHold {
    #[default]
    Open,
    Until {
        deadline: f64,
        latch: WheelLatch,
    },
}

pub(super) enum ScrollHoldEvent {
    Wheel { now: f64 },
    PointerMoved,
    HoverCheck { now: f64, inside: bool },
    Settle { now: f64 },
    Clear,
}

pub(super) enum ScrollHoldEffect {
    None,
    DeferUntil(f64),
    Expired,
}

pub(super) fn step_scroll_hold(state: &mut ScrollHold, event: ScrollHoldEvent) -> ScrollHoldEffect {
    match event {
        ScrollHoldEvent::Wheel { now } => {
            let next = now + SCROLL_SETTLE_SECS;
            let deadline = match *state {
                ScrollHold::Until { deadline, .. } => deadline.max(next),
                ScrollHold::Open => next,
            };
            *state = ScrollHold::Until {
                deadline,
                latch: WheelLatch::StillPointer,
            };
            ScrollHoldEffect::DeferUntil(deadline)
        }
        ScrollHoldEvent::PointerMoved => {
            match *state {
                ScrollHold::Until { deadline, .. } => {
                    *state = ScrollHold::Until {
                        deadline,
                        latch: WheelLatch::Free,
                    };
                }
                ScrollHold::Open => {}
            }
            ScrollHoldEffect::None
        }
        ScrollHoldEvent::HoverCheck { now, inside } => {
            let next = now + SCROLL_SETTLE_SECS;
            match *state {
                ScrollHold::Until { deadline, latch } if now + 1e-6 < deadline => {
                    let extended = deadline.max(next);
                    *state = ScrollHold::Until {
                        deadline: extended,
                        latch,
                    };
                    ScrollHoldEffect::DeferUntil(extended)
                }
                ScrollHold::Until {
                    latch: WheelLatch::StillPointer,
                    ..
                } if inside => {
                    *state = ScrollHold::Until {
                        deadline: next,
                        latch: WheelLatch::StillPointer,
                    };
                    ScrollHoldEffect::DeferUntil(next)
                }
                ScrollHold::Until { .. } | ScrollHold::Open => {
                    *state = ScrollHold::Open;
                    ScrollHoldEffect::None
                }
            }
        }
        ScrollHoldEvent::Settle { now } => match *state {
            ScrollHold::Until { deadline, .. } if now + 1e-6 < deadline => {
                ScrollHoldEffect::DeferUntil(deadline)
            }
            ScrollHold::Until { .. } => {
                *state = ScrollHold::Open;
                ScrollHoldEffect::Expired
            }
            ScrollHold::Open => ScrollHoldEffect::None,
        },
        ScrollHoldEvent::Clear => {
            let had_deadline = matches!(*state, ScrollHold::Until { .. });
            *state = ScrollHold::Open;
            if had_deadline {
                ScrollHoldEffect::Expired
            } else {
                ScrollHoldEffect::None
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ScrollGate {
    pub(super) hold: ScrollHold,
    pub(super) last_pointer: Option<[f32; 2]>,
}

