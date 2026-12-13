//! Cadence and trailing wakes for performance sampling.

use super::{PERF_POLL_CADENCE_SECS, WakeEffect};

/// Explicit cadence state machine for [`crate::shell::perf::poll`]: gates shared-feed mutex
/// locks, OS-memory ingest, and `PERF` slot mutations to [`PERF_POLL_CADENCE_SECS`] (`4 Hz`)
/// while leaving `WindowMonitor` frame-end recording, trigger-freeze transitions, ceiling
/// step-ups, and optional 3rd-party live charts immediate.
#[derive(Clone, Copy, Default)]
pub(crate) enum PerfPollClock {
    #[default]
    Unpolled,
    /// Settled on a `4 Hz` (`250 ms`) cadence; no deferral wake armed.
    Polled {
        last_clock: f64,
        last_drawn_seq: u64,
        next_due_clock: f64,
    },
    /// Deferred frame observed new app/draw activity and armed `PERF_POLL_WAKE_KEY` for
    /// `next_due_clock` so a trailing flush still lands if activity stops.
    WakeArmed {
        last_clock: f64,
        next_due_clock: f64,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum PerfPollEvent {
    CheckDefer {
        clock: f64,
        activity_seq: u64,
        frozen: bool,
        app_changed: bool,
        trailing_armed: bool,
    },
    Completed {
        clock: f64,
        activity_seq: u64,
        wake_at: Option<f64>,
    },
    Reset,
}

#[derive(Clone, Copy)]
pub(crate) enum PerfPollEffect {
    Run,
    Defer(WakeEffect),
    Done(WakeEffect),
}

impl PerfPollClock {
    #[inline]
    const fn cancel_if_armed(self) -> WakeEffect {
        match self {
            Self::WakeArmed { .. } => WakeEffect::Cancel,
            Self::Unpolled | Self::Polled { .. } => WakeEffect::None,
        }
    }

    #[inline]
    fn in_window(clock: f64, last_clock: f64, next_due_clock: f64) -> bool {
        clock >= last_clock && clock + 1e-6 < next_due_clock
    }
}

pub(crate) fn step_perf_poll_clock(
    state: &mut PerfPollClock,
    event: PerfPollEvent,
) -> PerfPollEffect {
    match event {
        PerfPollEvent::Reset => {
            let wake = state.cancel_if_armed();
            *state = PerfPollClock::Unpolled;
            PerfPollEffect::Done(wake)
        }
        PerfPollEvent::Completed { clock, activity_seq, wake_at } => {
            let wake = state.cancel_if_armed();
            let base_due = clock + PERF_POLL_CADENCE_SECS;
            let next_due_clock = wake_at.filter(|&w| w > clock + 1e-6 && w < base_due).unwrap_or(base_due);
            *state = PerfPollClock::Polled { last_clock: clock, last_drawn_seq: activity_seq, next_due_clock };
            PerfPollEffect::Done(wake)
        }
        PerfPollEvent::CheckDefer { clock, activity_seq, frozen, app_changed, trailing_armed } => {
            match *state {
                PerfPollClock::Unpolled => PerfPollEffect::Run,
                PerfPollClock::Polled { .. } if frozen => PerfPollEffect::Defer(WakeEffect::None),
                PerfPollClock::WakeArmed { .. } if frozen => {
                    *state = PerfPollClock::Polled { last_clock: clock, last_drawn_seq: activity_seq, next_due_clock: clock };
                    PerfPollEffect::Defer(WakeEffect::Cancel)
                }
                PerfPollClock::Polled { last_clock, last_drawn_seq, next_due_clock } => {
                    if !PerfPollClock::in_window(clock, last_clock, next_due_clock) {
                        return PerfPollEffect::Run;
                    }
                    if !trailing_armed && (app_changed || activity_seq != last_drawn_seq) {
                        *state = PerfPollClock::WakeArmed { last_clock, next_due_clock };
                        PerfPollEffect::Defer(WakeEffect::At(next_due_clock))
                    } else {
                        PerfPollEffect::Defer(WakeEffect::None)
                    }
                }
                PerfPollClock::WakeArmed { last_clock, next_due_clock } => {
                    if !PerfPollClock::in_window(clock, last_clock, next_due_clock) {
                        PerfPollEffect::Run
                    } else {
                        PerfPollEffect::Defer(WakeEffect::None)
                    }
                }
            }
        }
    }
}
