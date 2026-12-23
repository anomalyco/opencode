//! The index's life as an explicit state machine: `State::step` takes an [`Event`] and returns the
//! [`Effect`] the caller runs.

use rune::time::Instant;

use super::built::Built;
use super::{IDLE, IDLE_POLL, SETTLE, Version};

/// The index's life: none yet (or freed); a build out on the worker (answering from the last one
/// meanwhile); built; or built and waiting out `SETTLE` before the next build. `used`: when a
/// surface last asked it something, by the wall clock (a window rests 10 s after its last frame,
/// while the app clock stands still).
#[derive(Default)]
pub(super) enum State {
    #[default]
    Empty,
    Building { shown: Option<Built>, used: Instant },
    Ready { built: Built, at: f64, used: Instant },
    Settling { built: Built, due: f64, used: Instant },
}

/// How strongly the polling window needs the shared session index.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Demand {
    /// No search surface is open in this window.
    Closed,
    /// A search surface is open, below `EAGER` roots (keep warm; do not schedule a worker build).
    Open,
    /// An empty-query palette just opened on this frame with at least `EAGER` roots; keep any
    /// existing index warm, skip snapshotting all roots on Frame 0, and wake once it can run.
    DeferOpen,
    /// A search surface is open after frame 1 with at least `EAGER` roots (build/refresh eagerly).
    Eager,
}

pub(super) enum Event {
    /// A poll: the sessions' version now and this window's [`Demand`].
    Poll { version: Version, now: f64, wall: Instant, demand: Demand },
    Landed { built: Built, now: f64 },
    /// A small list's query built it in place.
    BuiltHere { built: Built, now: f64, wall: Instant },
    /// A surface asked it something.
    Asked { wall: Instant },
    /// The window rests; `open` is whether a search surface is currently open in this window.
    Rest { wall: Instant, open: bool },
}

pub(super) enum Effect {
    Build,
    WakeAt(f64),
    /// Defer an eager snapshot past the palette's opening frame and wake on the next tick.
    WakeNext,
    /// The index went: cancel any in-flight build, clear cached answers, and drop the old index.
    Cancel(Option<Box<Built>>),
    /// Drop a replaced index outside the state transition.
    Retire(Box<Built>),
}

impl State {
    pub(super) fn built(&self) -> Option<&Built> {
        match self {
            State::Empty => None,
            State::Building { shown, .. } => shown.as_ref(),
            State::Ready { built, .. } | State::Settling { built, .. } => Some(built),
        }
    }

    pub(super) fn into_built(self) -> Option<Box<Built>> {
        match self {
            State::Empty => None,
            State::Building { shown, .. } => shown.map(Box::new),
            State::Ready { built, .. } | State::Settling { built, .. } => Some(Box::new(built)),
        }
    }

    pub(super) fn step(&mut self, event: Event) -> Option<Effect> {
        match (std::mem::take(self), event) {
            (State::Empty, Event::Poll { demand: Demand::Eager, wall, .. }) => {
                *self = State::Building { shown: None, used: wall };
                Some(Effect::Build)
            }
            (State::Ready { built, at, .. }, Event::Poll { version, now, wall, demand: Demand::Eager }) if built.version != version => {
                if now >= at + SETTLE {
                    *self = State::Building { shown: Some(built), used: wall };
                    Some(Effect::Build)
                } else {
                    let due = at + SETTLE;
                    *self = State::Settling { built, due, used: wall };
                    Some(Effect::WakeAt(due))
                }
            }
            (State::Settling { built, due, .. }, Event::Poll { now, wall, demand: Demand::Eager, .. }) if now >= due => {
                *self = State::Building { shown: Some(built), used: wall };
                Some(Effect::Build)
            }
            (State::Empty, Event::Poll { demand: Demand::DeferOpen, .. }) => Some(Effect::WakeNext),
            (State::Ready { built, at, .. }, Event::Poll { version, now, wall, demand: Demand::DeferOpen }) if built.version != version => {
                let due = at + SETTLE;
                if now >= due {
                    *self = State::Ready { built, at, used: wall };
                    Some(Effect::WakeNext)
                } else {
                    *self = State::Settling { built, due, used: wall };
                    Some(Effect::WakeAt(due))
                }
            }
            (State::Settling { built, due, .. }, Event::Poll { now, wall, demand: Demand::DeferOpen, .. }) => {
                *self = State::Settling { built, due, used: wall };
                Some(if now >= due { Effect::WakeNext } else { Effect::WakeAt(due) })
            }
            (mut state, Event::Poll { wall, demand: Demand::Open | Demand::DeferOpen | Demand::Eager, .. }) => {
                if let State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. } = &mut state {
                    *used = wall;
                }
                *self = state;
                None
            }
            (old @ (State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. }), Event::Poll { wall, demand: Demand::Closed, .. })
                if wall.duration_since(used) >= IDLE_POLL =>
            {
                Some(Effect::Cancel(old.into_built()))
            }
            (State::Building { shown, used }, Event::Landed { built, now }) => {
                *self = State::Ready { built, at: now, used };
                shown.map(|b| Effect::Retire(Box::new(b)))
            }
            (old, Event::BuiltHere { built, now, wall }) => {
                let used = match &old {
                    State::Empty => wall,
                    State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. } => *used,
                };
                *self = State::Ready { built, at: now, used };
                old.into_built().map(Effect::Retire)
            }
            (mut state, Event::Asked { wall }) => {
                if let State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. } = &mut state {
                    *used = wall;
                }
                *self = state;
                None
            }
            (old @ (State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. }), Event::Rest { wall, open: false })
                if wall.duration_since(used) >= IDLE =>
            {
                Some(Effect::Cancel(old.into_built()))
            }
            (state, _) => {
                *self = state;
                None
            }
        }
    }
}
