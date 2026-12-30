//! One fork at a time, after Desktop's `session/fork-machine.ts` (`opencode#67731`): a fork from
//! the `/fork` picker (`Dialog`) keeps the picker open and still until the forked session opens,
//! then closes it; one from the timeline's "Fork from here" (`Inline`) can fork again once it
//! opens. Each fork has its attempt and a 10 minute bound; moving to another session cancels it.
//!
//! Desktop gave up after 30 s (`FORK_TIMEOUT_MS`), but the server still commits a fork its client
//! stopped waiting for: a long session's fork was reported as failed, and a retry made another.

use rune::machine::{Attempt, Effects, Seq};

use crate::draft::SavedDraft;

/// Only for a server that never answers. Matches `FORK_TIMEOUT` in `opencode-kit`'s `session_ops`.
pub const TIMEOUT_SECS: f64 = 600.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Dialog,
    Inline,
}

/// What a fork keeps: the whole history, or the history strictly before one of its prompts
/// (`SessionForkTarget`, `packages/app/src/session/fork-machine.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Full,
    Before(String),
}

/// Borrowed view of [`Target`] for inspecting a pending fork without cloning the message ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetRef<'a> {
    Full,
    Before(&'a str),
}

/// A fork's target with what its composer gets back: nothing for the whole history, the prompt
/// for a prompt's fork (`SessionForkBoundary`).
#[derive(Clone, Debug, PartialEq)]
pub enum Boundary<D = SavedDraft> {
    Full,
    Before { message: String, draft: D },
}

impl<D> Boundary<D> {
    pub fn target(&self) -> Target {
        match self {
            Boundary::Full => Target::Full,
            Boundary::Before { message, .. } => Target::Before(message.clone()),
        }
    }

    pub fn target_ref(&self) -> TargetRef<'_> {
        match self {
            Boundary::Full => TargetRef::Full,
            Boundary::Before { message, .. } => TargetRef::Before(message.as_str()),
        }
    }

    pub fn before_message(&self) -> Option<&str> {
        match self {
            Boundary::Full => None,
            Boundary::Before { message, .. } => Some(message.as_str()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State<D = SavedDraft> {
    #[default]
    Idle,
    Forking { attempt: Attempt, surface: Surface, session: String, boundary: Boundary<D>, due: f64 },
}

#[derive(Clone, Debug)]
pub struct Fork<D = SavedDraft> {
    pub state: State<D>,
    seq: Seq,
}

impl<D> Default for Fork<D> {
    fn default() -> Self {
        Self { state: State::Idle, seq: Seq::default() }
    }
}

pub enum Event<D = SavedDraft> {
    Requested { surface: Surface, session: String, boundary: Boundary<D>, now: f64 },
    Succeeded { attempt: Attempt, forked: String },
    Failed { attempt: Attempt, why: String },
    Due { now: f64 },
    /// The route moved to another session, or the picker closed.
    Left,
}

#[derive(Debug, PartialEq)]
pub enum Effect<D = SavedDraft> {
    /// Start `POST /api/session/:id/fork`; `before: None` copies the full history.
    Start { attempt: Attempt, session: String, before: Option<String> },
    /// Open the forked session, restoring `draft` when forked before a prompt (empty for full fork).
    Open { forked: String, draft: Option<D> },
    CloseDialog,
    Fail { why: String },
}

impl<D> Fork<D> {
    /// The target being forked from, which the picker shows as pending.
    pub fn pending(&self) -> Option<Target> {
        match &self.state {
            State::Forking { boundary, .. } => Some(boundary.target()),
            State::Idle => None,
        }
    }

    /// Borrowed view of the target being forked from, without cloning the message ID.
    pub fn pending_ref(&self) -> Option<TargetRef<'_>> {
        match &self.state {
            State::Forking { boundary, .. } => Some(boundary.target_ref()),
            State::Idle => None,
        }
    }

    /// Whether a fork is currently in flight, without cloning its target.
    pub fn is_pending(&self) -> bool {
        matches!(self.state, State::Forking { .. })
    }
}

impl<D: Clone> Fork<D> {
    pub fn step(&mut self, event: Event<D>) -> Effects<Effect<D>> {
        match (&self.state, event) {
            (State::Idle, Event::Requested { surface, session, boundary, now }) => {
                let attempt = self.seq.next();
                let before = boundary.before_message().map(str::to_owned);
                self.state = State::Forking {
                    attempt,
                    surface,
                    session: session.clone(),
                    boundary,
                    due: now + TIMEOUT_SECS,
                };
                Effects::one(Effect::Start { attempt, session, before })
            }
            (State::Forking { attempt, surface, boundary, .. }, Event::Succeeded { attempt: a, forked }) if *attempt == a => {
                let surface = *surface;
                let draft = match boundary {
                    Boundary::Full => None,
                    Boundary::Before { draft, .. } => Some(draft.clone()),
                };
                self.state = State::Idle;
                let open = Effect::Open { forked, draft };
                if surface == Surface::Dialog { Effects::two(open, Effect::CloseDialog) } else { Effects::one(open) }
            }
            (State::Forking { attempt, .. }, Event::Failed { attempt: a, why }) if *attempt == a => {
                self.state = State::Idle;
                Effects::one(Effect::Fail { why })
            }
            (State::Forking { due, .. }, Event::Due { now }) if now + 1e-9 >= *due => {
                self.state = State::Idle;
                Effects::one(Effect::Fail { why: String::new() })
            }
            (State::Forking { .. }, Event::Left) => {
                self.state = State::Idle;
                Effects::none()
            }
            _ => Effects::none(),
        }
    }
}
