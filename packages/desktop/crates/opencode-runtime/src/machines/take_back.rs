//! One Stop owns one prompt. The host validates that owner just before deletion and
//! again on success. Losing ownership in flight leaves only the right to save history.

use rune::machine::{Attempt, Effects};

pub struct Owner {
    pub server: String,
    pub session: String,
    pub message: String,
    /// Expected tail after session.revert.committed removes the prompt.
    pub previous: Option<String>,
    pub revision: u64,
    pub attempt: Attempt,
}

pub enum State<D> {
    Armed,
    Interrupted,
    Ended,
    Checking,
    Committing(D),
    HistoryOnly(D),
    Idle,
}

pub struct TakeBack<D> {
    pub owner: Owner,
    pub state: State<D>,
}

pub enum Event<D> {
    Acknowledged { interrupted: bool },
    RunEnded,
    Validated(D),
    Settled { ok: bool, owned: bool },
    Forgotten,
}

pub enum Effect<D> {
    Check,
    Commit,
    Restore(D),
    Remember(D),
}

impl<D> TakeBack<D> {
    pub fn step(&mut self, event: Event<D>) -> Effects<Effect<D>> {
        use State::*;
        let state = std::mem::replace(&mut self.state, Idle);
        let (next, effects) = match (state, event) {
            (Armed, Event::Acknowledged { interrupted: true }) => (Interrupted, Effects::none()),
            (Armed, Event::RunEnded) => (Ended, Effects::none()),
            (Interrupted, Event::RunEnded) | (Ended, Event::Acknowledged { interrupted: true }) => {
                (Checking, Effects::one(Effect::Check))
            }
            (Checking, Event::Validated(draft)) => (Committing(draft), Effects::one(Effect::Commit)),
            (Committing(draft), Event::Forgotten) => (HistoryOnly(draft), Effects::none()),
            (Committing(draft), Event::Settled { ok: true, owned: true }) => (Idle, Effects::one(Effect::Restore(draft))),
            (Committing(draft) | HistoryOnly(draft), Event::Settled { ok: true, .. }) => (Idle, Effects::one(Effect::Remember(draft))),
            (Committing(_) | HistoryOnly(_), Event::Settled { ok: false, .. }) => (Idle, Effects::none()),
            (Armed | Interrupted | Ended | Checking, Event::Forgotten | Event::Acknowledged { interrupted: false }) => (Idle, Effects::none()),
            (state, _) => (state, Effects::none()),
        };
        self.state = next;
        effects
    }
}
