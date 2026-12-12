//! Recovering a session whose folder is gone: OpenCode Desktop's
//! `packages/app/src/session/composer/location-missing-machine.ts`. `Picking`: the directory
//! picker is open. `Moving`: the move request runs. `Moved`: the server moved the session and the
//! card waits for the session's new folder to take it away. `restore_focus`: a cancelled or failed
//! move returns focus to the button that started it once any dialog over it closes.
//!
//! Beyond Desktop, whose move can spin with nothing to say for as long as its requests take:
//! - `Creating` is its own step (a new worktree, before the move).
//! - Each running step has a deadline a little past its request's own limit, so a reply that
//!   never lands (a worker that died, a channel dropped with its server) can't leave it spinning.

use rune::machine::{Attempt, Effects, Seq};

/// `LOCATION_MOVE_SETTLE_TIMEOUT_MS`: a move the server accepted waits this long for the
/// session's new folder to take the card away.
pub const MOVE_SETTLE_TIMEOUT: f64 = 5.0;
/// The move request's own limit. Desktop's `WORKSPACE_MOVE_TIMEOUT_MS` is 30 s, but a destination
/// that has to start first (its providers, then MCP servers connecting per folder) took 45 s on a
/// real move, and 30 s would have called that a failure while the server went on to finish it.
pub const MOVE_TIMEOUT: f64 = 120.0;
/// `worktree.create`'s limit: the server runs the project's setup script before it answers.
pub const CREATE_TIMEOUT: f64 = 600.0;
/// How long past its request's own limit a step waits for the reply before calling it lost.
const GRACE: f64 = 15.0;

/// `LocationMissingSource`: which button the running move came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Worktree,
    Directory,
    /// Move to the project's own checkout.
    Root,
}

/// Why the last move didn't happen.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The server's (or the transport's) own words.
    Said(String),
    /// No reply came by the step's deadline.
    NoReply,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle { restore_focus: Option<Source> },
    Picking { attempt: Attempt },
    /// A new worktree is being made from the project's checkout; the move follows.
    Creating { attempt: Attempt, due: f64 },
    Moving { attempt: Attempt, source: Source, due: f64 },
    Moved { attempt: Attempt, source: Source, due: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub state: State,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    ChooseRequested,
    PickerSettled { attempt: Attempt, directory: Option<String>, dialog_open: bool, now: f64 },
    /// A row of the worktree dialog. Without `directory`, the move first creates a worktree
    /// from the project's checkout.
    MoveWorktree { directory: Option<String>, now: f64 },
    /// Move to the project's own checkout, whose folder the card had when it drew the button.
    MoveRoot { directory: String, now: f64 },
    /// The new worktree exists at `directory`; the move into it starts.
    WorktreeMade { attempt: Attempt, directory: String, now: f64 },
    MoveSucceeded { attempt: Attempt, now: f64 },
    MoveFailed { attempt: Attempt, failure: Failure, dialog_open: bool },
    /// `dialog.changed`: whether a dialog is open over the card.
    DialogChanged { open: bool },
    /// The clock: a step's deadline, or the moved session's folder not arriving
    /// (`move.settle-timed-out`).
    Tick { now: f64, dialog_open: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    PickerOpen { attempt: Attempt },
    CreateWorktree { attempt: Attempt },
    MoveRun { attempt: Attempt, directory: String },
    WakeAt(f64),
    Focus(Source),
    ToastMoveFailed { failure: Failure },
}

/// `createLocationMissingState`.
impl Default for Card {
    fn default() -> Card {
        Card { state: State::Idle { restore_focus: None } }
    }
}

impl Card {
    /// One move at a time: the desktop's native picker leaves the window usable while it is open.
    pub fn disabled(&self) -> bool {
        !matches!(self.state, State::Idle { .. })
    }

    /// The button that shows the running move.
    pub fn pending(&self) -> Option<Source> {
        match self.state {
            State::Creating { .. } => Some(Source::Worktree),
            State::Moving { source, .. } | State::Moved { source, .. } => Some(source),
            _ => None,
        }
    }

    /// Whether a move step is in flight.
    pub fn running(&self) -> bool {
        matches!(self.state, State::Creating { .. } | State::Moving { .. } | State::Moved { .. })
    }

    /// Whether a timer has run out at `now` (the poll then feeds it the clock).
    pub fn due(&self, now: f64) -> bool {
        match self.state {
            State::Creating { due, .. } | State::Moving { due, .. } | State::Moved { due, .. } => now >= due,
            _ => false,
        }
    }
}

/// `transitionLocationMissing`. `issued` belongs to the window, so unmounting or switching sessions
/// never reuses an attempt token.
pub fn step(card: &mut Card, issued: &mut Seq, event: Event) -> Effects<Effect> {
    let ready = matches!(card.state, State::Idle { .. });
    match (&card.state, event) {
        (_, Event::ChooseRequested) if ready => {
            let attempt = issued.next();
            card.state = State::Picking { attempt };
            Effects::one(Effect::PickerOpen { attempt })
        }
        (State::Picking { attempt }, Event::PickerSettled { attempt: of, directory, dialog_open, now }) if *attempt == of => match directory {
            Some(directory) => run(card, issued, Source::Directory, directory, now),
            None => cancelled(card, Source::Directory, dialog_open),
        },
        (_, Event::MoveWorktree { directory: Some(directory), now }) if ready => run(card, issued, Source::Worktree, directory, now),
        (_, Event::MoveRoot { directory, now }) if ready => run(card, issued, Source::Root, directory, now),
        (_, Event::MoveWorktree { directory: None, now }) if ready => {
            let attempt = issued.next();
            let due = now + CREATE_TIMEOUT + GRACE;
            card.state = State::Creating { attempt, due };
            Effects::two(Effect::CreateWorktree { attempt }, Effect::WakeAt(due))
        }
        (State::Creating { attempt, .. }, Event::WorktreeMade { attempt: of, directory, now }) if *attempt == of => {
            let (attempt, due) = (*attempt, now + MOVE_TIMEOUT + GRACE);
            card.state = State::Moving { attempt, source: Source::Worktree, due };
            Effects::two(Effect::MoveRun { attempt, directory }, Effect::WakeAt(due))
        }
        (State::Moving { attempt, source, .. }, Event::MoveSucceeded { attempt: of, now }) if *attempt == of => {
            let due = now + MOVE_SETTLE_TIMEOUT;
            card.state = State::Moved { attempt: *attempt, source: *source, due };
            Effects::one(Effect::WakeAt(due))
        }
        (State::Creating { attempt, .. }, Event::MoveFailed { attempt: of, failure, dialog_open }) if *attempt == of => {
            failed(card, Source::Worktree, failure, dialog_open)
        }
        (State::Moving { attempt, source, .. }, Event::MoveFailed { attempt: of, failure, dialog_open }) if *attempt == of => {
            failed(card, *source, failure, dialog_open)
        }
        (State::Creating { due, .. }, Event::Tick { now, dialog_open }) if now >= *due => {
            failed(card, Source::Worktree, Failure::NoReply, dialog_open)
        }
        (State::Moving { source, due, .. }, Event::Tick { now, dialog_open }) if now >= *due => {
            failed(card, *source, Failure::NoReply, dialog_open)
        }
        (State::Moved { due, .. }, Event::Tick { now, .. }) if now >= *due => {
            card.state = State::Idle { restore_focus: None };
            Effects::none()
        }
        (State::Idle { restore_focus: Some(source) }, Event::DialogChanged { open: false }) => {
            let source = *source;
            card.state = State::Idle { restore_focus: None };
            Effects::one(Effect::Focus(source))
        }
        _ => Effects::none(),
    }
}

fn run(card: &mut Card, issued: &mut Seq, source: Source, directory: String, now: f64) -> Effects<Effect> {
    let attempt = issued.next();
    let due = now + MOVE_TIMEOUT + GRACE;
    card.state = State::Moving { attempt, source, due };
    Effects::two(Effect::MoveRun { attempt, directory }, Effect::WakeAt(due))
}

fn failed(card: &mut Card, source: Source, failure: Failure, dialog_open: bool) -> Effects<Effect> {
    card.state = State::Idle { restore_focus: dialog_open.then_some(source) };
    let mut effects = Effects::one(Effect::ToastMoveFailed { failure });
    if !dialog_open {
        effects.extend(Effects::one(Effect::Focus(source)));
    }
    effects
}

/// Focus returns to the originating button now, or once the dialog over it closes.
fn cancelled(card: &mut Card, source: Source, dialog_open: bool) -> Effects<Effect> {
    card.state = State::Idle { restore_focus: dialog_open.then_some(source) };
    if dialog_open { Effects::none() } else { Effects::one(Effect::Focus(source)) }
}
