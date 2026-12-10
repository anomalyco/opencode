//! Explicit scroll-suppression state machine for the session-tab hover preview card.

#![forbid(unsafe_code)]

use super::{App, SCROLL_SETTLE_SECS, floating};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollSurface {
    TabGroups = 0,
    Sections = 1,
    Consolidated = 2,
    Customize = 3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WheelLatch {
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
    LatchedStill,
}

pub(super) enum ScrollHoldEvent {
    ScrollMoved { now: f64 },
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
        ScrollHoldEvent::ScrollMoved { now } => {
            let next = now + SCROLL_SETTLE_SECS;
            let (deadline, latch) = match *state {
                ScrollHold::Open => (next, WheelLatch::Free),
                ScrollHold::Until { deadline, latch } => (deadline.max(next), latch),
                ScrollHold::LatchedStill => (next, WheelLatch::StillPointer),
            };
            *state = ScrollHold::Until { deadline, latch };
            ScrollHoldEffect::DeferUntil(deadline)
        }
        ScrollHoldEvent::Wheel { now } => {
            let next = now + SCROLL_SETTLE_SECS;
            let deadline = match *state {
                ScrollHold::Until { deadline, .. } => deadline.max(next),
                ScrollHold::Open | ScrollHold::LatchedStill => next,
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
                ScrollHold::LatchedStill | ScrollHold::Open => {
                    *state = ScrollHold::Open;
                }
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
                }
                | ScrollHold::LatchedStill
                    if inside =>
                {
                    *state = ScrollHold::Until {
                        deadline: next,
                        latch: WheelLatch::StillPointer,
                    };
                    ScrollHoldEffect::DeferUntil(next)
                }
                ScrollHold::Until {
                    latch: WheelLatch::StillPointer,
                    ..
                }
                | ScrollHold::LatchedStill => {
                    *state = ScrollHold::LatchedStill;
                    ScrollHoldEffect::None
                }
                ScrollHold::Until {
                    latch: WheelLatch::Free,
                    ..
                }
                | ScrollHold::Open => {
                    *state = ScrollHold::Open;
                    ScrollHoldEffect::None
                }
            }
        }
        ScrollHoldEvent::Settle { now } => match *state {
            ScrollHold::Until { deadline, .. } if now + 1e-6 < deadline => {
                ScrollHoldEffect::DeferUntil(deadline)
            }
            ScrollHold::Until { latch, .. } => {
                *state = match latch {
                    WheelLatch::Free => ScrollHold::Open,
                    WheelLatch::StillPointer => ScrollHold::LatchedStill,
                };
                ScrollHoldEffect::Expired
            }
            ScrollHold::Open | ScrollHold::LatchedStill => ScrollHoldEffect::None,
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
    pub(super) offsets: [Option<[f32; 2]>; 4],
    pub(super) last_pointer: Option<[f32; 2]>,
}

/// Observes scroll-offset movement on a sidebar tab scroller so warm tab previews stay suppressed
/// through native scroll ownership and trackpad momentum, settling once scroll stops.
pub(crate) fn watch_scroll(s: &App, surface: ScrollSurface) -> impl Fn(rune::ScrollPos) + 'static {
    let gate = rune::Tracked::untracked(&s.gestures.tab_preview)
        .scroll
        .clone();
    let bridge = floating::bridge_of(s);
    let idx = surface as usize;
    move |at: rune::ScrollPos| {
        let mut g = gate.borrow_mut();
        let moved = g.offsets[idx].is_some_and(|prev| {
            (prev[0] - at.offset[0]).abs() > 0.01 || (prev[1] - at.offset[1]).abs() > 0.01
        });
        g.offsets[idx] = Some(at.offset);
        if moved
            && matches!(
                at.source,
                rune::ScrollSource::Direct
                    | rune::ScrollSource::Momentum
                    | rune::ScrollSource::EdgeReturn
            )
        {
            let (_, _, now) = rune::scroll_watch_state();
            let _ = step_scroll_hold(&mut g.hold, ScrollHoldEvent::ScrollMoved { now });
            drop(g);
            floating::dismiss_from_scroll(&bridge);
        }
    }
}
