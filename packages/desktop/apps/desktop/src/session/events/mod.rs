//! Server events in two steps. `apply_shared` changes the server's copy of the session data
//! (`windows::peer`), once per event whichever window polls first, and says what it did
//! ([`Done`]); `react` then runs in every window of the server, the first included, for what
//! each shows and does itself: its view, plugins, notifications and sounds (each claimed
//! once per event, [`Claim`]), its own sends and stops.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use opencode_kit::client::{
    Incoming, Request, StreamDelta, StreamPartLifecycle, StreamStep, StreamUsageUpdated,
};
use opencode_kit::model::Transcript;
use rune::Tx;
use serde_json::Value;

use crate::{App, Route, Source, pickers, servers};

mod adopt;
mod child_summary;
mod edits;
pub mod incoming;
mod invalidate;
mod lifecycle;
mod react;
pub mod stream;
mod tool_progress;

pub(crate) use edits::TranscriptEdits;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tool_progress::PluginWantsStamp;
pub(crate) use tool_progress::{EventDataWants, RawPreparedTool, RawToolProgress};
#[cfg(feature = "perf-monitor")]
pub(crate) use tool_progress::rc_heard_bytes;

/// A stream message after `apply_shared`, for each window's `react`.
pub enum Heard {
    Event(StreamEvent),
    /// Anything else the stream says: it reconnected, or a line about the stream.
    Message(Box<Incoming>),
}

/// Where this poll got the open timeline's geometry. A page wins over stream events in
/// either order: growth opts in a whole stack, not just the row that the stream changed.
#[derive(Default)]
pub(crate) enum TailChange {
    #[default]
    None,
    /// A live delivery. `from` is the delivered row when it left the tray instead of a
    /// Pending row: it grows into the room the tray gives up.
    Live { route: Route, from: Option<String> },
    Page,
}

pub(crate) static TAIL_CHANGE: opencode_kernel::Slot<TailChange> = opencode_kernel::Slot::new();

pub struct StreamEvent {
    pub ty: Cow<'static, str>,
    pub session_id: Box<str>,
    pub hub_at: Option<rune::time::Instant>,
    pub data: Arc<Value>,
    /// Deferred raw `session.tool.progress` payload materialized lazily only on windows that listen.
    pub raw_progress: Option<Box<RawToolProgress>>,
    /// Deferred lossless `session.tool.{called,success,failed}` wire payload materialized lazily
    /// only on windows where a running/dormant plugin or fixture recorder listens.
    pub prepared_tool: Option<Box<RawPreparedTool>>,
    /// Deferred zero-DOM `session.text.delta` / `session.reasoning.delta` payload materialized
    /// lazily only on windows where a running/dormant plugin or fixture recorder listens.
    pub raw_delta: Option<Box<StreamDelta>>,
    /// Deferred zero-DOM `session.step.streamed` payload materialized lazily only on windows where
    /// a running/dormant plugin or fixture recorder listens.
    pub raw_step: Option<Box<StreamStep>>,
    /// Deferred zero-DOM `session.{text,reasoning}.{started,ended}` payload materialized lazily
    /// only on windows where a running/dormant plugin or fixture recorder listens.
    pub raw_part_lifecycle: Option<Box<StreamPartLifecycle>>,
    /// Deferred zero-DOM `session.usage.updated` payload materialized lazily only on windows
    /// where a running/dormant plugin or fixture recorder listens.
    pub raw_usage: Option<Box<StreamUsageUpdated>>,
    pub done: Done,
    /// The notification and the sound the event calls for, which one window posts or plays.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub notice: Cell<Claim>,
    pub sound: Cell<Claim>,
}

/// Whether a window already took what an event calls for once (a notification, a sound). Each
/// window with the session's tab decides; the first to decide yes takes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Claim { #[default] Open, Taken }

impl Claim {
    /// `want`: this window would post it. The next state, and whether this window does.
    pub fn step(self, want: bool) -> (Claim, bool) {
        match (self, want) { (Claim::Open, true) => (Claim::Taken, true), (state, _) => (state, false) }
    }
}

impl StreamEvent {
    /// Whether this window takes `claim` for the event: it would, and no window did yet.
    pub fn take(claim: &Cell<Claim>, want: bool) -> bool {
        let (next, take) = claim.get().step(want);
        claim.set(next);
        take
    }
}

/// What `apply_shared` changed.
#[derive(Default)]
pub struct Done {
    /// Running sessions, idle and busy marks, requests (`apply_status`).
    pub status: bool,
    /// Whether a direct child subagent was running when `session.execution.succeeded` arrived,
    /// snapshotted before later events in the same `peer::heard` batch mutate `self.running`.
    pub running_child: bool,
    pub inbox: bool,
    /// A waiting background notice or queued compaction entered, updated, or left the inbox.
    pub inbox_notice: bool,
    /// The delivered item occupied the queue, not a Pending row in the transcript.
    pub queued_delivery: bool,
    /// Revision immediately after cancelling a queued row, before later events in this batch.
    pub queue_cancel_rev: Option<u64>,
    /// The timeline row and face a queued delivery mounts (`u-{id}`/`u-{id}/bubble`, or
    /// `ui-{id}`/`ui-{id}/attachments` for files alone), read while the inbox still held the
    /// item so the flight and the tray's room hand off to the row that actually mounts.
    pub queued_face: Option<crate::queue::TimelineEnds>,
    /// The delivered item was a Pending steer under the run's tail.
    pub steer_delivery: bool,
    /// A revert's mark moved.
    pub revert: bool,
    pub reread_inbox: bool,
    /// The session's agent or model, archive or metadata.
    pub info: bool,
    /// Only `SessionInfo.cost` changed (`session.usage.updated`).
    pub usage_only: bool,
    /// Selection confirmed by this event, before later events in the batch change it.
    pub selected: Option<Box<pickers::SelectedEvent>>,
    /// The session's transcript.
    pub transcript: bool,
    /// Whether the transcript edit may change a child session's parent-visible card summary.
    pub child_summary: bool,
    pub renamed: bool,
    pub project: bool,
    /// Session and descendant IDs removed by `session.deleted`.
    pub deleted: Vec<String>,
    /// First surviving ancestor of a deleted session, snapshotted before `apply_deleted` prunes `sessions`.
    pub(crate) deleted_parent: Option<String>,
}

/// A session-scoped live event that changes what the open timeline shows, its tail included: a
/// step's words and tools, a run's start and end, a retry, a compaction, the inbox, a prompt, and
/// the notices a turn records (`session.synthetic` among them). Nothing global — another
/// project, a picker's list — opts a tail in.
fn tail_event(ty: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "session.text.", "session.reasoning.", "session.tool.", "session.shell.",
        "session.step.", "session.execution.", "session.compaction.", "session.inbox.",
    ];
    PREFIXES.iter().any(|p| ty.starts_with(p))
        || matches!(ty, "session.retry.scheduled" | "session.user.message" | "session.prompted")
        || opencode_kit::model::is_notice_event(ty)
}

fn animates_transcript(ty: &str) -> bool {
    opencode_kit::model::is_notice_event(ty)
        || ty.starts_with("session.compaction.")
        || matches!(
            ty,
            "session.text.started" | "session.text.delta" | "session.text.ended"
                | "session.reasoning.started" | "session.reasoning.delta" | "session.reasoning.ended"
                | "session.tool.input.started" | "session.tool.called" | "session.tool.progress" | "session.tool.success" | "session.tool.failed"
                | "session.shell.started" | "session.shell.ended" | "session.step.failed"
        )
}

fn is_execution_ended(ty: &str) -> bool {
    matches!(ty, "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted")
}

fn is_shutdown_interrupt(ty: &str, data: &Value) -> bool {
    ty == "session.execution.interrupted" && data["reason"] == "shutdown"
}

fn event_ms(data: &Value, fallback: i64) -> i64 { data["eventCreated"].as_i64().unwrap_or(fallback) }

fn reply_request_id<'a>(ty: &str, data: &'a Value) -> &'a str {
    (if ty == "permission.replied" { &data["requestID"] } else { &data["id"] }).as_str().unwrap_or("")
}

impl App {
    /// A stream message into the server's copy for this window alone (fixtures, direct replies).
    pub(crate) fn apply_shared(&mut self, m: Incoming) -> Heard {
        let keep = self.event_data_wants_cached();
        self.apply_shared_for_peer(m, keep)
    }

    /// A stream message into the server's copy, once (`windows::peer::heard`), retaining compact
    /// deferred payloads for zero-DOM events only when at least one peer window listens.
    pub(crate) fn apply_shared_for_peer(&mut self, m: Incoming, keep: EventDataWants) -> Heard {
        match m {
            Incoming::Delta(delta) => self.apply_delta_shared(delta, keep.delta_data),
            Incoming::StepStreamed(step) => self.apply_step_streamed_shared(step, keep.step_data),
            Incoming::PartLifecycle(lc) => {
                self.apply_part_lifecycle_shared(lc, keep.part_lifecycle_data)
            }
            Incoming::UsageUpdated(usage) => {
                self.apply_usage_updated_shared(usage, keep.usage_data)
            }
            Incoming::ToolProgress {
                session_id,
                assistant_message_id,
                id,
                location,
                raw_metadata,
                prepared,
            } => self.apply_tool_progress_shared(
                session_id,
                assistant_message_id,
                id,
                location,
                raw_metadata,
                prepared,
                keep.tool_progress_meta,
            ),
            Incoming::ToolEvent(ev) => self.apply_tool_event_shared(ev, keep.tool_event_data),
            Incoming::Event { ty, mut data } => {
                let done = self.apply_event_shared(&ty, &data);
                if ty == "session.tool.progress" {
                    tool_progress::strip_tool_progress_metadata(&mut data, keep.tool_progress_meta);
                }
                let session_id = Box::from(data["sessionID"].as_str().unwrap_or(""));
                let hub_at = (ty == "session.text.delta")
                    .then(|| opencode_kit::client::heard_at(&data))
                    .flatten();
                Heard::Event(StreamEvent {
                    ty: Cow::Owned(ty),
                    session_id,
                    hub_at,
                    data: Arc::new(data),
                    raw_progress: None,
                    prepared_tool: None,
                    raw_delta: None,
                    raw_step: None,
                    raw_part_lifecycle: None,
                    raw_usage: None,
                    done,
                    notice: Cell::default(),
                    sound: Cell::default(),
                })
            }
            Incoming::Opened => {
                crate::reconnect::request_active(self, false);
                crate::reconnect::request_shared(self, false);
                Heard::Message(Box::new(Incoming::Opened))
            }
            // Arm per-server stream gaps before any post-resync delta in the same batch is applied
            // (crucial when deliberate lifecycle resyncs reopen at 0 ms without `Incoming::StreamDown`).
            Incoming::Reconnected => {
                crate::reconnect::arm_stream_gaps(self);
                self.resync_shared();
                Heard::Message(Box::new(Incoming::Reconnected))
            }
            other => Heard::Message(Box::new(other)),
        }
    }

    /// An event this window alone hears (e.g. fixture playback): both steps here.
    #[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
    pub(crate) fn apply_event(&mut self, ty: &str, data: &Value) -> bool {
        let Heard::Event(e) = self.apply_shared(Incoming::Event { ty: ty.to_owned(), data: data.clone() }) else { return false };
        self.react(&e)
    }

    /// Only live deliveries opt in, never a history page, replay on open, or reconnect read.
    pub(crate) fn live_event(&mut self, ty: String, data: Value, tx: &mut Tx) -> bool {
        let Heard::Event(e) = self.apply_shared(Incoming::Event { ty, data }) else { return false };
        self.react_live(&e, tx)
    }

    fn apply_transcript_event(&mut self, ty: &str, data: &Value, sid: &str, now: i64) -> (bool, bool) {
        let is_running = rune::Tracked::untracked(&self.running).contains(sid);
        let Some(((applied, reread, structural), child_summary)) = self.transcript_edits.edit_event_with_gap(&mut self.transcripts, sid, ty, data, is_running, |t, gapped| {
            let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
            let (dirty, reread) = match gapped {
                Some(gapped) => t.apply_caught_from(ty, data, now, gapped),
                None => (t.apply_from(ty, data, now), false),
            };
            let structural = t.messages.len() != len_before || t.cold_chunks().len() != cold_before;
            (dirty, (dirty.is_some(), reread, structural))
        }) else {
            return (false, false);
        };
        if reread { self.reload_session(sid); }
        let child_summary = child_summary && (ty != "session.tool.progress" || structural);
        (applied, child_summary)
    }

    fn apply_event_shared(&mut self, ty: &str, data: &Value) -> Done {
        let sid = data["sessionID"].as_str().unwrap_or("");
        let now = *self.now_ms;
        if matches!(
            ty,
            "session.text.delta"
                | "session.reasoning.delta"
                | "session.step.streamed"
                | "session.tool.progress"
        ) {
            let (transcript, child_summary) = self.apply_transcript_event(ty, data, sid, now);
            return Done { transcript, child_summary, ..Done::default() };
        }
        if ty == "session.usage.updated" {
            return Done { usage_only: self.usage_updated(sid, data["cost"].as_f64()), ..Done::default() };
        }
        let running_child = ty == "session.execution.succeeded" && self.has_running_child(sid);
        let mut done = Done { status: self.apply_status(ty, data, sid), running_child, ..Done::default() };
        if ty.starts_with("session.inbox.") && !sid.is_empty() {
            let in_inbox = |inboxes: &HashMap<String, opencode_kit::model::Inbox>, of: fn(&opencode_kit::model::Inbox, &str) -> bool| {
                data["inboxID"].as_str().is_some_and(|id| inboxes.get(sid).is_some_and(|i| of(i, id)))
            };
            let waiting = |i: &opencode_kit::model::Inbox, id: &str| i.waiting_notices().any(|n| n.id == id) || i.compaction.as_deref() == Some(id);
            let delivered = |of: fn(&opencode_kit::model::Inbox, &str) -> bool| ty == "session.inbox.delivered" && in_inbox(&self.inboxes, of);
            let queued = |i: &opencode_kit::model::Inbox, id: &str| i.queued().any(|item| item.id == id);
            done.queued_delivery = delivered(queued);
            let cancelled = ty == "session.inbox.cancelled" && in_inbox(&self.inboxes, queued);
            if done.queued_delivery && let Some(id) = data["inboxID"].as_str() {
                let item = self.inboxes.get(sid).and_then(|i| i.items.iter().find(|i| i.id == id));
                done.queued_face = item.and_then(crate::queue::delivered_ends);
            }
            done.steer_delivery = delivered(|i, id| i.steering().any(|item| item.id == id));
            let compaction_delivery = delivered(|i, id| i.compaction.as_deref() == Some(id));
            let had_waiting = in_inbox(&self.inboxes, waiting);
            done.inbox = self.apply_inbox(ty, data, sid);
            if cancelled && done.inbox {
                done.queue_cancel_rev = self.inboxes.get(sid).map(|i| i.revision());
            }
            done.inbox_notice = done.inbox && (had_waiting || in_inbox(&self.inboxes, waiting));
            self.prune_empty_inbox(sid);
            if done.steer_delivery || done.queued_delivery || compaction_delivery {
                done.status |= self.resume_delivery(sid, data["inboxID"].as_str(), now);
            }
            if ty == "session.inbox.delivered" && let Some(id) = data["inboxID"].as_str().filter(|id| !id.is_empty()) {
                crate::stop::send_settled(self, sid, id);
            } else if ty == "session.inbox.cancelled" && let Some(id) = data["inboxID"].as_str().filter(|id| !id.is_empty()) {
                if crate::stop::drop_cancelled_idle_send(self, sid, id) {
                    done.transcript = true;
                    done.inbox = true;
                }
                crate::stop::send_failed(self, sid, id);
            } else if ty == "session.inbox.enqueued"
                && data["item"]["type"] == "user"
                && let Some(id) = data["inboxID"].as_str().filter(|id| !id.is_empty())
            {
                crate::stop::note_idle_send_accepted(self, sid, id);
            }
        }
        if ty.starts_with("session.revert.") && !sid.is_empty() { (done.revert, done.reread_inbox) = self.apply_revert(ty, data, sid); }
        done.selected = self.apply_selected(ty, data, sid);
        done.info = done.selected.as_ref().is_some_and(|s| s.has_durable) | self.apply_created(ty, data, sid, now) | self.apply_archive(ty, data, sid);
        if ty == "session.deleted" && !sid.is_empty() {
            if rune::Tracked::untracked(&self.stops).has(sid)
                || rune::Tracked::untracked(&self.stops).has_idle_send(sid, None)
            {
                self.stops.clear_idle_send(sid, None);
                self.stops.forget(sid);
            }
            let (removed, deleted, deleted_parent) = self.apply_deleted(sid);
            (done.info, done.deleted, done.deleted_parent) = (done.info | removed, deleted, deleted_parent);
        }
        if Transcript::may_apply(ty) {
            (done.transcript, done.child_summary) = self.apply_transcript_event(ty, data, sid, now);
        }
        // An echo can land before its inbox delivery: drop its inbox entry so it never mounts twice,
        // and fly a queued delivery once from its strip row instead of replaying on the late delivery.
        if done.transcript
            && matches!(ty, "session.user.message" | "session.prompted")
            && let Some(id) = data["messageID"].as_str()
            && let Some(item) = crate::queue::prompt_delivered(self, sid, id)
        {
            self.prune_empty_inbox(sid);
            done.inbox = true;
            match item.delivery {
                opencode_kit::model::Delivery::Queue => {
                    // `apply_transcript_event` mounted `Message::User` from wire `data["text"]`
                    // (non-blank on path-attachment prompts even when `item.text` is empty).
                    let has_words = data["text"].as_str().is_some_and(|t| !t.trim().is_empty());
                    done.queued_delivery = true;
                    done.queued_face = crate::queue::ends_for(&item.id, has_words, !item.files.is_empty());
                }
                opencode_kit::model::Delivery::Steer => done.steer_delivery = true,
            }
        }
        if !sid.is_empty()
            && (done.transcript || !rune::Tracked::untracked(&self.transcripts).contains_key(sid))
            && matches!(ty, "session.user.message" | "session.prompted" | "session.compaction.started" | "session.shell.started")
        {
            done.status |= self.resume_delivery(sid, data["messageID"].as_str(), now);
        }
        if !sid.is_empty()
            && matches!(ty, "session.user.message" | "session.prompted")
            && let Some(id) = data["messageID"].as_str().filter(|id| !id.is_empty())
        {
            crate::stop::send_settled(self, sid, id);
        }
        if ty == "session.renamed" && let Some(title) = data["title"].as_str() && let Some(idx) = self.session_index(sid)
            && rune::Tracked::untracked(&self.sessions)[idx].title.as_ref() != title
        {
            self.write_session_meta_at(idx, |s| s.title = Box::from(title));
            done.renamed = true;
        }
        // The session runs in another folder now, and maybe another project (`session.moved` in
        // `packages/client/src/solid/data.ts`): its header, its panels and its location card follow.
        if ty == "session.moved" && let Some(directory) = data["location"]["directory"].as_str() && let Some(idx) = self.session_index(sid) {
            let cur = &rune::Tracked::untracked(&self.sessions)[idx];
            let (dir_diff, proj) = (cur.directory != directory, data["projectID"].as_str().filter(|p| !p.is_empty() && *p != cur.project));
            let workspace = data["location"]["workspaceID"].as_str();
            if cur.workspace_id() != workspace {
                self.sessions[idx].set_workspace_id(workspace.map(Box::from));
                done.info = true;
            }
            if dir_diff { self.sessions[idx].directory = opencode_kit::model::intern_directory(directory); done.info = true; }
            if let Some(project) = proj { self.sessions[idx].project = opencode_kit::model::intern_project(project); done.info = true; }
        }
        // A desktop attached to the session's browser, or the last one let it go (`data.ts`).
        if ty == "session.permissions" && let Some(idx) = self.session_index(sid) {
            let next = opencode_kit::model::BrowserGrant::of(&data["permissions"]);
            if rune::Tracked::untracked(&self.sessions)[idx].browser != next { self.write_session_meta_at(idx, |s| s.browser = next); }
        }
        if crate::recent_page::reloads_on(ty, data) { self.schedule_recent_reload(); }
        // A fork is a new root (`projectFork`, `packages/core/src/session/projector.ts`, stores no
        // parent; `parentID` names the source), so it lands like a root `session.created`, through
        // the Recent reload. This window's own fork lands through `fork::settled` instead.
        if ty == "session.forked" && !sid.is_empty() && self.session_index(sid).is_none() {
            let source = data["parentID"].as_str();
            let own = self.kernel.slots.try_untracked(&crate::fork::FORK).and_then(|f| f.forking_session());
            if source.is_none() || own != source { self.schedule_recent_reload(); }
        }
        if ty == "worktree.resolved" && self.apply_worktree_resolved(data) {
            done.info = true;
            done.project = true;
        }
        if ty == "project.updated" && let Some(mut updated) = opencode_kit::model::parse_project(data) {
            crate::projects::preserve_project_activity(rune::Tracked::untracked(&self.projects), std::slice::from_mut(&mut updated));
            match self.projects.iter_mut().find(|p| crate::projects::same_project_entry(p, &updated)) {
                Some(p) => *p = updated,
                None => self.projects.push(updated),
            }
            self.sort_projects();
            done.project = true;
        }
        if matches!(ty, "project.removed" | "project.deleted" | "worktree.removed")
            && let Some(dir) = data["directory"].as_str().or_else(|| data["worktree"].as_str()).or_else(|| data["path"].as_str()).map(str::to_owned).or_else(|| {
                data["projectID"].as_str().or_else(|| data["id"].as_str()).and_then(|pid| self.projects.iter().find(|p| p.id == pid).map(|p| p.directory.clone()))
            })
        {
            crate::plugin_host::workspace_removed(&crate::plugin_host::services::session::server_id(servers::runtime::active(self)), &dir);
        }
        done
    }

    fn resume_delivery(&mut self, sid: &str, message: Option<&str>, now: i64) -> bool {
        if !self.stops.has(sid) { return false; }
        let Some(started) = self.stops.resumed(sid, message, now) else { return false };
        self.start_execution(sid, started)
    }

    // Both event orders (start then delivery, or delivery then start) must
    // project the same run, including its Working age and terminal markers.
    fn start_execution(&mut self, sid: &str, started: i64) -> bool {
        self.stops.active_sync.note_execution(sid, true);
        self.stops.clear_idle_send_expiry(sid);
        let mut changed = false;
        if let Some(idx) = self.session_index(sid) {
            let busy = opencode_kit::model::OptTimestamp::some(started);
            let info = &rune::Tracked::untracked(&self.sessions)[idx];
            if info.busy != busy || info.idle.is_some() || info.outcome_str().is_some() {
                self.write_session_meta_at(idx, |s| {
                    s.busy = busy;
                    s.idle = opencode_kit::model::OptTimestamp::NONE;
                    s.set_outcome(None);
                });
                changed = true;
            }
        }
        if !rune::Tracked::untracked(&self.running).contains(sid) {
            self.running.insert(sid.to_owned());
            changed = true;
        }
        changed
    }

    /// Running sessions, read state and pending requests, in the server's copy.
    fn apply_status(&mut self, ty: &str, data: &Value, sid: &str) -> bool {
        match ty {
            "session.execution.started" => {
                if let Some(missing) = self.missing_ancestor(sid) { self.fetch_info(&missing); }
                let started = event_ms(data, *self.now_ms);
                // A bare start can still belong to the execution being stopped.
                // After its terminal event even a promptless watch wake is new.
                if self.stops.pending(sid) {
                    self.stops.active_sync.note_execution(sid, true);
                    self.stops.defer_start(sid, started);
                    if let Some(pid) = rune::Tracked::untracked(&self.stops).promoted_held_prompt(sid).map(str::to_owned) {
                        crate::stop::send_settled(self, sid, &pid);
                    }
                    return false;
                }
                if self.stops.confirmed(sid) { self.stops.forget(sid); }
                self.start_execution(sid, started)
            }
            // Background results can wake a session without a user prompt or inbox row
            // (packages/client/src/solid/data.ts). Some synthetic messages have no visible notice.
            "session.synthetic" if !sid.is_empty() => {
                if self.stops.has(sid) { return self.resume_delivery(sid, None, event_ms(data, *self.now_ms)); }
                false
            }
            "session.step.started" if !sid.is_empty() && !self.stops.pending(sid)
                && !rune::Tracked::untracked(&self.running).contains(sid) => {
                if self.stops.confirmed(sid) { self.stops.forget(sid); }
                self.start_execution(sid, event_ms(data, *self.now_ms))
            }
            t if is_execution_ended(t) || t == "session.idle" => {
                self.stops.active_sync.note_execution(sid, false);
                if rune::Tracked::untracked(&self.stops).held_server_running(sid) {
                    self.stops.set_held_server_running(sid, false);
                }
                let was = rune::Tracked::untracked(&self.running).contains(sid) && self.running.remove(sid);
                if was
                    && let Some((pid, state)) = rune::Tracked::untracked(&self.stops)
                        .idle_send(sid)
                        .map(|pid| (pid.to_owned(), rune::Tracked::untracked(&self.unsent).state(pid)))
                {
                    match state {
                        Some(crate::send_failed::State::Sending | crate::send_failed::State::Waiting) => {}
                        Some(crate::send_failed::State::Accepted) => {
                            if ty == "session.execution.failed" {
                                self.stops.arm_idle_send_expiry(sid, *self.now_ms);
                            }
                        }
                        Some(crate::send_failed::State::Unconfirmed | crate::send_failed::State::Failed) | None => {
                            self.stops.clear_idle_send(sid, Some(&pid));
                        }
                    }
                }
                crate::stop::confirmed(self, sid);
                if is_shutdown_interrupt(ty, data) { return was; }
                if let Some(idx) = self.session_index(sid) {
                    let idle = opencode_kit::model::OptTimestamp::some(event_ms(data, *self.now_ms));
                    let outcome = ty.strip_prefix("session.execution.").or_else(|| data["outcome"].as_str());
                    self.write_session_meta_at(idx, |s| {
                        s.idle = idle;
                        if outcome.is_some() { s.set_outcome(outcome); }
                    });
                }
                // The server's own idle mark, like Desktop's re-read after a run ends.
                if let Source::Live { requests: Some(r), .. } = &*self.source { r.send(Request::Info(sid.to_owned())).ok(); }
                // Reconcile pending requests when a run ends: interrupting a tool waiting on
                // permission drops it in `Effect.ensuring` without emitting `permission.replied`
                // (`packages/core/src/permission.ts:212`).
                if self.pending.iter().any(|p| p.session() == sid) || self.requests.iter().any(|(s, _)| s == sid) {
                    self.reread_requests(sid);
                }
                true
            }
            "session.viewed" => {
                let Some(idx) = self.session_index(sid) else { return false };
                let incoming = opencode_kit::model::OptTimestamp::from_option(data["idle"].as_i64());
                let old = rune::Tracked::untracked(&self.sessions)[idx].viewed;
                let resolved = old.max(incoming);
                let changed = resolved != old;
                if changed {
                    crate::session_viewed::set_viewed_at(self, idx, resolved);
                }
                if incoming.is_some() && !rune::Tracked::untracked(&self.sessions)[idx].unread() {
                    let root = self.root_of(sid).to_owned();
                    if root == sid || self.session_untracked(&root).is_some_and(|s| !s.unread()) {
                        crate::notifications::seen(self, &root);
                    }
                }
                changed
            }
            "permission.asked" | "form.created" => {
                let parsed = if ty == "form.created" { opencode_kit::model::parse_form(data) } else { opencode_kit::model::parse_permission(data) };
                let Some(p) = parsed else { return false };
                self.request_reads.note_sse(p.id());
                self.add_pending(p)
            }
            "permission.replied" | "form.replied" | "form.cancelled" => {
                let rid = reply_request_id(ty, data);
                let had_p = rune::Tracked::untracked(&self.pending).iter().any(|p| p.id() == rid);
                let had_r = rune::Tracked::untracked(&self.requests).iter().any(|(_, r)| r == rid);
                if had_p { self.pending.retain(|p| p.id() != rid); }
                if had_r { self.requests.retain(|(_, r)| r != rid); }
                self.request_reads.forget_sse(rid);
                crate::notifications::answered(self, rid);
                had_p || had_r
            }
            _ => false,
        }
    }

    /// Applies `session.revert.*` to session info, cold chunks, and pending inbox; returns
    /// `(changed, reread_inbox)` (`opencode#68219`).
    fn apply_revert(&mut self, ty: &str, data: &Value, sid: &str) -> (bool, bool) {
        let Some(next) = crate::rewind::reported(ty, data) else { return (false, false) };
        let (mut changed, mut reread_inbox) = (false, false);
        let boundary = next.clone();
        if let Some(idx) = self.session_index(sid) && rune::Tracked::untracked(&self.sessions)[idx].revert() != next.as_deref() {
            self.write_session_meta_at(idx, |info| info.set_revert(next));
            changed = true;
        }
        if let Some(b) = boundary.as_deref() { self.unpack_cold_for_revert(sid, b); }
        if ty == "session.revert.committed" {
            if let Some(to) = data["to"].as_str() {
                self.note_unloaded_revert(sid, to);
                if let Some(inbox) = self.inboxes.get_mut(sid) && !inbox.items.is_empty() {
                    changed |= inbox.retain_items(|i| i.id.as_str() < to);
                    reread_inbox = true;
                }
            }
            if !reread_inbox {
                self.prune_empty_inbox(sid);
            }
        }
        (changed, reread_inbox)
    }

    /// Drops an empty, unsynced inbox map entry once drained so `self.inboxes` does not grow monotonically.
    fn prune_empty_inbox(&mut self, sid: &str) {
        crate::shell::memory_reclaim::prune_empty_inbox(self, sid);
    }

    /// A visible session also draws agent rows from its family.
    fn shows_transcript(&self, sid: &str) -> bool {
        matches!(&*self.route, Route::Session { id: open, .. } if open.as_str() == sid || self.root_of(open) == self.root_of(sid))
            || crate::view::splits::previews(self, self.checkout.active_untracked()).any(|id| self.root_of(id) == self.root_of(sid))
    }
    fn showing_transcript_directly(&self, sid: &str) -> bool {
        matches!(&*self.route, Route::Session { id: open, .. } if open.as_str() == sid || self.displayed_session(open) == Some(sid))
            || crate::view::splits::previews(self, self.checkout.active_untracked()).any(|id| id == sid)
            || crate::plugin_host::native::thread::contains(self, sid)
    }

    /// Whether `sid`'s server-reported cost (`session.usage.updated`) is visible in this window:
    /// only the active session's header context button reads `SessionInfo.cost` (summing the open
    /// session and its descendant subagents; `shell/view/header/plugins.rs:279`). Unrelated
    /// background cost ticks update `self.sessions` in `apply_event_shared` without forcing a
    /// full `view::app()` commit (`plugin_host.poll` observes `Sessions.Changed` independently).
    fn shows_session_usage(&self, sid: &str) -> bool {
        let Route::Session { id: open, server } = rune::Tracked::untracked(&self.route) else {
            return false;
        };
        if *server != *servers::runtime::active(self) {
            return false;
        }
        if open.as_str() == sid || self.root_of(open) == self.root_of(sid) {
            return true;
        }
        self.displayed_session(open)
            .filter(|&shown| shown != open.as_str())
            .is_some_and(|shown| shown == sid || self.root_of(shown) == self.root_of(sid))
    }

    /// Records newly created child sessions synchronously on the SSE stream so `has_running_child`,
    /// `root_of`, and family status know `parent` before the server read settles, then fetches the
    /// authoritative `SessionInfo` (`packages/client/src/solid/data.ts:901-905` calls `session.sync`).
    fn apply_created(&mut self, ty: &str, data: &Value, sid: &str, now: i64) -> bool {
        if ty != "session.created" || sid.is_empty() { return false; }
        let Some(parent) = data["parentID"].as_str().filter(|p| !p.is_empty()) else { return false };
        crate::shell::navigation::subagents::note(self, parent, true);
        if let Some(idx) = self.session_index(sid) {
            if rune::Tracked::untracked(&self.sessions)[idx].parent.is_none() {
                self.sessions[idx].parent = opencode_kit::model::intern_parent(parent);
                return true;
            }
            return false;
        }
        let created = event_ms(data, now);
        self.push_session(opencode_kit::model::SessionInfo {
            id: opencode_kit::model::SharedStr::new(sid),
            parent: opencode_kit::model::intern_parent(parent),
            project: opencode_kit::model::intern_project(data["projectID"].as_str().unwrap_or("")),
            title: Box::from(data["title"].as_str().unwrap_or("")),
            directory: opencode_kit::model::intern_directory(data["location"]["directory"].as_str().unwrap_or("")),
            updated: created,
            model: opencode_kit::model::intern_model_opt(opencode_kit::model::ModelRef::parse(&data["model"])),
            agent: opencode_kit::model::intern_agent_opt(data["agent"].as_str().unwrap_or("")),
            created,
            browser: opencode_kit::model::BrowserGrant::of(&data["permissions"]),
            ..Default::default()
        });
        self.fetch_info(sid);
        true
    }

    /// Archives changed from other clients (`inbox-archive.ts`, `opencode#67546`).
    fn apply_archive(&mut self, ty: &str, data: &Value, sid: &str) -> bool {
        match ty {
            "session.unarchived" => {
                self.unarchive_session_locally(sid);
                if self.session(sid).is_none() { self.fetch_info(sid); return false; }
                true
            }
            "session.archived" => {
                let Some(idx) = self.session_index(sid) else {
                    if !data["parentID"].as_str().is_some_and(|p| !p.is_empty()) {
                        crate::inbox_model::reset_archived(self);
                        #[cfg(not(target_arch = "wasm32"))]
                        crate::restore::copies::meta::set_archived_if_cached(self, &crate::servers::runtime::active(self).clone(), sid, true);
                    }
                    return false;
                };
                let at = opencode_kit::model::OptTimestamp::some(event_ms(data, *self.now_ms));
                self.write_session_meta_at(idx, |i| i.set_archived(at));
                self.inbox_file(rune::Tracked::untracked(&self.sessions)[idx].clone());
                true
            }
            _ => false,
        }
    }
}
