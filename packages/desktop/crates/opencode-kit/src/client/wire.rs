//! What goes over the connection's channels: reads asked of the fetch thread (`Request`),
//! writes for the write thread (`Write`), and what comes back to the app (`Incoming`).

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::Value;

use super::Prompt;
use crate::model::{self, Delivery, EnvSecretScope, Message, ModelRef, Pending, SessionInfo};
use crate::wire_error::WireError;

/// Wire `eventLocation` payload (`packages/schema/src/location.ts:9-12`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventLocation {
    pub directory: String,
    pub workspace_id: Option<String>,
}

impl EventLocation {
    pub fn heap_bytes(&self) -> usize {
        self.directory
            .capacity()
            .saturating_add(self.workspace_id.as_ref().map_or(0, String::capacity))
    }

    fn to_value(&self) -> Value {
        let mut loc = serde_json::Map::with_capacity(1 + usize::from(self.workspace_id.is_some()));
        loc.insert("directory".to_owned(), Value::String(self.directory.clone()));
        if let Some(ws) = &self.workspace_id {
            loc.insert("workspaceID".to_owned(), Value::String(ws.clone()));
        }
        Value::Object(loc)
    }
}

/// Hot SSE delta stream kind decoded without a `serde_json::Value` DOM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaKind {
    Text,
    Reasoning,
}

impl DeltaKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "session.text.delta",
            Self::Reasoning => "session.reasoning.delta",
        }
    }

    #[inline]
    pub const fn is_text(self) -> bool {
        matches!(self, Self::Text)
    }
}

/// Zero-DOM `session.text.delta` / `session.reasoning.delta` SSE frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamDelta {
    pub kind: DeltaKind,
    pub session_id: String,
    pub assistant_message_id: String,
    pub ordinal: Option<u64>,
    pub part_id: Option<String>,
    pub delta: String,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
}

impl StreamDelta {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        self.kind.as_str()
    }

    /// Materializes the exact wire JSON `data` object lazily for subscribing plugins or fixtures.
    pub fn to_value(&self) -> Value {
        let cap = 3
            + usize::from(self.ordinal.is_some())
            + usize::from(self.part_id.is_some())
            + usize::from(self.location.is_some())
            + usize::from(self.hub_at_us.is_some());
        let mut map = serde_json::Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        if let Some(ord) = self.ordinal {
            map.insert("ordinal".to_owned(), Value::Number(ord.into()));
        }
        if let Some(pid) = &self.part_id {
            map.insert("partID".to_owned(), Value::String(pid.clone()));
        }
        map.insert("delta".to_owned(), Value::String(self.delta.clone()));
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        if let Some(hub_at) = self.hub_at_us {
            map.insert(super::hub::HUB_AT.to_owned(), hub_at.into());
        }
        Value::Object(map)
    }

    pub fn heap_bytes(&self) -> usize {
        self.session_id
            .capacity()
            .saturating_add(self.assistant_message_id.capacity())
            .saturating_add(self.part_id.as_ref().map_or(0, String::capacity))
            .saturating_add(self.delta.capacity())
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
    }
}

/// Zero-DOM `session.step.streamed` SSE frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamStep {
    pub session_id: String,
    pub assistant_message_id: String,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
}

impl StreamStep {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        "session.step.streamed"
    }

    /// Materializes the exact wire JSON `data` object lazily for subscribing plugins or fixtures.
    pub fn to_value(&self) -> Value {
        let cap = 2
            + usize::from(self.location.is_some())
            + usize::from(self.hub_at_us.is_some());
        let mut map = serde_json::Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        if let Some(hub_at) = self.hub_at_us {
            map.insert(super::hub::HUB_AT.to_owned(), hub_at.into());
        }
        Value::Object(map)
    }

    pub fn heap_bytes(&self) -> usize {
        self.session_id
            .capacity()
            .saturating_add(self.assistant_message_id.capacity())
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
    }
}

/// Worker-prepared SSE `session.tool.called` / `session.tool.success` / `session.tool.failed`
/// event carrying pre-scanned summaries, pre-compressed `ColdStr` fields, and parsed
/// `Vec<Attachment>` so the UI thread installs `ToolPayload` in O(1) without `Value` DOMs or
/// UI-thread compression.
pub struct PreparedToolEvent {
    pub session_id: String,
    pub assistant_message_id: String,
    pub id: String,
    pub location: Option<EventLocation>,
    /// Lossless original wire JSON `"data"` slice preserved for lazy materialization when a
    /// running/dormant plugin or fixture recorder subscribes; dropped immediately when unused.
    pub raw_data: Option<Arc<str>>,
    pub payload: model::PreparedToolPayload,
}

impl PreparedToolEvent {
    #[inline]
    pub fn event_type(&self) -> &'static str {
        self.payload.event_type()
    }

    /// Builds the minimal JSON `data` object needed by UI-thread event reactions (`agent_rows`,
    /// `speech`, `files::watch`, `react_live`) without decompressing large `ColdStr` payloads.
    pub fn lightweight_event_data(&self) -> Value {
        let mut map = serde_json::Map::with_capacity(6);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        map.insert("id".to_owned(), Value::String(self.id.clone()));
        if let Some(name) = self.payload.wire_name() {
            map.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        match &self.payload {
            model::PreparedToolPayload::Called(called) => {
                let input = called.lightweight_input_value();
                if !input.is_null() {
                    map.insert("input".to_owned(), input);
                }
            }
            model::PreparedToolPayload::Finished(finish) => {
                if finish.ok && finish.mutates_files_meta {
                    let mut meta = serde_json::Map::with_capacity(1);
                    meta.insert("filediff".to_owned(), Value::Object(serde_json::Map::new()));
                    map.insert("metadata".to_owned(), Value::Object(meta));
                }
            }
        }
        Value::Object(map)
    }

    /// Lazily materializes the exact lossless wire JSON `data` object (plus `eventLocation`)
    /// from `raw_data` only when a subscribing plugin or fixture recorder listens.
    pub fn materialize_full_data(&self) -> Option<Value> {
        let raw = self.raw_data.as_deref()?;
        let mut val = crate::json::from_str::<Value>(raw).ok()?;
        if let Some(loc) = &self.location
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert("eventLocation".to_owned(), loc.to_value());
        }
        Some(val)
    }

    /// Deduplicated heap bytes owned by `arc` across queues and multi-window `Heard` buffers.
    pub fn heap_bytes_dedup(arc: &Arc<Self>, seen: &mut HashSet<usize>) -> usize {
        if !seen.insert(Arc::as_ptr(arc) as usize) {
            return 0;
        }
        let raw_bytes = arc.raw_data.as_ref().map_or(0, |r| {
            if seen.insert(Arc::as_ptr(r).cast::<()>() as usize) {
                r.len()
            } else {
                0
            }
        });
        std::mem::size_of::<Self>()
            .saturating_add(arc.session_id.capacity())
            .saturating_add(arc.assistant_message_id.capacity())
            .saturating_add(arc.id.capacity())
            .saturating_add(arc.location.as_ref().map_or(0, EventLocation::heap_bytes))
            .saturating_add(raw_bytes)
            .saturating_add(arc.payload.heap_bytes())
    }
}

/// Outcome of `GET /api/experimental/flag` (`packages/client/src/solid/data.ts:244-252`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlagsOutcome {
    /// Server returned resolved flags (plus optional canonical `location.directory`).
    Loaded { canonical: Option<String>, flags: std::collections::BTreeMap<String, bool> },
    /// Older server answered 404/405/501 without `LocationNotFoundError`: every flag is off.
    Unsupported,
    /// Transient transport/5xx/malformed/location error: caller should retry rather than cache empty.
    Failed,
}

#[derive(Clone)]
pub enum Incoming {
    Sessions { sessions: Vec<SessionInfo>, epoch: u64 },
    Info(SessionInfo),
    LookupMissing(String),
    Inbox { session: String, since: u64, result: Result<Vec<Value>, WireError> },
    /// Every worktree, and those of them OpenCode made (`managed`).
    Worktrees { project: String, directories: Vec<String>, managed: Vec<String> },
    Branches { directory: String, search: String, result: Result<Vec<String>, WireError> },
    InterruptAcknowledged { session: String, attempt: u32, interrupted: bool },
    WorktreeCreated { project: String },
    RequestReplied(String),
    /// Outcome of saving an environment secret and replying to its `env-secret` form.
    SecretFormSettled { form: String, name: String, error: Option<WireError> },
    PromptAccepted { session: String, id: String },
    /// Every direct subagent session of `parent` (the reply to `Request::Children`).
    Children { parent: String, sessions: Vec<SessionInfo> },
    Messages { session: String, messages: Vec<Message> },
    Event { ty: String, data: Value },
    /// Zero-DOM `session.text.delta` / `session.reasoning.delta` SSE fast path.
    Delta(StreamDelta),
    /// Zero-DOM `session.step.streamed` SSE fast path.
    StepStreamed(StreamStep),
    /// Zero-DOM `session.tool.progress` SSE fast path carrying raw JSON `metadata` in one
    /// contiguous `Arc<str>` alongside its event-owned pre-scanned `PreparedToolProgress`
    /// (coalesced and dropped together with zero global cache retention).
    ToolProgress {
        session_id: String,
        assistant_message_id: String,
        id: String,
        location: Option<EventLocation>,
        raw_metadata: Arc<str>,
        prepared: Option<Arc<model::PreparedToolProgress>>,
    },
    /// Worker-prepared `session.tool.called` / `session.tool.success` / `session.tool.failed`
    /// SSE fast path with pre-scanned summaries and pre-compressed `ColdStr` payloads.
    ToolEvent(Arc<PreparedToolEvent>),
    /// A line for the debug bar or a toast that isn't a failure (`Saved session to …`).
    Status(String),
    /// The event stream dropped, or failed to open, with what it failed with. Its reader tries
    /// again on its own.
    StreamDown(WireError),
    /// After a network change or a wake, the stream's server didn't answer a check
    /// (`streams::verify`): it's offline now, whatever its stream looked like.
    Unanswered(WireError),
    /// A read or write that failed, as the client knows it: the call and what answered, typed.
    /// The UI builds what it says from this, never from text.
    Failed(WireError),
    /// A prompt write (`Write::Send`, `SendFromRevert`, `StartAs`) that failed,
    /// with the id the prompt was sent under and its error.
    SendFailed { session: String, id: String, error: WireError },
    /// A rename, delete, archive or restore this window sent (`client.session.write`'s `data`),
    /// and its error when it failed.
    SessionWrite { data: Value, error: Option<WireError> },
    /// A session's open permission requests and forms, reported separately so a transient HTTP
    /// error on one endpoint never prunes cached items, tagged with the fetch's `epoch` so a
    /// delayed snapshot never drops a request that arrived over SSE while the GET was in flight.
    Pending {
        session: String,
        directory: Option<String>,
        epoch: u64,
        permissions: Result<Vec<Pending>, WireError>,
        forms: Result<Vec<Pending>, WireError>,
    },
    /// A session this app just created (its first prompt is already sent).
    Created(SessionInfo),
    /// The event stream is back after a drop: anything may have changed in the gap.
    Reconnected,
    /// The event stream opened for the first time (`server.connected`): the server is alive for as
    /// long as it stays up, so its health needn't be polled.
    Opened,
    /// The sessions running right now (the reply to `Request::Active`).
    Active { ids: Vec<String>, epoch: u64 },
    /// `Request::Active` failed; the app keeps its unsettled-turn fallback and retries with backoff.
    ActiveFailed(WireError),
    /// The server's project list (`/api/project`).
    Projects(Vec<model::Project>),
    /// The folder the server was started in, its default location (the reply to
    /// `Request::DefaultDirectory`).
    DefaultDirectory(String),
    /// Resolved UI feature flags for `directory` (the reply to `Request::Flags`).
    /// `req` is the id the request carried.
    Flags { directory: Option<String>, req: u64, outcome: FlagsOutcome },
    /// A folder resolved and registered as a project (`Write::OpenProject`), carrying the
    /// originally `requested` directory so symlink/subfolder replies still correlate cleanly, with
    /// the updated project list and, when `start_session` was set, the new session opened in it.
    ProjectOpened { requested: String, location: model::LocationInfo, projects: Vec<model::Project>, session: Option<SessionInfo> },
    /// `Write::OpenProject` failed for `directory`, carrying the typed error for normal failure
    /// reporting while letting Home settle the matching `Adding::Waiting` attempt cleanly.
    ProjectOpenFailed { directory: String, error: WireError },
    /// A `Write::Tracked` write's outcome, under the ticket it was sent with: `Ok(Some(session))`
    /// for a fork (the session it made), `Ok(None)` for any other write, or the raw error.
    Settled { ticket: Ticket, result: Result<Option<SessionInfo>, WireError> },
    /// Fail-open new-session start gate: emitted on the owning `Server`'s write thread right after
    /// `POST /api/session` succeeds and before `POST /prompt`. Dropping or sending on `release`
    /// immediately wakes the worker (which also times out fail-open after `PROMPT_GATE_TIMEOUT_MS`).
    #[cfg(not(target_arch = "wasm32"))]
    PromptGate { session: String, directory: String, release: std::sync::mpsc::Sender<()> },
}

impl Incoming {
    /// Approximate heap bytes owned by this queued stream message, deduplicating shared `Arc`
    /// payloads against `seen` so multi-subscriber/multi-window queues never double-count.
    pub fn heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        match self {
            Self::ToolProgress {
                session_id,
                assistant_message_id,
                id,
                location,
                raw_metadata,
                prepared,
            } => {
                let meta = if seen.insert(Arc::as_ptr(raw_metadata).cast::<()>() as usize) {
                    raw_metadata.len()
                } else {
                    0
                };
                let prep = prepared.as_ref().map_or(0, |p| {
                    if seen.insert(Arc::as_ptr(p) as usize) {
                        std::mem::size_of::<model::PreparedToolProgress>()
                            .saturating_add(p.heap_bytes())
                    } else {
                        0
                    }
                });
                session_id
                    .capacity()
                    .saturating_add(assistant_message_id.capacity())
                    .saturating_add(id.capacity())
                    .saturating_add(location.as_ref().map_or(0, EventLocation::heap_bytes))
                    .saturating_add(meta)
                    .saturating_add(prep)
            }
            Self::Delta(delta) => delta.heap_bytes(),
            Self::StepStreamed(step) => step.heap_bytes(),
            Self::ToolEvent(ev) => PreparedToolEvent::heap_bytes_dedup(ev, seen),
            Self::Event { ty, data } => {
                ty.capacity().saturating_add(crate::json::value_heap_bytes_capped(data, 65_536))
            }
            Self::Status(s) | Self::LookupMissing(s) | Self::RequestReplied(s) | Self::DefaultDirectory(s) => {
                s.capacity()
            }
            Self::SessionWrite { data, .. } => crate::json::value_heap_bytes_capped(data, 65_536),
            Self::Inbox { session, result, .. } => {
                let payload = match result {
                    Ok(items) => items
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Value>())
                        .saturating_add(
                            items
                                .iter()
                                .fold(0usize, |a, v| a.saturating_add(crate::json::value_heap_bytes_capped(v, 4096))),
                        ),
                    Err(e) => e.path.capacity(),
                };
                session.capacity().saturating_add(payload)
            }
            _ => 0,
        }
    }
}

/// Which machine asked for a tracked write, for which session, at which attempt: the write's
/// `Incoming::Settled` comes back with it, so a result for an attempt that is no longer current
/// is dropped by the machine rather than parsed out of an error string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub kind: TicketKind,
    pub session: String,
    pub attempt: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketKind {
    /// `Write::Interrupt` from Stop.
    Stop,
    /// A rewind, undo or redo (`RevertStage`, `RevertClear`).
    Revert,
    /// `Write::Fork`.
    Fork,
    /// A queued or pending prompt's steer, move, removal or undo (`Deliver`, `Cancel`).
    Inbox,
    /// `Write::View`, reporting a session viewed.
    View,
    /// `Write::TakeBack`, after a Stop that came before the model answered.
    TakeBack,
}

pub enum Request {
    Session(String),
    Sessions { epoch: u64 },
    /// The server's project list (`/api/project`).
    Projects,
    /// The server's default location (`GET /api/location` with no directory), replied as
    /// `Incoming::DefaultDirectory`; a failed read stays quiet.
    DefaultDirectory,
    /// Resolved UI feature flags for `directory` (`GET /api/experimental/flag`,
    /// `packages/protocol/src/groups/flag.ts`), replied as `Incoming::Flags`.
    /// `req` identifies the request, so overlapping fetches for one directory stay apart.
    Flags { directory: Option<String>, req: u64 },
    /// One session's info (`time.idle`/`time.viewed` after it finishes or someone views it).
    Info(String),
    /// [`Request::Info`] for a session named in a message, which may not exist: replied as
    /// `Incoming::Info`, or `Incoming::LookupMissing` when the server can't give it.
    Lookup(String),
    Pending { session: String, directory: Option<String>, epoch: u64 },
    /// A session's undelivered items (`Incoming::Inbox`), stamped with the inbox's start revision.
    Inbox { session: String, since: u64 },
    /// Which sessions are running (`/api/session/active`).
    Active { epoch: u64 },
    /// A project's worktree inventory (`GET /api/worktree?projectID=`), the project's `root`
    /// left out (`Incoming::Worktrees`).
    Worktrees { project: String, root: String },
    /// The branches at `directory` matching `search` (`GET /api/vcs/branch`, 50 at most). The
    /// reply is `Incoming::Branches`.
    Branches { directory: String, search: String },
    /// Every direct subagent session of a session, page after page (`GET /api/session?parentID=`,
    /// as Desktop's `listChildren`), replied as `Incoming::Children`: a root's cost counts them.
    Children(String),
}

pub enum Write {
    Prompt { session: String, text: String },
    /// A permission's reply. Once the server takes it, `Incoming::RequestReplied`
    /// follows (also for `Form` and
    /// `CancelForm`, with the form's id); a failure reports `Incoming::Status`.
    Permission { session: String, request: String, decision: String },
    Form { session: String, form: String, answer: Value, directory: Option<String> },
    CancelForm { session: String, form: String, directory: Option<String> },
    /// Stores a write-only environment secret via `PUT /api/experimental/secret` and replies
    /// `{ status: "saved", scope }` to the waiting `env-secret` form without ever putting the
    /// secret value in the form reply or any event.
    SaveSecretForm {
        name: String,
        value: String,
        scope: EnvSecretScope,
        project_id: Option<String>,
        session: String,
        form: String,
        directory: Option<String>,
    },
    /// Stop: interrupts the session's run, which goes on with the steers waiting
    /// (`Server::stop`). `Incoming::InterruptAcknowledged` follows.
    Interrupt(String),
    /// A new session in `directory`, then `text` as its first prompt.
    Create { directory: String, text: String },
    /// `Prompt` with its client id and files.
    Send { session: String, prompt: Prompt },

    /// `Create` with a full first prompt.
    Start { directory: String, prompt: Prompt },
    /// `Start` under an id the app chose (`session_id`), so it can show the session before the
    /// server has it: one create carrying the prompt's agent and model, then the prompt.
    /// `Incoming::Created` follows once both land. Failure reports `Incoming::SendFailed`
    /// with the prompt's id; ambiguous replies leave the session intact for a receipt check.
    StartAs { session: String, directory: String, prompt: Prompt },
    /// Withdraws an undelivered prompt (`DELETE /api/session/:id/inbox/:item`).
    Cancel { session: String, item: String },
    /// Moves an undelivered prompt between the queue and steering (`PATCH …/inbox/:item`).
    Deliver { session: String, item: String, delivery: Delivery },
    /// Runs one shell command in the session's directory (`POST …/shell`).
    Shell { session: String, id: Option<String>, command: String },
    /// Renames a session (`PATCH /api/session/:id`, as Desktop's `session.update`).
    Rename { session: String, title: String },
    /// Deletes a session and its subagents (`DELETE /api/session/:id`).
    Delete(String),
    /// Archives a session (`PATCH /api/session/:id` with `{ archived: true }`).
    Archive(String),
    /// Brings an archived session back (`PATCH /api/session/:id` with `{ archived: false }`).
    Unarchive(String),
    /// Marks a session read up to its `idle` (`POST /api/session/:id/view`).
    View { session: String, idle: i64 },
    /// Replaces a session's `metadata` (`PATCH /api/session/:id`).
    Metadata { session: String, metadata: Value },
    /// Moves the session's blocking shells and subagents to the background (`POST …/background`).
    /// `quiet` drops a failure rather than reporting it, as a steer's move does.
    Background { session: String, quiet: bool },
    /// Summarizes the session to shrink its context (`POST …/compact`, Desktop's Compact session;
    /// `packages/app/src/session/commands/use-session-commands.tsx:256-261`,
    /// `packages/client/src/solid/data.ts:1948-1972`): switches to the selected composer `model`
    /// first when present, then submits `{ "id": id }`.
    Compact { session: String, id: String, model: Option<ModelRef> },
    /// Rebuilds every location from its config (`POST /api/location/reload`, Desktop's `/reload`).
    Reload,
    /// Resolves `directory` (`/api/location`, registering its project on the server), reloads
    /// `/api/project`, and when `start_session` is set creates a session in `directory`.
    OpenProject { directory: String, start_session: bool },
    /// Stages a revert to `message` (`POST /api/session/:id/revert/stage`), settling active work
    /// first (`interrupt` + `wait`) when `settle` is true, as Desktop's `revert.stage` does.
    RevertStage { session: String, message: String, settle: bool },
    /// Clears a staged revert (`DELETE /api/session/:id/revert`), as Desktop's `revert.redo` and
    /// toast `Undo` do.
    RevertClear(String),
    /// Commits a staged revert (`POST /api/session/:id/revert/commit`).
    RevertCommit(String),
    /// Takes the unanswered prompt `message` back after a Stop, as Desktop's `revert.takeBack`
    /// does: waits for the run to settle, stages the revert without its files, commits it.
    TakeBack { session: String, message: String },
    /// Sends `prompt` while `session` has a staged revert, committing the revert after the agent
    /// switch and before the model switch and admission, as Desktop's `composer/submit.ts` does.
    SendFromRevert { session: String, prompt: Prompt },
    /// Forks `session` before `before` (`POST /api/session/:id/fork`); tracked, it settles with
    /// the session it made.
    Fork { session: String, before: Option<String> },
    /// `write`, whose outcome comes back as `Incoming::Settled` under `ticket`, success or not
    /// (no `Incoming::Status` for its failure).
    Tracked { ticket: Ticket, write: Box<Write> },
    /// `write` (a prompt's), held on the write lane until `gate` says the outbox row that keeps it
    /// is durable. The lane makes the request meanwhile (reads only, nothing changes on the
    /// server), sends it on `true` and drops it on `false` (the app hears why from its storage).
    #[cfg(not(target_arch = "wasm32"))]
    Gated { gate: std::sync::mpsc::Receiver<bool>, write: Box<Write> },
    /// `StartAs` in a new worktree of `project` (Desktop's `createWorktree`): `POST /api/worktree`
    /// from the checkout `from`, on `branch` or its current one, then the session in the
    /// worktree it made. `Incoming::WorktreeCreated` follows the worktree, then
    /// `Incoming::Created`; a failure reports `Incoming::SendFailed` with the prompt's id.
    StartInNewWorktree { session: String, project: String, from: String, branch: Option<String>, prompt: Prompt },
}

/// Ordering lane for a [`Write`] (`worker.rs`):
/// - `Session(id)`: ordered per-session mutations (prompts, shells, creates, reverts, forks, inbox,
///   metadata), keeping shells and prompts in Enter-press order (`packages/app/src/composer/submit.ts`).
/// - `Control(id)`: urgent control replies (`Interrupt`, `Background`, `Permission`, `Form`,
///   `CancelForm`) that must never queue behind long-running shell/command executions.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum WriteLane {
    Session(Option<String>),
    Control(String),
}

impl Write {
    /// The ordering lane, including writes held for durable storage or tracked by a caller.
    /// Session-less operations keep their own serial lane.
    pub(super) fn lane(&self) -> WriteLane {
        match self {
            Self::Interrupt(session)
            | Self::Background { session, .. }
            | Self::Permission { session, .. }
            | Self::Form { session, .. }
            | Self::CancelForm { session, .. }
            | Self::SaveSecretForm { session, .. } => WriteLane::Control(session.clone()),
            Self::Tracked { write, .. } => write.lane(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Gated { write, .. } => write.lane(),
            _ => WriteLane::Session(self.session().map(str::to_owned)),
        }
    }

    fn session(&self) -> Option<&str> {
        match self {
            Self::Prompt { session, .. } | Self::Permission { session, .. }
            | Self::Form { session, .. } | Self::CancelForm { session, .. }
            | Self::SaveSecretForm { session, .. }
            | Self::Send { session, .. }
            | Self::StartAs { session, .. } | Self::Cancel { session, .. }
            | Self::Deliver { session, .. } | Self::Shell { session, .. }
            | Self::Rename { session, .. } | Self::View { session, .. }
            | Self::Metadata { session, .. } | Self::Background { session, .. }
            | Self::Compact { session, .. }
            | Self::RevertStage { session, .. } | Self::SendFromRevert { session, .. }
            | Self::TakeBack { session, .. }
            | Self::Fork { session, .. } | Self::StartInNewWorktree { session, .. }
            | Self::Interrupt(session) | Self::Delete(session) | Self::Archive(session)
            | Self::Unarchive(session) | Self::RevertClear(session)
            | Self::RevertCommit(session) => Some(session),
            Self::Tracked { write, .. } => write.session(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Gated { write, .. } => write.session(),
            Self::Create { .. } | Self::Start { .. } | Self::Reload | Self::OpenProject { .. } => None,
        }
    }
}
