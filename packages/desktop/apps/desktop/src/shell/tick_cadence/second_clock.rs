//! Minute and demand-driven 1 Hz wall-clock slots (`NOW_MINUTE`, `NOW_SECOND`) backed by an
//! explicit [`SecondClockState`] machine so idle and scroll frames never bump `Tracked` at 1 Hz
//! unless a visible region actively reads `App::now_second_ms`.

use std::cell::Cell;

use crate::App;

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

#[derive(Default)]
pub(crate) struct SecondClock {
    state: SecondClockState,
    observed_sec: Cell<Option<i64>>,
}

pub(crate) static NOW_MINUTE: opencode_kernel::Slot<Option<i64>> = opencode_kernel::Slot::new();
pub(crate) static NOW_SECOND: opencode_kernel::Slot<SecondClock> = opencode_kernel::Slot::new();

impl App {
    /// Wall clock floored to the current minute (epoch ms), tracked on `NOW_MINUTE` so relative-age
    /// labels in `"sidebar-contents"` and `"timeline-fade"` rebuild once a minute instead of 60 Hz.
    pub(crate) fn now_minute_ms(&self) -> i64 {
        match *self.kernel.slots.get(&NOW_MINUTE) {
            Some(min) => min * 60_000,
            None => self.now_ms.div_euclid(60_000) * 60_000,
        }
    }

    /// Wall clock floored to the current second (epoch ms), tracked on `NOW_SECOND` for 1 Hz
    /// countdowns and elapsed labels. Reading arms 1 Hz updates until no rendered region reads it;
    /// this read schedules no wakes.
    pub(crate) fn now_second_ms(&self) -> i64 {
        let clock = self.kernel.slots.get(&NOW_SECOND);
        let sec = match clock.state {
            SecondClockState::Active { sec } => sec,
            SecondClockState::Idle => self.now_ms.div_euclid(1_000),
        };
        clock.observed_sec.set(Some(sec));
        sec * 1_000
    }
}

/// Advances `NOW_MINUTE` independently and bumps `NOW_SECOND` only when a visible region has
/// subscribed to 1 Hz updates. Returns `true` when `NOW_SECOND` published a new second.
pub(crate) fn advance_clocks(s: &mut App, now_ms: i64) -> bool {
    let sec = now_ms.div_euclid(1_000);
    let min = sec.div_euclid(60);
    if *s.kernel.slots.untracked(&NOW_MINUTE) != Some(min) {
        *s.kernel.slots.get_mut(&NOW_MINUTE) = Some(min);
    }
    let next_sec = match {
        let clock = s.kernel.slots.untracked(&NOW_SECOND);
        step_second_clock(clock.state, clock.observed_sec.get(), sec)
    } {
        SecondClockTransition::Noop => None,
        SecondClockTransition::Publish { sec } => Some((SecondClockState::Active { sec }, true)),
        SecondClockTransition::SettleIdle => Some((SecondClockState::Idle, false)),
    };
    if let Some((state, published)) = next_sec {
        let slot = s.kernel.slots.get_mut(&NOW_SECOND);
        slot.state = state;
        slot.observed_sec.set(None);
        published
    } else {
        false
    }
}