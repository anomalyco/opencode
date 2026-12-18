//! Explicit demand-driven 1 Hz wall-clock state machine (`SecondClock`) so idle and scroll frames
//! never bump `Tracked` at 1 Hz unless a visible region actively reads the second clock.

#![forbid(unsafe_code)]

use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SecondClockState {
    /// No visible 1 Hz reader; `tick::poll` skips `NOW_SECOND` writes so idle frames and scroll
    /// ticks never bump `Tracked` or `global_epoch` once per second.
    #[default]
    Idle,
    /// Actively publishing whole seconds for visible 1 Hz readers.
    Active { sec: i64 },
}

enum SecondClockTransition {
    Noop,
    Publish { sec: i64 },
    SettleIdle,
}

#[inline]
const fn step_second_clock(
    state: SecondClockState,
    observed_sec: Option<i64>,
    sec: i64,
) -> SecondClockTransition {
    match (state, observed_sec) {
        (SecondClockState::Idle, None) => SecondClockTransition::Noop,
        (SecondClockState::Idle, Some(read_sec)) if read_sec == sec => SecondClockTransition::Noop,
        (SecondClockState::Idle, Some(_)) => SecondClockTransition::Publish { sec },
        (SecondClockState::Active { sec: prev }, _) if prev == sec => SecondClockTransition::Noop,
        (SecondClockState::Active { .. }, Some(_)) => SecondClockTransition::Publish { sec },
        (SecondClockState::Active { .. }, None) => SecondClockTransition::SettleIdle,
    }
}

/// Planned transition produced from an untracked read of [`SecondClock`] before calling `get_mut`.
#[derive(Clone, Copy)]
pub struct SecondClockUpdate {
    next: SecondClockState,
    published: bool,
}

impl SecondClockUpdate {
    /// True when applying this update publishes a newly advanced whole second.
    #[inline]
    pub const fn published(self) -> bool {
        self.published
    }
}

/// Per-window demand-driven 1 Hz wall-clock state held inside the desktop `NOW_SECOND` slot.
#[derive(Default)]
pub struct SecondClock {
    state: SecondClockState,
    observed_sec: Cell<Option<i64>>,
}

impl SecondClock {
    /// Returns the floored whole-second epoch ms for a tracked reader and records the observation.
    #[inline]
    pub fn read_second_ms(&self, fallback_sec: impl FnOnce() -> i64) -> i64 {
        let sec = match self.state {
            SecondClockState::Active { sec } => sec,
            SecondClockState::Idle => fallback_sec(),
        };
        self.observed_sec.set(Some(sec));
        sec * 1_000
    }

    /// Computes whether advancing to whole second `sec` requires mutating the slot (returning
    /// `None` on a no-op so callers skip `get_mut` and avoid bumping `Tracked`).
    #[inline]
    pub fn plan_advance(&self, sec: i64) -> Option<SecondClockUpdate> {
        match step_second_clock(self.state, self.observed_sec.get(), sec) {
            SecondClockTransition::Noop => None,
            SecondClockTransition::Publish { sec } => Some(SecondClockUpdate {
                next: SecondClockState::Active { sec },
                published: true,
            }),
            SecondClockTransition::SettleIdle => Some(SecondClockUpdate {
                next: SecondClockState::Idle,
                published: false,
            }),
        }
    }

    /// Applies a planned [`SecondClockUpdate`] and clears the recorded reader observation.
    #[inline]
    pub fn apply(&mut self, update: SecondClockUpdate) {
        self.state = update.next;
        self.observed_sec.set(None);
    }
}
