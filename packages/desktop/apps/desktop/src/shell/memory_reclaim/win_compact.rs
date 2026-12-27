//! Windows TLS wrapper over `opencode_runtime::machines::memory_reclaim::win_compact`.

use std::cell::Cell;

pub(super) use opencode_runtime::machines::memory_reclaim::win_compact::WindowPace;
use opencode_runtime::machines::memory_reclaim::win_compact::{
    Event, PaceEvent, State, step, step_pace,
};

thread_local! {
    static GATE: Cell<State> = const { Cell::new(State::Compacted) };
}

pub(super) fn on_event(pace: &Cell<WindowPace>, id: &str, clock: f64, rest: bool) -> bool {
    let mut state = pace.get();
    let pace_ev = if rest {
        PaceEvent::Rest
    } else {
        PaceEvent::Poll { clock }
    };
    let Some(tag) = step_pace(&mut state, id, pace_ev) else {
        return false;
    };
    pace.set(state);
    let now = rune::time::now();
    let ev = if rest {
        Event::Rest { tag, now }
    } else {
        Event::Poll { tag, now }
    };
    GATE.with(|c| {
        let mut s = c.get();
        let run = step(&mut s, ev);
        c.set(s);
        run
    })
}
