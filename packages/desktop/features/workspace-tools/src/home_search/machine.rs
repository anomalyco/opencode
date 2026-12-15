//! Home session search's state machine (`home/sessions/search-machine.ts`): focus, the settled
//! query and scope, and the exact session-ID lookup's status, stepped by [`Event`]s into [`Effect`]s.

use opencode_kit::model::SessionInfo;
use rune::machine::{Attempt, Effects, Seq};

use super::looks_like_session_id;

/// `HOME_SESSION_LOOKUP_TIMEOUT_MS`.
const LOOKUP_TIMEOUT: f64 = 10.0;

/// Home's session search: Desktop's `HomeSessionSearchState` (`home/sessions/search-machine.ts:
/// 6-24`). Its value is the field's text (`App::search`), its highlight SM-7's
/// [`Highlight`](opencode_search::query::Highlight).
#[derive(Clone, Debug, Default)]
pub struct Search {
    /// The server and project the results belong to: an exact match from another is never shown.
    pub(super) scope: String,
    pub(super) connected: bool,
    /// The field, or anything else in the search, has focus.
    pub(super) focused: bool,
    /// The trimmed text the status was settled for.
    pub(super) query: String,
    seq: Seq,
    pub status: Status,
}

#[derive(Clone, Debug, Default)]
pub enum Status {
    #[default]
    Idle,
    /// A typed session id is being looked up on the focused server, until `due` on the app clock.
    LookingUp { attempt: Attempt, id: String, due: f64 },
    /// The lookup found it: it heads the results until the text, server or project changes.
    Found(Box<SessionInfo>),
}

#[derive(Clone, Debug)]
pub enum Event<'a> {
    /// `focused`.
    Focused,
    /// `blurred`: focus left the search by the keys.
    Blurred,
    /// `closed`: Escape, a press outside it, or a result opening.
    Closed,
    /// `input.changed` and `scope.changed`: what the field holds, and where it searches.
    Synced { query: &'a str, scope: &'a str, connected: bool, now: f64 },
    /// `lookup.resolved` (and `lookup.failed`, as `None`).
    Resolved { attempt: Attempt, session: Option<Box<SessionInfo>> },
    /// `lookup.timed-out` once the clock reaches `now`.
    Tick { now: f64 },
    /// One or more sessions were deleted, hidden, or archived: drop a matching exact lookup.
    Forget { ids: &'a [String] },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `lookup.start`.
    Lookup { attempt: Attempt, id: String },
    /// `lookup.abort`.
    Abort,
    /// The field empties and nothing is highlighted.
    Clear,
    /// The highlight goes back to the first result.
    Unhighlight,
}

impl Search {
    /// `transitionHomeSessionSearch`.
    pub fn step(&mut self, event: Event<'_>) -> Effects<Effect> {
        match event {
            Event::Focused => {
                self.focused = true;
                Effects::none()
            }
            Event::Blurred => {
                self.focused = false;
                Effects::none()
            }
            Event::Closed => {
                self.focused = false;
                self.query.clear();
                let mut effects = self.settle(0.0);
                effects.push(Effect::Clear);
                effects
            }
            Event::Synced { query, scope, connected, now } => {
                if query == self.query && scope == self.scope && connected == self.connected {
                    return Effects::none();
                }
                let rescoped = scope != self.scope;
                let retyped = query != self.query;
                let reconnected = connected && !self.connected;
                (self.query, self.scope, self.connected) = (query.to_owned(), scope.to_owned(), connected);
                if retyped || rescoped || (reconnected && matches!(self.status, Status::Idle)) {
                    let mut effects = self.settle(now);
                    if retyped || rescoped {
                        effects.push(Effect::Unhighlight);
                    }
                    return effects;
                }
                if !connected && matches!(self.status, Status::LookingUp { .. }) {
                    self.status = Status::Idle;
                    return Effects::one(Effect::Abort);
                }
                Effects::none()
            }
            Event::Resolved { attempt, session } => {
                if !matches!(&self.status, Status::LookingUp { attempt: a, .. } if *a == attempt) {
                    return Effects::none();
                }
                self.status = session.map_or(Status::Idle, Status::Found);
                Effects::none()
            }
            Event::Tick { now } => {
                if !matches!(&self.status, Status::LookingUp { due, .. } if now + 1e-9 >= *due) {
                    return Effects::none();
                }
                self.status = Status::Idle;
                Effects::one(Effect::Abort)
            }
            Event::Forget { ids } => match &self.status {
                Status::Found(session) if ids.iter().any(|id| id == &session.id) => {
                    self.status = Status::Idle;
                    Effects::none()
                }
                Status::LookingUp { id, .. } if ids.iter().any(|gone| gone == id) => {
                    self.status = Status::Idle;
                    Effects::one(Effect::Abort)
                }
                _ => Effects::none(),
            },
        }
    }

    /// `settle`: a pending lookup goes, and a query that looks like a session id is looked up
    /// while the server is connected.
    fn settle(&mut self, now: f64) -> Effects<Effect> {
        let mut effects = Effects::none();
        if matches!(self.status, Status::LookingUp { .. }) {
            effects.push(Effect::Abort);
        }
        if !looks_like_session_id(&self.query) || !self.connected {
            self.status = Status::Idle;
            return effects;
        }
        let attempt = self.seq.next();
        self.status = Status::LookingUp { attempt, id: self.query.clone(), due: now + LOOKUP_TIMEOUT };
        effects.push(Effect::Lookup { attempt, id: self.query.clone() });
        effects
    }

    /// `selectSearchOpen`.
    pub fn open(&self) -> bool {
        self.focused && !self.query.is_empty()
    }

    /// `selectSearchExact`.
    pub fn exact(&self) -> Option<&SessionInfo> {
        match &self.status {
            Status::Found(session) => Some(session.as_ref()),
            _ => None,
        }
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub(crate) fn estimated_bytes(
        &self,
        seen_bytes: &mut std::collections::HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut std::collections::HashSet<usize>) -> usize,
    ) -> usize {
        let status_bytes = match &self.status {
            Status::Idle => 0,
            Status::LookingUp { id, .. } => id.capacity(),
            Status::Found(session) => {
                size_of::<SessionInfo>().saturating_add(session_bytes(session, seen_bytes))
            }
        };
        self.scope
            .capacity()
            .saturating_add(self.query.capacity())
            .saturating_add(status_bytes)
    }

    /// What tells one status from another.
    pub(super) fn mark(&self) -> (u8, Option<Attempt>, Option<String>) {
        match &self.status {
            Status::Idle => (0, None, None),
            Status::LookingUp { attempt, .. } => (1, Some(*attempt), None),
            Status::Found(session) => (2, None, Some(session.id.to_string())),
        }
    }

    /// When a pending lookup times out.
    pub(super) fn due(&self) -> Option<f64> {
        match self.status {
            Status::LookingUp { due, .. } => Some(due),
            _ => None,
        }
    }
}
