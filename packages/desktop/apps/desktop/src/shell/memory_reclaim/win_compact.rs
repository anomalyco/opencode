//! Windows `SegmentHeap` compaction gate for all-windows idle.

use rune::time::Instant;
use std::cell::Cell;
use std::time::Duration;

const QUIET: Duration = Duration::from_secs(9); // Rune REST_AFTER (10 s) minus 1 s jitter.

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

pub(super) fn on_event(id: &str, rest: bool) -> bool {
    let tag = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let now = rune::time::now();
    let ev = if rest { Event::Rest { tag, now } } else { Event::Poll { tag, now } };
    GATE.with(|c| { let mut s = c.get(); let run = step(&mut s, ev); c.set(s); run })
}
