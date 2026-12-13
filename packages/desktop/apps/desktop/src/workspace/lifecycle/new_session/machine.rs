//! Explicit state machine for client-chosen new-session starts (`new-session/machine.ts`).
//!
//! Models both the pre-server pending phases (`Start::{Worktree, Mcp, Creating}`) and the
//! post-promotion / post-cancel awaiting-ack window (`AwaitingAck::{Promoted, Confirmed,
//! Cancelled}`) so a late `Incoming::Created` from `Write::StartAs` / `Write::StartInNewWorktree`
//! after SSE `session.created` already promoted the session merges metadata cleanly instead of
//! falling through to `App::open` (`tx.settle()`), while preserving rollback to `Route::Draft` if
//! `POST /api/session/{id}/prompt` is rejected or `session.deleted` arrives before `CreateAck`.

use std::collections::VecDeque;

use rune::machine::{Attempt, Seq};
use rustc_hash::FxHashMap;

/// Outlasts the 10 minutes `POST /api/worktree` may take to run the project's setup script, so
/// the phase only ends a create whose answer stalled after that (`NEW_SESSION_WORKTREE_TIMEOUT_MS`).
const WORKTREE_SECS: f64 = 11.0 * 60.0;
/// Waiting for the folder's MCP toggles (60 s each) to settle (`NEW_SESSION_MCP_TIMEOUT_MS`).
const MCP_SECS: f64 = 2.0 * 60.0;
/// Upper bound for `Start::Creating` without any server confirmation: outlasts a slow 30 s create +
/// 30 s prompt exchange plus reconnect/receipt checks so a dropped reply channel or unreachable
/// service never strands `"Starting session"` forever.
pub(super) const SESSION_SECS: f64 = 2.0 * 60.0;
/// Cap on remembered awaiting-ack and launch-token entries so bounded rings never grow unboundedly.
const RING_CAP: usize = 64;

pub const FAILED: &str = "Couldn't start the session";

/// The prompt a start waits to send: its outbox row (Preparing from Enter, so a kill while the
/// worktree is made or the MCP servers settle loses nothing; Desktop holds it in memory).
#[derive(Clone)]
pub(super) struct Held { pub(super) id: String }

/// Whether a quiet `Request::Lookup` probe is already in flight to reconcile a `Start::Creating`
/// whose create ack may have been dropped (e.g. during a service restart or reconnect).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reconcile { Idle, Probing }

/// A session on screen that the server may not have yet (`NewSessionStartState`). It shows
/// while its worktree is made (`worktree`), while its folder's MCP toggles settle (`mcp`) and
/// while the server creates it (`session`), and either lands (`promote_start`: takes server proof
/// from the create ack, first streamed event, session snapshot, or outbox admission) or rolls back
/// (`tab.rollback`: the draft tab comes back with the words).
#[derive(Clone)]
pub(super) enum Start {
    /// Making a worktree of `project` from the checkout `project_directory`.
    Worktree { attempt: Attempt, draft: Option<String>, project_directory: String, held: Held, due: f64 },
    /// Waiting for the MCP toggles in flight in `directory` (`waiting`); `failed` once one of
    /// them failed. `created`: the worktree this start made.
    Mcp { attempt: Attempt, draft: Option<String>, held: Held, directory: String, created: bool, waiting: Vec<Attempt>, failed: bool, due: f64 },
    /// Being created in `directory`, in place of draft tab `draft`.
    Creating { directory: String, draft: Option<String>, created: bool, held: Option<Held>, reconcile: Reconcile, due: f64 },
}

impl Start {
    fn due(&self) -> f64 {
        match *self { Self::Worktree { due, .. } | Self::Mcp { due, .. } | Self::Creating { due, .. } => due }
    }

    fn into_rollback(self, why: Why) -> Effect {
        match self {
            Self::Worktree { draft, held, .. } => Effect::Rollback { directory: String::new(), draft, held: Some(held), worktree: false, why },
            Self::Mcp { draft, held, directory, created, .. } => Effect::Rollback { directory, draft, held: Some(held), worktree: created, why },
            Self::Creating { directory, draft, created, held, .. } => Effect::Rollback { directory, draft, held, worktree: created, why },
        }
    }
}

/// Rollback payload retained across pre-ack SSE `session.created` promotion until `CreateAck` or
/// confirmed server turn/reply activity proves the initial prompt landed.
#[derive(Clone)]
struct Rollback {
    directory: String,
    draft: Option<String>,
    created: bool,
    held: Option<Held>,
}

/// Post-pending terminal wait for a start whose worker write (`Write::StartAs` /
/// `Write::StartInNewWorktree`) has not yet delivered its final `Incoming::Created` / `SendFailed`.
#[derive(Clone)]
enum AwaitingAck {
    /// Non-ack server proof (such as SSE `session.created`) promoted `Start::Creating` while
    /// `POST /api/session/{id}/prompt` is still in flight: retains rollback data until `CreateAck`
    /// or actual server turn/reply activity arrives, and absorbs trailing `Incoming::Created`.
    Promoted(Rollback),
    /// Server turn/reply activity (or `PromptAccepted`) confirmed the prompt landed before the
    /// trailing `Incoming::Created` arrived: drops rollback data while still absorbing `CreateAck`.
    Confirmed,
    /// The user cancelled (or a phase timed out / 404'd) while a create write may still have been
    /// in flight; interrupt or delete any orphaned server session without hijacking the draft tab.
    Cancelled,
}

/// Where a start's session runs.
pub(crate) enum Place {
    Existing(String),
    New { project: String, from: String, branch: Option<String> },
}

pub(super) enum Event {
    /// `toggling`: the MCP toggles in flight in an existing folder.
    Begin { place: Place, draft: Option<String>, held: Held, toggling: Vec<Attempt>, now: f64 },
    /// Direct `Creating` registration (unjournaled live start or story fixture).
    BeginCreating { directory: String, draft: Option<String>, held: Option<Held>, now: f64 },
    WorktreeMade { attempt: Attempt, result: Result<String, String>, now: f64 },
    /// One of the folder's MCP toggles ended.
    McpSettled { directory: String, toggle: Attempt, ok: bool, now: f64 },
    /// Non-ack server proof that the session exists (SSE event, snapshot, or outbox receipt).
    Created,
    /// Actual server turn/reply activity (or `PromptAccepted`) confirmed the initial prompt landed.
    TurnStarted,
    /// Worker delivered `Incoming::Created` for a create write.
    CreateAck,
    /// The start failed permanently (server rejection, outbox failure, or `session.deleted`).
    Failed,
    /// The user cancelled the pending start (Stop or Escape).
    Cancel,
    /// Reconcile a `Creating` start against the server via `Request::Lookup`.
    Probe { force: bool },
    /// `Request::Lookup` answered 404 (`Incoming::LookupMissing`).
    Missing { has_pending_write: bool },
    Tick { now: f64 },
}

/// Why a start rolled back, as its toast says (`TITLES`, `toast`, `toast.timed-out`).
#[derive(Debug, PartialEq)]
pub(super) enum Why {
    /// User cancelled, `session.deleted`, or another controller already reported the failure.
    Quiet,
    Failed { title: &'static str, message: String },
    TimedOut { title: &'static str },
}

pub(super) enum Effect {
    /// `worktree.create`.
    CreateWorktree { attempt: Attempt, project: String, from: String, branch: Option<String> },
    /// `session.create`: the outbox takes the prompt for `directory`.
    Create { directory: String, held: Held },
    /// Ask the server quietly whether `session` exists (`Request::Lookup`).
    Lookup,
    /// The server has it: read what opening it would.
    Promote,
    /// Trailing `Incoming::Created` for an already-promoted start: merge `SessionInfo` quietly.
    AbsorbCreated,
    /// Trailing `Incoming::Created` for a cancelled/timed-out start: interrupt orphaned server run.
    CancelCreated,
    /// Back to the draft tab it replaced, in `directory`, with the words (`held`, when the
    /// outbox still holds them). A worktree this start made becomes the draft's folder.
    Rollback { directory: String, draft: Option<String>, held: Option<Held>, worktree: bool, why: Why },
}

/// The header needs one view of the new session, independent of server acknowledgement.
/// Rune owns the entrance after mount; the composer's draft token lives longer.
#[derive(Default)]
enum HeaderLaunch {
    #[default]
    Settled,
    Armed { session: Box<str>, armed_view_run: u64 },
}

pub(super) enum HeaderEvent<'a> {
    Arm { session: &'a str, view_run: u64 },
    Poll { view_run: u64 },
    Forget(&'a str),
    Clear,
}

impl HeaderLaunch {
    fn step(&mut self, event: HeaderEvent<'_>) {
        *self = match (&*self, event) {
            (_, HeaderEvent::Arm { session, view_run }) => Self::Armed { session: session.into(), armed_view_run: view_run },
            (Self::Armed { armed_view_run, .. }, HeaderEvent::Poll { view_run }) if view_run > *armed_view_run => Self::Settled,
            (Self::Armed { session, .. }, HeaderEvent::Forget(id)) if session.as_ref() == id => Self::Settled,
            (_, HeaderEvent::Clear) => Self::Settled,
            _ => return,
        };
    }
}

#[derive(Default)]
pub struct Starts {
    /// Keyed by the client-chosen session id: a trusted internal key, so `FxHashMap`.
    pub(super) starts: FxHashMap<String, Start>,
    awaiting_ack: VecDeque<(String, AwaitingAck)>,
    launches: VecDeque<(String, Box<str>)>,
    header: HeaderLaunch,
    seq: Seq,
}

impl Starts {
    pub fn has(&self, session: &str) -> bool {
        self.starts.contains_key(session)
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// True while `session` is either still in `starts` or in pre-ack `AwaitingAck::Promoted`
    /// awaiting prompt confirmation (so `SendFailed`, `session.deleted`, or 404s roll back cleanly
    /// instead of stranding an empty session or falling through to `session_state::missing`).
    pub fn has_rollback(&self, session: &str) -> bool {
        self.starts.contains_key(session) || self.has_promoted_rollback(session)
    }

    pub(crate) fn has_promoted_rollback(&self, session: &str) -> bool {
        self.awaiting_ack.iter().any(|(id, k)| id == session && matches!(k, AwaitingAck::Promoted(_)))
    }

    pub(crate) fn has_any_rollback(&self) -> bool {
        !self.starts.is_empty() || self.awaiting_ack.iter().any(|(_, k)| matches!(k, AwaitingAck::Promoted(_)))
    }

    pub(crate) fn has_pending_or_awaiting(&self, session: &str) -> bool {
        self.starts.contains_key(session) || self.awaiting_ack.iter().any(|(id, _)| id == session)
    }

    pub(super) fn promoted_rollbacks(&self) -> Vec<(String, Option<String>)> {
        self.awaiting_ack
            .iter()
            .filter_map(|(id, k)| match k {
                AwaitingAck::Promoted(rb) => Some((id.clone(), rb.held.as_ref().map(|h| h.id.clone()))),
                _ => None,
            })
            .collect()
    }

    /// Records that `session` launched directly from `Route::Draft(draft)`, scoping shared-element
    /// composer motion strictly to this draft-to-session transition.
    pub(super) fn note_launch(&mut self, session: &str, draft: &str, header_view_run: Option<u64>) {
        self.header.step(match header_view_run {
            Some(view_run) => HeaderEvent::Arm { session, view_run },
            None => HeaderEvent::Clear,
        });
        self.launches.clear();
        self.launches.push_back((session.to_owned(), Box::from(draft)));
        if self.launches.capacity() > RING_CAP {
            self.launches.shrink_to(RING_CAP);
        }
    }

    pub(super) fn forget_launch(&mut self, session: &str) {
        self.header.step(HeaderEvent::Forget(session));
        self.launches.retain(|(id, _)| id != session);
        if self.launches.is_empty() && self.launches.capacity() > RING_CAP {
            self.launches.shrink_to(RING_CAP);
        }
    }

    pub(crate) fn has_launches(&self) -> bool {
        !self.launches.is_empty()
    }

    pub(crate) fn clear_launches(&mut self) {
        self.header.step(HeaderEvent::Clear);
        self.launches.clear();
        if self.launches.capacity() > RING_CAP {
            self.launches.shrink_to(RING_CAP);
        }
    }

    pub(crate) fn header_launching(&self, id: &str) -> bool {
        matches!(&self.header, HeaderLaunch::Armed { session, .. } if session.as_ref() == id)
    }

    pub(super) fn header_armed(&self) -> bool {
        matches!(self.header, HeaderLaunch::Armed { .. })
    }

    pub(super) fn step_header(&mut self, event: HeaderEvent<'_>) {
        self.header.step(event);
    }

    /// Originating `Route::Draft` token for `session`, if `session` was launched from a draft on
    /// this window and has not rolled back.
    pub(crate) fn launch_token(&self, session: &str) -> Option<&str> {
        self.launches.iter().rev().find_map(|(id, tok)| (id == session).then_some(tok.as_ref()))
    }

    fn note_awaiting_ack(&mut self, session: &str, kind: AwaitingAck) {
        self.awaiting_ack.retain(|(id, _)| id != session);
        while self.awaiting_ack.len() >= RING_CAP {
            self.awaiting_ack.pop_front();
        }
        self.awaiting_ack.push_back((session.to_owned(), kind));
        if self.awaiting_ack.capacity() > RING_CAP * 2 {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
    }

    fn take_awaiting_ack(&mut self, session: &str) -> Option<AwaitingAck> {
        let idx = self.awaiting_ack.iter().position(|(id, _)| id == session)?;
        let (_, kind) = self.awaiting_ack.remove(idx)?;
        if self.awaiting_ack.is_empty() && self.awaiting_ack.capacity() > RING_CAP {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
        Some(kind)
    }

    /// Consumes a remembered `AwaitingAck::Cancelled` entry if present (leaving `Promoted` /
    /// `Confirmed` intact unless `take_awaiting_ack` consumes them).
    pub(super) fn take_cancelled(&mut self, session: &str) -> bool {
        let Some(idx) = self.awaiting_ack.iter().position(|(id, k)| id == session && matches!(k, AwaitingAck::Cancelled)) else {
            return false;
        };
        self.awaiting_ack.remove(idx);
        if self.awaiting_ack.is_empty() && self.awaiting_ack.capacity() > RING_CAP {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
        true
    }

    /// The pending session's status line (`viewNewSessionStart`).
    pub fn status(&self, session: &str) -> Option<&'static str> {
        match self.starts.get(session)? {
            Start::Worktree { .. } => Some(opencode_i18n::t!("session.new.worktree.creating")),
            Start::Mcp { .. } | Start::Creating { .. } => Some(opencode_i18n::t!("session.new.starting")),
        }
    }

    /// Where the pending session will run (`viewNewSessionStart(state).directory`, #65190):
    /// the project root stands in while a new worktree is created, then the target worktree.
    pub fn directory(&self, session: &str) -> Option<&str> {
        match self.starts.get(session)? {
            Start::Worktree { project_directory, .. } => Some(project_directory.as_str()),
            Start::Mcp { directory, .. } | Start::Creating { directory, .. } => Some(directory.as_str()),
        }
    }

    /// When the next phase's time runs out.
    pub(super) fn due(&self) -> Option<f64> { self.starts.values().map(Start::due).reduce(f64::min) }

    pub(super) fn step(&mut self, session: &str, event: Event) -> Vec<Effect> {
        match (self.starts.remove(session), event) {
            (None, Event::Begin { place: Place::New { project, from, branch }, draft, held, now, .. }) => {
                self.awaiting_ack.retain(|(id, _)| id != session);
                let attempt = self.seq.next();
                self.starts.insert(session.to_owned(), Start::Worktree { attempt, draft, project_directory: from.clone(), held, due: now + WORKTREE_SECS });
                vec![Effect::CreateWorktree { attempt, project, from, branch }]
            }
            (None, Event::Begin { place: Place::Existing(directory), draft, held, toggling, now }) => {
                self.awaiting_ack.retain(|(id, _)| id != session);
                let attempt = self.seq.next();
                self.prepare(session, attempt, draft, held, directory, false, toggling, now)
            }
            (None, Event::BeginCreating { directory, draft, held, now }) => {
                self.awaiting_ack.retain(|(id, _)| id != session);
                self.starts.insert(
                    session.to_owned(),
                    Start::Creating { directory, draft, created: false, held, reconcile: Reconcile::Idle, due: now + SESSION_SECS },
                );
                Vec::new()
            }
            (Some(Start::Worktree { attempt, draft, held, .. }), Event::WorktreeMade { attempt: a, result, now }) if a == attempt => match result {
                // A new worktree has no MCP toggles in flight.
                Ok(directory) => self.prepare(session, attempt, draft, held, directory, true, Vec::new(), now),
                // No worktree: the draft comes back in the folder its session showed in.
                Err(message) => {
                    let why = Why::Failed { title: opencode_i18n::t!("prompt.toast.worktreeCreateFailed.title"), message };
                    vec![Effect::Rollback { directory: String::new(), draft, held: Some(held), worktree: false, why }]
                }
            },
            (Some(Start::Mcp { attempt, draft, held, directory, created, mut waiting, failed, due }), Event::McpSettled { directory: d, toggle, ok, now }) if d == directory => {
                let ours = waiting.contains(&toggle);
                waiting.retain(|t| *t != toggle);
                let failed = failed || (ours && !ok);
                if !waiting.is_empty() {
                    self.starts.insert(session.to_owned(), Start::Mcp { attempt, draft, held, directory, created, waiting, failed, due });
                    return Vec::new();
                }
                if failed {
                    return vec![Effect::Rollback { directory, draft, held: Some(held), worktree: created, why: Why::Quiet }];
                }
                self.create(session, draft, held, directory, created, now)
            }
            (Some(Start::Creating { directory, draft, created, held, .. }), Event::Created) => {
                self.note_awaiting_ack(session, AwaitingAck::Promoted(Rollback { directory, draft, created, held }));
                vec![Effect::Promote]
            }
            (None, Event::TurnStarted) => {
                if let Some((_, slot)) = self.awaiting_ack.iter_mut().find(|(id, k)| id == session && matches!(k, AwaitingAck::Promoted(_))) {
                    *slot = AwaitingAck::Confirmed;
                }
                Vec::new()
            }
            (Some(Start::Creating { .. }), Event::CreateAck) => {
                self.awaiting_ack.retain(|(id, _)| id != session);
                vec![Effect::Promote]
            }
            (None, Event::CreateAck) => match self.take_awaiting_ack(session) {
                Some(AwaitingAck::Promoted(_) | AwaitingAck::Confirmed) => vec![Effect::AbsorbCreated],
                Some(AwaitingAck::Cancelled) => vec![Effect::CancelCreated],
                None => Vec::new(),
            },
            (Some(start @ Start::Creating { .. }), Event::Failed) => vec![start.into_rollback(Why::Quiet)],
            (None, Event::Failed) => match self.take_awaiting_ack(session) {
                Some(AwaitingAck::Promoted(Rollback { directory, draft, created, held })) => {
                    vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Quiet }]
                }
                Some(AwaitingAck::Confirmed | AwaitingAck::Cancelled) | None => Vec::new(),
            },
            (Some(start), Event::Cancel) => {
                self.note_awaiting_ack(session, AwaitingAck::Cancelled);
                vec![start.into_rollback(Why::Quiet)]
            }
            (None, Event::Cancel) => match self.take_awaiting_ack(session) {
                Some(AwaitingAck::Promoted(Rollback { directory, draft, created, held })) => {
                    self.note_awaiting_ack(session, AwaitingAck::Cancelled);
                    vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Quiet }]
                }
                Some(other) => {
                    self.note_awaiting_ack(session, other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            (Some(Start::Creating { directory, draft, created, held, reconcile, due }), Event::Probe { force }) => {
                let should = force || reconcile == Reconcile::Idle;
                let next = if should { Reconcile::Probing } else { reconcile };
                self.starts.insert(session.to_owned(), Start::Creating { directory, draft, created, held, reconcile: next, due });
                if should { vec![Effect::Lookup] } else { Vec::new() }
            }
            (Some(Start::Creating { directory, draft, created, held, reconcile: _, due }), Event::Missing { has_pending_write }) => {
                if has_pending_write {
                    self.starts.insert(session.to_owned(), Start::Creating { directory, draft, created, held, reconcile: Reconcile::Idle, due });
                    Vec::new()
                } else {
                    self.note_awaiting_ack(session, AwaitingAck::Cancelled);
                    vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Failed { title: FAILED, message: String::new() } }]
                }
            }
            // A phase's time only ends that phase; a later phase has its own.
            (Some(start), Event::Tick { now }) if now + 1e-9 >= start.due() => {
                let title = match &start {
                    Start::Worktree { .. } => opencode_i18n::t!("prompt.toast.worktreeCreateFailed.title"),
                    Start::Mcp { .. } => opencode_i18n::t!("session.summary.mcp.prepareFailed"),
                    Start::Creating { .. } => { self.note_awaiting_ack(session, AwaitingAck::Cancelled); FAILED }
                };
                vec![start.into_rollback(Why::TimedOut { title })]
            }
            (Some(start), _) => { self.starts.insert(session.to_owned(), start); Vec::new() }
            (None, _) => Vec::new(),
        }
    }

    /// Skips the MCP phase when no toggle in the folder is in flight (`prepare`).
    #[allow(clippy::too_many_arguments)]
    fn prepare(&mut self, session: &str, attempt: Attempt, draft: Option<String>, held: Held, directory: String, created: bool, toggling: Vec<Attempt>, now: f64) -> Vec<Effect> {
        if toggling.is_empty() {
            return self.create(session, draft, held, directory, created, now);
        }
        self.starts.insert(session.to_owned(), Start::Mcp { attempt, draft, held, directory, created, waiting: toggling, failed: false, due: now + MCP_SECS });
        Vec::new()
    }

    fn create(&mut self, session: &str, draft: Option<String>, held: Held, directory: String, created: bool, now: f64) -> Vec<Effect> {
        self.starts.insert(
            session.to_owned(),
            Start::Creating { directory: directory.clone(), draft, created, held: Some(held.clone()), reconcile: Reconcile::Idle, due: now + SESSION_SECS },
        );
        vec![Effect::Create { directory, held }]
    }
}