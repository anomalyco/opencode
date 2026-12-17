//! Windows `SegmentHeap` compaction gate for all-windows idle.

use rune::time::Instant;
use std::cell::Cell;
use std::time::Duration;

const QUIET: Duration = Duration::from_secs(9); // Rune REST_AFTER (10 s) minus 1 s jitter.
/// Minimum `*s.clock` spacing between `Poll` heartbeats into `GATE` (`0.5 s` is 18x finer than
/// `QUIET`, eliminating per-frame FNV-1a hashing and `QueryPerformanceCounter` syscalls).
const POLL_HEARTBEAT_SECS: f64 = 0.5;

/// Explicit per-window pacing state caching the FNV-1a window tag and throttling `Poll`
/// heartbeats to at most once per `POLL_HEARTBEAT_SECS` of `*s.clock`.
#[derive(Clone, Copy, Default)]
pub(super) enum WindowPace {
    #[default]
    Unprimed,
    Ready {
        tag: u64,
    },
    Throttled {
        tag: u64,
        next_poll: f64,
    },
}

fn hash_id(id: &str) -> u64 {
    id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn next_due(clock: f64) -> Option<f64> {
    clock
        .is_finite()
        .then(|| clock.max(0.0) + POLL_HEARTBEAT_SECS)
        .filter(|v| v.is_finite())
}

#[derive(Clone, Copy)]
enum PaceEvent {
    Poll { clock: f64 },
    Rest,
}

fn step_pace(pace: &mut WindowPace, id: &str, event: PaceEvent) -> Option<u64> {
    let tag = match *pace {
        WindowPace::Unprimed => hash_id(id),
        WindowPace::Ready { tag } | WindowPace::Throttled { tag, .. } => tag,
    };
    match (*pace, event) {
        (WindowPace::Throttled { next_poll, .. }, PaceEvent::Poll { clock })
            if clock.is_finite()
                && clock < next_poll
                && clock + POLL_HEARTBEAT_SECS >= next_poll =>
        {
            None
        }
        (_, PaceEvent::Poll { clock }) => {
            if !id.is_empty() {
                *pace = match next_due(clock) {
                    Some(next_poll) => WindowPace::Throttled { tag, next_poll },
                    None => WindowPace::Ready { tag },
                };
            }
            Some(tag)
        }
        (_, PaceEvent::Rest) => {
            if !id.is_empty() {
                *pace = WindowPace::Ready { tag };
            }
            Some(tag)
        }
    }
}

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Compacted,
    Active { latest: (u64, Instant), prev_other: Option<(u64, Instant)> },
}
#[derive(Clone, Copy)]
enum Event { Poll { tag: u64, now: Instant }, Rest { tag: u64, now: Instant } }

fn step(state: &mut State, event: Event) -> bool {
    match (*state, event) {
        (State::Compacted, Event::Poll { tag, now }) => { *state = State::Active { latest: (tag, now), prev_other: None }; false }
        (State::Active { latest, prev_other }, Event::Poll { tag, now }) => {
            let prev_other = if latest.0 == tag { prev_other } else { Some(latest) };
            *state = State::Active { latest: (tag, now), prev_other };
            false
        }
        (State::Compacted, Event::Rest { .. }) => false,
        (State::Active { latest, prev_other }, Event::Rest { tag, now }) => {
            let other = if latest.0 == tag { prev_other } else { Some(latest) };
            let quiet = other.is_none_or(|(_, at)| now.saturating_duration_since(at) >= QUIET);
            if quiet { *state = State::Compacted; }
            quiet
        }
    }
}

thread_local! { static GATE: Cell<State> = const { Cell::new(State::Compacted) }; }

pub(super) fn on_event(pace: &Cell<WindowPace>, id: &str, clock: f64, rest: bool) -> bool {
    let mut state = pace.get();
    let pace_ev = if rest { PaceEvent::Rest } else { PaceEvent::Poll { clock } };
    let Some(tag) = step_pace(&mut state, id, pace_ev) else {
        return false;
    };
    pace.set(state);
    let now = rune::time::now();
    let ev = if rest { Event::Rest { tag, now } } else { Event::Poll { tag, now } };
    GATE.with(|c| { let mut s = c.get(); let run = step(&mut s, ev); c.set(s); run })
}
