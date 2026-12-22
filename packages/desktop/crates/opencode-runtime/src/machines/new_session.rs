//! Explicit state machine for client-chosen new-session starts (`new-session/machine.ts`).
//!
//! Models both the pre-server pending phases (`Start::{Worktree, Mcp, Creating}`) and the
//! post-promotion / post-cancel awaiting-ack window (`AwaitingAck::{Promoted, Confirmed,
//! Cancelled}`) so a late `Incoming::Created` from `Write::StartAs` / `Write::StartInNewWorktree`
//! after SSE `session.created` already promoted the session merges metadata cleanly instead of
//! falling through to `App::open` (`tx.settle()`), while preserving rollback to `Route::Draft` if
//! `POST /api/session/{id}/prompt` is rejected or `session.deleted` arrives before `CreateAck`.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

use opencode_kit::model::{Message, Transcript};
use opencode_kit::servers::ServerKey;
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
const SESSION_SECS: f64 = 2.0 * 60.0;
/// Cap on remembered awaiting-ack and launch-token entries so bounded rings never grow unboundedly.
const RING_CAP: usize = 64;

pub const FAILED: &str = "Couldn't start the session";

/// The prompt a start waits to send: its outbox row (Preparing from Enter, so a kill while the
/// worktree is made or the MCP servers settle loses nothing; Desktop holds it in memory).
#[derive(Clone)]
pub struct Held { pub id: String }

/// Whether a quiet `Request::Lookup` probe is already in flight to reconcile a `Start::Creating`
/// whose create ack may have been dropped (e.g. during a service restart or reconnect).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reconcile { Idle, Probing }

/// A session on screen that the server may not have yet (`NewSessionStartState`). It shows
/// while its worktree is made (`worktree`), while its folder's MCP toggles settle (`mcp`) and
/// while the server creates it (`session`), and either lands (`promote_start`: takes server proof
/// from the create ack, first streamed event, session snapshot, or outbox admission) or rolls back
/// (`tab.rollback`: the draft tab comes back with the words).
#[derive(Clone)]
pub enum Start {
    /// Making a worktree of `project` from the checkout `project_directory`. No `held`, here and
    /// below: the session starts empty, with no prompt to send.
    Worktree { attempt: Attempt, draft: Option<String>, project_directory: String, held: Option<Held>, due: f64 },
    /// Waiting for the MCP toggles in flight in `directory` (`waiting`); `failed` once one of
    /// them failed. `created`: the worktree this start made.
    Mcp { attempt: Attempt, draft: Option<String>, held: Option<Held>, directory: String, created: bool, waiting: Vec<Attempt>, failed: bool, due: f64 },
    /// Being created in `directory`, in place of draft tab `draft`.
    Creating { directory: String, draft: Option<String>, created: bool, held: Option<Held>, reconcile: Reconcile, due: f64 },
}

impl Start {
    fn due(&self) -> f64 {
        match *self { Self::Worktree { due, .. } | Self::Mcp { due, .. } | Self::Creating { due, .. } => due }
    }

    fn into_rollback(self, why: Why) -> Effect {
        match self {
            Self::Worktree { draft, held, .. } => Effect::Rollback { directory: String::new(), draft, held, worktree: false, why },
            Self::Mcp { draft, held, directory, created, .. } => Effect::Rollback { directory, draft, held, worktree: created, why },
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
pub enum Place {
    Existing(String),
    New { project: String, from: String, branch: Option<String> },
}

pub enum Event {
    /// `toggling`: the MCP toggles in flight in an existing folder.
    Begin { server: ServerKey, place: Place, draft: Option<String>, held: Option<Held>, toggling: Vec<Attempt>, now: f64 },
    /// Direct `Creating` registration (unjournaled live start or story fixture).
    BeginCreating { server: ServerKey, directory: String, draft: Option<String>, held: Option<Held>, now: f64 },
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
pub enum Why {
    /// User cancelled, `session.deleted`, or another controller already reported the failure.
    Quiet,
    Failed { title: &'static str, message: String },
    TimedOut { title: &'static str },
}

pub enum Effect {
    /// `worktree.create`.
    CreateWorktree { attempt: Attempt, project: String, from: String, branch: Option<String> },
    /// `session.create`: the outbox takes the prompt for `directory`, if there is one.
    Create { directory: String, held: Option<Held> },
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

pub enum HeaderEvent<'a> {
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

/// Last reconciled read-only inputs for a parked server with watched pending/promoted starts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ParkedStamp {
    watch_sig: u64,
    running: (u64, u64),
    state: u64,
    has_reply: bool,
    shared_peer: bool,
}

impl ParkedStamp {
    /// Builds a watch stamp from a parked peer vault's `(running, state, has_reply)` snapshot.
    pub const fn from_parked(watch_sig: u64, running: (u64, u64), state: u64, has_reply: bool) -> Self {
        Self { watch_sig, running, state, has_reply, shared_peer: false }
    }
}

pub fn has_non_user(t: Option<&Transcript>) -> bool {
    t.is_some_and(|t| t.messages.iter().any(|m| !matches!(m, Message::User { .. })))
}

#[derive(Default)]
pub struct Starts {
    /// Keyed by the client-chosen session id: a trusted internal key, so `FxHashMap`.
    pub starts: FxHashMap<String, (ServerKey, Start)>,
    awaiting_ack: VecDeque<(String, ServerKey, AwaitingAck)>,
    launches: VecDeque<(String, Box<str>)>,
    parked_stamps: RefCell<Vec<(ServerKey, ParkedStamp)>>,
    header: HeaderLaunch,
    seq: Seq,
}

impl Starts {
    pub fn has(&self, session: &str) -> bool {
        self.starts.contains_key(session)
    }

    /// Whether `session` still starts, with no prompt that goes before anything sent now.
    pub fn has_empty(&self, session: &str) -> bool {
        matches!(
            self.starts.get(session),
            Some((_, Start::Worktree { held: None, .. } | Start::Mcp { held: None, .. } | Start::Creating { held: None, .. }))
        )
    }

    pub fn has_for(&self, server: &ServerKey, session: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.starts.get(session).is_some_and(|(owner, _)| same_peer(owner, server))
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// Whether any pending session start targets a server matching `predicate`.
    pub fn has_any_matching(&self, mut predicate: impl FnMut(&ServerKey) -> bool) -> bool {
        self.starts.values().any(|(server, _)| predicate(server))
    }

    /// Visits session IDs with a pending start or pre-ack promoted rollback targeting `server`.
    pub fn visit_active_ids_for(
        &self,
        server: &ServerKey,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
        mut visit: impl FnMut(&str),
    ) {
        for (id, (owner, _)) in &self.starts {
            if same_peer(owner, server) {
                visit(id);
            }
        }
        for (id, owner, kind) in &self.awaiting_ack {
            if matches!(kind, AwaitingAck::Promoted(_)) && same_peer(owner, server) {
                visit(id);
            }
        }
    }

    /// True while `session` is either still in `starts` or in pre-ack `AwaitingAck::Promoted`
    /// awaiting prompt confirmation (so `SendFailed`, `session.deleted`, or 404s roll back cleanly
    /// instead of stranding an empty session or falling through to `session_state::missing`).
    pub fn has_rollback(&self, session: &str) -> bool {
        self.starts.contains_key(session) || self.has_promoted_rollback(session)
    }

    pub fn has_promoted_rollback(&self, session: &str) -> bool {
        self.awaiting_ack.iter().any(|(id, _, k)| id == session && matches!(k, AwaitingAck::Promoted(_)))
    }

    pub fn has_any_rollback(&self) -> bool {
        !self.starts.is_empty() || self.awaiting_ack.iter().any(|(_, _, k)| matches!(k, AwaitingAck::Promoted(_)))
    }

    pub fn has_pending_or_awaiting(&self, session: &str) -> bool {
        self.starts.contains_key(session) || self.awaiting_ack.iter().any(|(id, _, _)| id == session)
    }

    pub fn server_of(&self, session: &str) -> Option<&ServerKey> {
        self.starts
            .get(session)
            .map(|(server, _)| server)
            .or_else(|| self.awaiting_ack.iter().find_map(|(id, server, _)| (id == session).then_some(server)))
    }

    pub fn belongs_to(&self, server: &ServerKey, session: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.server_of(session).is_some_and(|owner| same_peer(owner, server))
    }

    pub fn servers_with_rollback(&self) -> Vec<ServerKey> {
        let mut out = Vec::new();
        for (srv, _) in self.starts.values() {
            if !out.contains(srv) {
                out.push(srv.clone());
            }
        }
        for (_, srv, kind) in &self.awaiting_ack {
            if matches!(kind, AwaitingAck::Promoted(_)) && !out.contains(srv) {
                out.push(srv.clone());
            }
        }
        out
    }

    /// Order-independent signature of `server`'s watched `Creating` / `Promoted` entries (`None`
    /// when empty) so parked servers skip checkout swaps while their inputs stay unchanged.
    pub fn watching_sig_for(&self, server: &ServerKey) -> Option<u64> {
        let (mut xor, mut count) = (0u64, 0u64);
        let mut mix = |id: &str, held: Option<&Held>, reconcile: Reconcile, creating: bool| {
            let mut h = DefaultHasher::new();
            (id, held.map(|h| h.id.as_str()), reconcile, creating).hash(&mut h);
            xor ^= h.finish();
            count += 1;
        };
        for (id, (srv, start)) in &self.starts {
            if *srv == *server
                && let Start::Creating { held, reconcile, .. } = start
            {
                mix(id, held.as_ref(), *reconcile, true);
            }
        }
        for (id, srv, kind) in &self.awaiting_ack {
            if *srv == *server
                && let AwaitingAck::Promoted(rb) = kind
            {
                mix(id, rb.held.as_ref(), Reconcile::Idle, false);
            }
        }
        (count > 0).then_some(xor ^ count.rotate_left(17))
    }

    pub fn any_watching_reply(&self, server: &ServerKey, transcripts: &HashMap<String, Transcript>) -> bool {
        let replied = |id: &str| has_non_user(transcripts.get(id));
        self.starts.iter().any(|(id, (srv, s))| *srv == *server && matches!(s, Start::Creating { .. }) && replied(id))
            || self.awaiting_ack.iter().any(|(id, srv, k)| *srv == *server && matches!(k, AwaitingAck::Promoted(_)) && replied(id))
    }

    /// Fallback stamp when a parked alias shares the active checkout's peer vault (`At::Out`).
    pub fn shared_stamp_for(
        &self,
        server: &ServerKey,
        running: (u64, u64),
        unsent_ver: u64,
        transcripts: &HashMap<String, Transcript>,
        watch_sig: u64,
    ) -> ParkedStamp {
        let has_reply = self.any_watching_reply(server, transcripts);
        ParkedStamp { watch_sig, running, state: unsent_ver, has_reply, shared_peer: true }
    }

    pub fn parked_matches(&self, server: &ServerKey, stamp: ParkedStamp) -> bool {
        self.parked_stamps.borrow().iter().any(|(k, s)| *k == *server && *s == stamp)
    }

    pub fn set_parked_stamp(&self, server: &ServerKey, stamp: Option<ParkedStamp>) {
        let Some(stamp) = stamp else { self.forget_parked(server); return; };
        let mut stamps = self.parked_stamps.borrow_mut();
        if let Some((_, cur)) = stamps.iter_mut().find(|(k, _)| *k == *server) {
            *cur = stamp;
        } else {
            stamps.push((server.clone(), stamp));
        }
    }

    pub fn forget_parked(&self, server: &ServerKey) {
        let empty = self.parked_stamps.borrow().is_empty();
        if empty { return; }
        let mut stamps = self.parked_stamps.borrow_mut();
        stamps.retain(|(k, _)| *k != *server);
        if stamps.is_empty() && stamps.capacity() > 4 { stamps.shrink_to_fit(); }
    }

    pub fn retain_parked(&self, keep: &[ServerKey]) {
        let empty = self.parked_stamps.borrow().is_empty();
        if empty { return; }
        let mut stamps = self.parked_stamps.borrow_mut();
        stamps.retain(|(k, _)| keep.contains(k));
        if stamps.is_empty() && stamps.capacity() > 4 { stamps.shrink_to_fit(); }
    }

    pub fn watching_for(&self, server: &ServerKey) -> Vec<(String, Option<String>, bool)> {
        let mut out = Vec::new();
        for (id, (srv, start)) in &self.starts {
            if *srv == *server
                && let Start::Creating { held, .. } = start
            {
                out.push((id.clone(), held.as_ref().map(|h| h.id.clone()), true));
            }
        }
        for (id, srv, kind) in &self.awaiting_ack {
            if *srv == *server
                && let AwaitingAck::Promoted(rb) = kind
            {
                out.push((id.clone(), rb.held.as_ref().map(|h| h.id.clone()), false));
            }
        }
        out
    }

    pub fn due_for(&self, server: &ServerKey) -> Option<f64> {
        self.starts.values().filter(|(srv, _)| *srv == *server).map(|(_, s)| s.due()).reduce(f64::min)
    }

    pub fn due_ids_for(&self, server: &ServerKey, now: f64) -> Vec<String> {
        self.starts
            .iter()
            .filter(|(_, (srv, start))| *srv == *server && now + 1e-9 >= start.due())
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn mcp_waiting_for(&self, server: &ServerKey, directory: &str) -> Vec<String> {
        self.starts
            .iter()
            .filter(|(_, (srv, s))| *srv == *server && matches!(s, Start::Mcp { directory: d, .. } if d == directory))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn creating_ids_for(&self, server: &ServerKey) -> Vec<String> {
        self.starts
            .iter()
            .filter(|(_, (srv, s))| *srv == *server && matches!(s, Start::Creating { .. }))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn drop_session(&mut self, session: &str) {
        self.starts.remove(session);
        self.awaiting_ack.retain(|(id, _, _)| id != session);
        if self.awaiting_ack.is_empty() && self.awaiting_ack.capacity() > RING_CAP {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
        self.forget_launch(session);
    }

    pub fn drop_server(&mut self, server: &ServerKey) {
        self.forget_parked(server);
        self.starts.retain(|id, (srv, _)| {
            let keep = *srv != *server;
            if !keep {
                self.header.step(HeaderEvent::Forget(id));
                self.launches.retain(|(lid, _)| lid != id);
            }
            keep
        });
        self.awaiting_ack.retain(|(id, srv, _)| {
            let keep = *srv != *server;
            if !keep {
                self.header.step(HeaderEvent::Forget(id));
                self.launches.retain(|(lid, _)| lid != id);
            }
            keep
        });
        if self.awaiting_ack.is_empty() && self.awaiting_ack.capacity() > RING_CAP {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
        if self.launches.is_empty() && self.launches.capacity() > RING_CAP {
            self.launches.shrink_to(RING_CAP);
        }
    }

    /// Records that `session` launched directly from `Route::Draft(draft)`, scoping shared-element
    /// composer motion strictly to this draft-to-session transition.
    pub fn note_launch(&mut self, session: &str, draft: &str, header_view_run: Option<u64>) {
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

    pub fn forget_launch(&mut self, session: &str) {
        self.header.step(HeaderEvent::Forget(session));
        self.launches.retain(|(id, _)| id != session);
        if self.launches.is_empty() && self.launches.capacity() > RING_CAP {
            self.launches.shrink_to(RING_CAP);
        }
    }

    pub fn has_launches(&self) -> bool {
        !self.launches.is_empty()
    }

    pub fn clear_launches(&mut self) {
        self.header.step(HeaderEvent::Clear);
        self.launches.clear();
        if self.launches.capacity() > RING_CAP {
            self.launches.shrink_to(RING_CAP);
        }
    }

    pub fn header_launching(&self, id: &str) -> bool {
        matches!(&self.header, HeaderLaunch::Armed { session, .. } if session.as_ref() == id)
    }

    pub fn header_armed(&self) -> bool {
        matches!(self.header, HeaderLaunch::Armed { .. })
    }

    pub fn step_header(&mut self, event: HeaderEvent<'_>) {
        self.header.step(event);
    }

    /// Originating `Route::Draft` token for `session`, if `session` was launched from a draft on
    /// this window and has not rolled back.
    pub fn launch_token(&self, session: &str) -> Option<&str> {
        self.launches.iter().rev().find_map(|(id, tok)| (id == session).then_some(tok.as_ref()))
    }

    fn note_awaiting_ack(&mut self, session: &str, server: ServerKey, kind: AwaitingAck) {
        self.awaiting_ack.retain(|(id, _, _)| id != session);
        while self.awaiting_ack.len() >= RING_CAP {
            self.awaiting_ack.pop_front();
        }
        self.awaiting_ack.push_back((session.to_owned(), server, kind));
        if self.awaiting_ack.capacity() > RING_CAP * 2 {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
    }

    fn take_awaiting_ack(&mut self, session: &str) -> Option<(ServerKey, AwaitingAck)> {
        let idx = self.awaiting_ack.iter().position(|(id, _, _)| id == session)?;
        let (_, server, kind) = self.awaiting_ack.remove(idx)?;
        if self.awaiting_ack.is_empty() && self.awaiting_ack.capacity() > RING_CAP {
            self.awaiting_ack.shrink_to(RING_CAP);
        }
        Some((server, kind))
    }

    /// Consumes a remembered `AwaitingAck::Cancelled` entry if present (leaving `Promoted` /
    /// `Confirmed` intact unless `take_awaiting_ack` consumes them).
    pub fn take_cancelled(&mut self, session: &str) -> bool {
        let Some(idx) = self.awaiting_ack.iter().position(|(id, _, k)| id == session && matches!(k, AwaitingAck::Cancelled)) else {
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
        match &self.starts.get(session)?.1 {
            Start::Worktree { .. } => Some(opencode_i18n::t!("session.new.worktree.creating")),
            Start::Mcp { .. } | Start::Creating { .. } => Some(opencode_i18n::t!("session.new.starting")),
        }
    }

    /// Where the pending session will run (`viewNewSessionStart(state).directory`, #65190):
    /// the project root stands in while a new worktree is created, then the target worktree.
    pub fn directory(&self, session: &str) -> Option<&str> {
        match &self.starts.get(session)?.1 {
            Start::Worktree { project_directory, .. } => Some(project_directory.as_str()),
            Start::Mcp { directory, .. } | Start::Creating { directory, .. } => Some(directory.as_str()),
        }
    }

    /// When the next phase's time runs out.
    pub fn due(&self) -> Option<f64> { self.starts.values().map(|(_, s)| s.due()).reduce(f64::min) }

    pub fn step(&mut self, session: &str, event: Event) -> Vec<Effect> {
        match (self.starts.remove(session), event) {
            (None, Event::Begin { server, place: Place::New { project, from, branch }, draft, held, now, .. }) => {
                self.awaiting_ack.retain(|(id, _, _)| id != session);
                let attempt = self.seq.next();
                self.starts.insert(session.to_owned(), (server, Start::Worktree { attempt, draft, project_directory: from.clone(), held, due: now + WORKTREE_SECS }));
                vec![Effect::CreateWorktree { attempt, project, from, branch }]
            }
            (None, Event::Begin { server, place: Place::Existing(directory), draft, held, toggling, now }) => {
                self.awaiting_ack.retain(|(id, _, _)| id != session);
                let attempt = self.seq.next();
                self.prepare(session, server, attempt, draft, held, directory, false, toggling, now)
            }
            (None, Event::BeginCreating { server, directory, draft, held, now }) => {
                self.awaiting_ack.retain(|(id, _, _)| id != session);
                self.starts.insert(
                    session.to_owned(),
                    (server, Start::Creating { directory, draft, created: false, held, reconcile: Reconcile::Idle, due: now + SESSION_SECS }),
                );
                Vec::new()
            }
            (Some((server, Start::Worktree { attempt, draft, held, .. })), Event::WorktreeMade { attempt: a, result, now }) if a == attempt => match result {
                // A new worktree has no MCP toggles in flight.
                Ok(directory) => self.prepare(session, server, attempt, draft, held, directory, true, Vec::new(), now),
                // No worktree: the draft comes back in the folder its session showed in.
                Err(message) => {
                    let why = Why::Failed { title: opencode_i18n::t!("prompt.toast.worktreeCreateFailed.title"), message };
                    vec![Effect::Rollback { directory: String::new(), draft, held, worktree: false, why }]
                }
            },
            (Some((server, Start::Mcp { attempt, draft, held, directory, created, mut waiting, failed, due })), Event::McpSettled { directory: d, toggle, ok, now }) if d == directory => {
                let ours = waiting.contains(&toggle);
                waiting.retain(|t| *t != toggle);
                let failed = failed || (ours && !ok);
                if !waiting.is_empty() {
                    self.starts.insert(session.to_owned(), (server, Start::Mcp { attempt, draft, held, directory, created, waiting, failed, due }));
                    return Vec::new();
                }
                if failed {
                    return vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Quiet }];
                }
                self.create(session, server, draft, held, directory, created, now)
            }
            // An empty session has no prompt left to land: it is all there was to confirm.
            (Some((server, Start::Creating { held: None, .. })), Event::Created) => {
                self.note_awaiting_ack(session, server, AwaitingAck::Confirmed);
                vec![Effect::Promote]
            }
            (Some((server, Start::Creating { directory, draft, created, held, .. })), Event::Created) => {
                self.note_awaiting_ack(session, server, AwaitingAck::Promoted(Rollback { directory, draft, created, held }));
                vec![Effect::Promote]
            }
            (None, Event::TurnStarted) => {
                if let Some((_, _, slot)) = self.awaiting_ack.iter_mut().find(|(id, _, k)| id == session && matches!(k, AwaitingAck::Promoted(_))) {
                    *slot = AwaitingAck::Confirmed;
                }
                Vec::new()
            }
            (Some((_, Start::Creating { .. })), Event::CreateAck) => {
                self.awaiting_ack.retain(|(id, _, _)| id != session);
                vec![Effect::Promote]
            }
            (None, Event::CreateAck) => match self.take_awaiting_ack(session) {
                Some((_, AwaitingAck::Promoted(_) | AwaitingAck::Confirmed)) => vec![Effect::AbsorbCreated],
                Some((_, AwaitingAck::Cancelled)) => vec![Effect::CancelCreated],
                None => Vec::new(),
            },
            (Some((_, start @ Start::Creating { .. })), Event::Failed) => vec![start.into_rollback(Why::Quiet)],
            (None, Event::Failed) => match self.take_awaiting_ack(session) {
                Some((_, AwaitingAck::Promoted(Rollback { directory, draft, created, held }))) => {
                    vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Quiet }]
                }
                Some((_, AwaitingAck::Confirmed | AwaitingAck::Cancelled)) | None => Vec::new(),
            },
            (Some((server, start)), Event::Cancel) => {
                self.note_awaiting_ack(session, server, AwaitingAck::Cancelled);
                vec![start.into_rollback(Why::Quiet)]
            }
            (None, Event::Cancel) => match self.take_awaiting_ack(session) {
                Some((server, AwaitingAck::Promoted(Rollback { directory, draft, created, held }))) => {
                    self.note_awaiting_ack(session, server, AwaitingAck::Cancelled);
                    vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Quiet }]
                }
                Some((server, other)) => {
                    self.note_awaiting_ack(session, server, other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            (Some((server, Start::Creating { directory, draft, created, held, reconcile, due })), Event::Probe { force }) => {
                let should = force || reconcile == Reconcile::Idle;
                let next = if should { Reconcile::Probing } else { reconcile };
                self.starts.insert(session.to_owned(), (server, Start::Creating { directory, draft, created, held, reconcile: next, due }));
                if should { vec![Effect::Lookup] } else { Vec::new() }
            }
            (Some((server, Start::Creating { directory, draft, created, held, reconcile: _, due })), Event::Missing { has_pending_write }) => {
                if has_pending_write {
                    self.starts.insert(session.to_owned(), (server, Start::Creating { directory, draft, created, held, reconcile: Reconcile::Idle, due }));
                    Vec::new()
                } else {
                    self.note_awaiting_ack(session, server, AwaitingAck::Cancelled);
                    vec![Effect::Rollback { directory, draft, held, worktree: created, why: Why::Failed { title: FAILED, message: String::new() } }]
                }
            }
            // A phase's time only ends that phase; a later phase has its own.
            (Some((server, start)), Event::Tick { now }) if now + 1e-9 >= start.due() => {
                let title = match &start {
                    Start::Worktree { .. } => opencode_i18n::t!("prompt.toast.worktreeCreateFailed.title"),
                    Start::Mcp { .. } => opencode_i18n::t!("session.summary.mcp.prepareFailed"),
                    Start::Creating { .. } => { self.note_awaiting_ack(session, server, AwaitingAck::Cancelled); FAILED }
                };
                vec![start.into_rollback(Why::TimedOut { title })]
            }
            (Some(entry), _) => { self.starts.insert(session.to_owned(), entry); Vec::new() }
            (None, _) => Vec::new(),
        }
    }

    /// Skips the MCP phase when no toggle in the folder is in flight (`prepare`).
    #[allow(clippy::too_many_arguments)]
    fn prepare(&mut self, session: &str, server: ServerKey, attempt: Attempt, draft: Option<String>, held: Option<Held>, directory: String, created: bool, toggling: Vec<Attempt>, now: f64) -> Vec<Effect> {
        if toggling.is_empty() {
            return self.create(session, server, draft, held, directory, created, now);
        }
        self.starts.insert(session.to_owned(), (server, Start::Mcp { attempt, draft, held, directory, created, waiting: toggling, failed: false, due: now + MCP_SECS }));
        Vec::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn create(&mut self, session: &str, server: ServerKey, draft: Option<String>, held: Option<Held>, directory: String, created: bool, now: f64) -> Vec<Effect> {
        self.starts.insert(
            session.to_owned(),
            (server, Start::Creating { directory: directory.clone(), draft, created, held: held.clone(), reconcile: Reconcile::Idle, due: now + SESSION_SECS }),
        );
        vec![Effect::Create { directory, held }]
    }
}
