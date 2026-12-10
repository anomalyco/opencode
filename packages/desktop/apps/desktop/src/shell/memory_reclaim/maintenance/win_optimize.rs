//! Process-wide (UI-thread) explicit state machine pacing off-UI Windows `HeapOptimizeResources`
//! passes (without `HeapCompact`) under one shared cooldown across all open windows and both
//! active and maintenance sweeps.

use std::cell::Cell;
use std::time::Duration;

use rune::time::Instant;

/// Initial delay after the first active 30 s sweep (55 s -> fires cleanly on the ~90 s sweep).
const FIRST_DELAY: Duration = Duration::from_secs(55);
/// Shared cooldown between active and maintenance `HeapOptimizeResources` passes (85 s).
const COOLDOWN: Duration = Duration::from_secs(85);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Idle,
    Armed { due: Instant },
    Deferred,
}

#[derive(Clone, Copy, Debug)]
enum Event {
    ActiveSweep { now: Instant, input_waiting: bool },
    Maintenance { now: Instant, input_waiting: bool },
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptimizeEffect {
    None,
    Optimize,
}

fn step(state: &mut State, event: Event) -> OptimizeEffect {
    match (*state, event) {
        (_, Event::FullRest) => {
            *state = State::Idle;
            OptimizeEffect::None
        }
        (State::Idle, Event::ActiveSweep { now, .. }) => {
            *state = State::Armed { due: now + FIRST_DELAY };
            OptimizeEffect::None
        }
        (State::Idle, Event::Maintenance { input_waiting: true, .. }) => {
            *state = State::Deferred;
            OptimizeEffect::None
        }
        (State::Idle, Event::Maintenance { now, input_waiting: false })
        | (
            State::Deferred,
            Event::ActiveSweep { now, input_waiting: false }
            | Event::Maintenance { now, input_waiting: false },
        ) => {
            *state = State::Armed { due: now + COOLDOWN };
            OptimizeEffect::Optimize
        }
        (
            State::Armed { due },
            Event::ActiveSweep { now, input_waiting }
            | Event::Maintenance { now, input_waiting },
        ) if now >= due => {
            if input_waiting {
                *state = State::Deferred;
                OptimizeEffect::None
            } else {
                *state = State::Armed { due: now + COOLDOWN };
                OptimizeEffect::Optimize
            }
        }
        _ => OptimizeEffect::None,
    }
}

thread_local! {
    static GATE: Cell<State> = const { Cell::new(State::Idle) };
}

fn step_gate(ev: Event) -> OptimizeEffect {
    GATE.with(|c| { let mut s = c.get(); let eff = step(&mut s, ev); c.set(s); eff })
}

pub(super) fn on_sweep(maintenance: bool, input_waiting: bool) {
    let now = rune::time::now();
    let ev = if maintenance {
        Event::Maintenance { now, input_waiting }
    } else {
        Event::ActiveSweep { now, input_waiting }
    };
    if step_gate(ev) == OptimizeEffect::Optimize {
        crate::optimize_windows_heaps_bg();
    }
}

pub(super) fn on_full_rest() {
    let _ = step_gate(Event::FullRest);
}
