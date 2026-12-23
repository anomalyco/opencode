//! Whether the open session's folder exists, as its server says: OpenCode Desktop's
//! `packages/app/src/workspaces/location-machine.ts`. The app never looks at the disk itself (a
//! remote server's folders aren't this computer's, and a dead network drive would hold the
//! look): it asks `GET /api/location?location[directory]=…` on a worker thread
//! (`App::job`), and only the server's typed `LocationNotFoundError` says the folder is gone. Any
//! other failure is tried again twice and then leaves the composer as it was.
//!
//! The folder is asked about when the session's page shows and each time the server's stream
//! comes back; there is no timer and no file watch, as in Desktop.
//!
//! Like the provider in `packages/app/src/workspaces/location.tsx`, a missing result lives
//! only for the mounted session. A reconnect keeps it visible while checking again.

use rune::machine::{Attempt, Effects, Seq};

/// `LOCATION_SYNC_RETRIES`.
pub const RETRIES: u8 = 2;
/// `LOCATION_SYNC_RETRY_DELAY`, doubled each retry.
pub const RETRY_DELAY: f64 = 0.5;
/// `LOCATION_SYNC_TIMEOUT`.
pub const TIMEOUT: f64 = 30.0;

/// Whether the checked folder belongs to a persisted session or an unsent draft tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Session,
    Draft,
}

/// Retry availability while the card is shown for a missing folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryState {
    /// Connected and ready to re-check on user request.
    Ready,
    /// A re-check (or its transient backoff) is already in progress.
    Checking,
    /// Cannot re-check right now (server offline, or not in a missing state).
    Unavailable,
}

/// The session or draft page and the folder it is checking on its server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub kind: Kind,
    pub id: String,
    pub server: String,
    pub directory: String,
}

impl Location {
    pub fn matches(&self, kind: Kind, id: &str, server: &str, directory: &str) -> bool {
        self.kind == kind && self.id == id && self.server == server && self.directory == directory
    }
}

/// `LocationSyncState`. `missing` on an attempt: the folder was missing before, so the card
/// stays while the server is asked again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Offline { missing: bool },
    Syncing { attempt: Attempt, retries: u8, missing: bool, deadline: f64 },
    WaitingRetry { retries: u8, missing: bool, due: f64 },
    Synced,
    Missing,
    Failed,
}

/// The open session's folder and where asking about it stands.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub location: Location,
    pub state: State,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The page's server stream changed.
    Connection { connected: bool, now: f64 },
    /// The server validated a move to this exact location, even if its path didn't change.
    Moved,
    /// Explicit user retry (for example clicking "Try again" after restoring a missing folder).
    Retry { now: f64 },
    /// The server resolved the folder, so it exists (`info.resolved`, `sync.succeeded`).
    Found { attempt: Attempt },
    /// The server's `LocationNotFoundError` (`sync.missing`).
    Missing { attempt: Attempt },
    /// Any other failure (`sync.failed`).
    Failed { attempt: Attempt, now: f64 },
    /// The clock: an attempt's timeout (`sync.timed-out`) or a retry coming due (`retry.due`).
    Tick { now: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Ask the server about `location`; the answer carries `attempt`.
    Ask { attempt: Attempt, location: Location },
    WakeAt(f64),
}

impl Check {
    pub fn new(location: Location) -> Check {
        Check { location, state: State::Offline { missing: false } }
    }

    pub fn connected(&self) -> bool {
        !matches!(self.state, State::Offline { .. })
    }

    pub fn missing(&self) -> bool {
        matches!(
            self.state,
            State::Missing | State::Offline { missing: true } | State::Syncing { missing: true, .. } | State::WaitingRetry { missing: true, .. }
        )
    }

    pub fn retry_state(&self) -> RetryState {
        match self.state {
            State::Missing => RetryState::Ready,
            State::Syncing { missing: true, .. } | State::WaitingRetry { missing: true, .. } => RetryState::Checking,
            _ => RetryState::Unavailable,
        }
    }

    /// Whether a timer has run out at `now` (the poll then feeds it the clock).
    pub fn due(&self, now: f64) -> bool {
        match self.state {
            State::Syncing { deadline: at, .. } | State::WaitingRetry { due: at, .. } => now >= at,
            _ => false,
        }
    }
}

/// `transitionLocationSync`.
pub fn step(sync: &mut Check, issued: &mut Seq, event: Event) -> Effects<Effect> {
    match (sync.state, event) {
        (State::Offline { missing }, Event::Connection { connected: true, now }) => ask(sync, issued, 0, missing, now),
        (_, Event::Connection { connected: false, .. }) => {
            sync.state = State::Offline { missing: sync.missing() };
            Effects::none()
        }
        (_, Event::Moved) => {
            // A late not-found response from before the move no longer owns this check.
            sync.state = State::Synced;
            Effects::none()
        }
        (State::Missing, Event::Retry { now }) => ask(sync, issued, 0, true, now),
        (State::Syncing { attempt, .. }, Event::Found { attempt: of }) if attempt == of => {
            sync.state = State::Synced;
            Effects::none()
        }
        // A typed not-found answer waits for a move, a new page or a reconnect.
        (State::Syncing { attempt, .. }, Event::Missing { attempt: of }) if attempt == of => {
            sync.state = State::Missing;
            Effects::none()
        }
        // Generic failures and timeouts do not prove the folder is missing.
        (State::Syncing { attempt, retries, missing, .. }, Event::Failed { attempt: of, now }) if attempt == of => retry(sync, retries, missing, now),
        (State::Syncing { retries, missing, deadline, .. }, Event::Tick { now }) if now >= deadline => retry(sync, retries, missing, now),
        (State::WaitingRetry { retries, missing, due }, Event::Tick { now }) if now >= due => ask(sync, issued, retries, missing, now),
        _ => Effects::none(),
    }
}

fn ask(sync: &mut Check, issued: &mut Seq, retries: u8, missing: bool, now: f64) -> Effects<Effect> {
    let attempt = issued.next();
    sync.state = State::Syncing { attempt, retries, missing, deadline: now + TIMEOUT };
    Effects::two(Effect::Ask { attempt, location: sync.location.clone() }, Effect::WakeAt(now + TIMEOUT))
}

fn retry(sync: &mut Check, retries: u8, missing: bool, now: f64) -> Effects<Effect> {
    if retries < RETRIES {
        let due = now + RETRY_DELAY * f64::from(1u32 << retries);
        sync.state = State::WaitingRetry { retries: retries + 1, missing, due };
        return Effects::one(Effect::WakeAt(due));
    }
    sync.state = if missing { State::Missing } else { State::Failed };
    Effects::none()
}
