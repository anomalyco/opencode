//! One surface's full-text state machine: [`State::step`] over typed queries and landed answers.

use std::sync::Arc;

use super::{MIN_CHARS, Row, Shown};

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Coverage {
    Partial,
    Complete,
}

/// One surface's full text: nothing asked (no query, or under [`MIN_CHARS`]); a question out,
/// showing what the last one found meanwhile; answered; or off (the profile has no tables).
#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Asking { query: String, shown: Last },
    Answered { query: String, rows: Arc<[Row]>, coverage: Coverage },
    Off { query: String },
}

/// What the last answer was, shown while the next question is out so a key doesn't blink.
#[derive(Default)]
pub(super) enum Last {
    #[default]
    Nothing,
    Rows(Arc<[Row]>, Coverage),
    Off,
}

pub(super) enum Event {
    Typed(String),
    /// An answer for `query`: its rows ranked, or the reason there are none.
    Landed { query: String, rows: Result<(Coverage, Vec<Row>), String> },
}

pub(super) enum Effect {
    Ask(String),
    Cancel,
}

fn too_short(q: &str) -> bool {
    q.len() < MIN_CHARS || q.chars().take(MIN_CHARS).count() < MIN_CHARS
}

impl State {
    fn query(&self) -> &str {
        match self {
            State::Idle => "",
            State::Asking { query, .. } | State::Answered { query, .. } | State::Off { query } => query,
        }
    }

    /// Returns `true` iff `step(Event::Typed(q))` would change state or return an effect.
    pub(super) fn needs_typed(&self, q: &str) -> bool {
        if q == self.query() {
            return false;
        }
        !(matches!(self, State::Idle) && too_short(q))
    }

    pub(super) fn step(&mut self, event: Event) -> Option<Effect> {
        match (std::mem::take(self), event) {
            (state, Event::Typed(q)) if q == state.query() => {
                *self = state;
                None
            }
            // Too short to ask: a question out is cancelled once, and an idle surface stays idle
            // (no effect, so the poll asks for no frame).
            (state, Event::Typed(q)) if too_short(&q) => {
                (!matches!(state, State::Idle)).then_some(Effect::Cancel)
            }
            (state, Event::Typed(q)) => {
                let shown = match state {
                    State::Idle => Last::Nothing,
                    State::Asking { shown, .. } => shown,
                    State::Answered { rows, coverage, .. } => Last::Rows(rows, coverage),
                    State::Off { .. } => Last::Off,
                };
                *self = State::Asking { query: q.clone(), shown };
                Some(Effect::Ask(q))
            }
            (State::Asking { query, .. } | State::Answered { query, coverage: Coverage::Partial, .. }, Event::Landed { query: answered, rows: Ok((coverage, rows)) }) if answered == query => {
                *self = State::Answered { query, rows: Arc::from(rows), coverage };
                None
            }
            (State::Answered { query, coverage: Coverage::Partial, .. }, Event::Landed { query: answered, rows: Err(_) }) if answered == query => {
                *self = State::Off { query };
                None
            }
            (State::Asking { query, shown }, Event::Landed { query: answered, rows: Err(why) }) if answered == query => {
                // Said once, when it turns off, not on every question.
                if !matches!(shown, Last::Off) {
                    opencode_kernel::diag_eprintln!("opencode-rune: message text isn't searched: {why}");
                }
                *self = State::Off { query };
                None
            }
            (state, Event::Landed { .. }) => {
                *self = state;
                None
            }
        }
    }

    pub(super) fn shown(&self) -> Shown {
        match self {
            State::Idle => Shown::Nothing,
            State::Asking { shown: Last::Nothing, .. } => Shown::Nothing,
            State::Asking { shown: Last::Rows(rows, _), .. } | State::Answered { rows, .. } => Shown::Rows(rows.clone()),
            State::Asking { shown: Last::Off, .. } | State::Off { .. } => Shown::Off,
        }
    }
}
