//! Server events in two steps. `apply_shared` changes the server's copy of the session data
//! (`windows::peer`), once per event whichever window polls first, and says what it did
//! ([`Done`]); `react` then runs in every window of the server, the first included, for what
//! each shows and does itself: its view, plugins, notifications and sounds (each claimed
//! once per event, [`Claim`]), its own sends and stops.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use opencode_kit::client::{Incoming, Request};
use opencode_kit::model::Transcript;
use rune::Tx;
use serde_json::Value;

use crate::{App, Route, Source, pickers, servers};

mod child_summary;
mod edits;
pub mod incoming;
mod invalidate;
pub mod stream;
mod tool_progress;

pub(crate) use edits::TranscriptEdits;
pub(crate) use tool_progress::{RawToolProgress, rc_heard_bytes};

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

/// Each session's assistant steps that were open when its event stream dropped: their text grows
/// again only from whole text (`Transcript::apply_caught`, the catching-up barrier). Stored in
/// `App::kernel.slots`.
#[derive(Default)]
pub(crate) struct StreamGaps(
    pub(crate) HashMap<String, HashSet<String>>,
    /// Sessions with a new execution, prompt, or inbox delivery awaiting their next step's reload.
    RefCell<HashSet<String>>,
);

pub(crate) static STREAM_GAPS: opencode_kernel::Slot<StreamGaps> = opencode_kernel::Slot::new();

pub struct StreamEvent {
    pub ty: String,
    pub data: Value,
    /// Deferred raw `session.tool.progress` payload materialized lazily only on windows that listen.
    pub raw_progress: Option<Box<RawToolProgress>>,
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
            "session.text.delta" | "session.reasoning.delta" | "session.reasoning.started" | "session.reasoning.ended"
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
        let keep_meta = self.wants_tool_progress_meta();
        self.apply_shared_for_peer(m, keep_meta)
    }

    /// A stream message into the server's copy, once (`windows::peer::heard`), keeping raw
    /// `session.tool.progress` metadata when `keep_tool_progress_meta` is true for any peer window.
    pub(crate) fn apply_shared_for_peer(&mut self, m: Incoming, keep_tool_progress_meta: bool) -> Heard {
        match m {
            Incoming::ToolProgress { session_id, assistant_message_id, id, location, raw_metadata } => {
                self.apply_tool_progress_shared(
                    session_id, assistant_message_id, id, location, raw_metadata, keep_tool_progress_meta,
                )
            }
            Incoming::Event { ty, mut data } => {
                let done = self.apply_event_shared(&ty, &data);
                if ty == "session.tool.progress" {
                    tool_progress::strip_tool_progress_metadata(&mut data, keep_tool_progress_meta);
                }
                Heard::Event(StreamEvent { ty, data, raw_progress: None, done, notice: Cell::default(), sound: Cell::default() })
            }
            Incoming::Opened => { crate::reconnect::request_active(self, false); Heard::Message(Box::new(Incoming::Opened)) }
            Incoming::Reconnected => { self.resync_shared(); Heard::Message(Box::new(Incoming::Reconnected)) }
            other => Heard::Message(Box::new(other)),
        }
    }

    /// An event this window alone hears (e.g. fixture playback): both steps here.
    pub(crate) fn apply_event(&mut self, ty: &str, data: &Value) -> bool {
        let Heard::Event(e) = self.apply_shared(Incoming::Event { ty: ty.to_owned(), data: data.clone() }) else { return false };
        self.react(&e)
    }

    /// Only live deliveries opt in, never a history page, replay on open, or reconnect read.
    pub(crate) fn live_event(&mut self, ty: String, data: Value, tx: &mut Tx) -> bool {
        let Heard::Event(e) = self.apply_shared(Incoming::Event { ty, data }) else { return false };
        self.react_live(&e, tx)
    }

    pub(crate) fn react_live(&mut self, e: &StreamEvent, tx: &mut Tx) -> bool {
        let ty = e.ty.as_str();
        // Promote a pending start as soon as the server emits any event for its session ID
        // (or roll it back quietly if the server deleted it).
        let mut promoted = false;
        if ty.starts_with("session.") && let Some(id) = e.data["sessionID"].as_str() && !id.is_empty() {
            promoted = self.note_start_event(ty, id, tx);
        }
        if !matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::Page)
            && let Some(id) = e.data["sessionID"].as_str()
            && self.showing_here(id)
        {
            // Opt Smooth timeline commits into motion when they open the queued-prompt tray, start
            // a new streamed text block (linear reveal mask), or update tool-call counts (rolling
            // odometers / subagent chips) — each snaps on `Commit::Unprompted` otherwise. A Code
            // Mode script's nested calls arrive as `session.tool.progress`, so its "Ran N
            // commands" rolls only when progress animates too; a call that fails ends on
            // `session.tool.failed` (`opencode_kit::model::transcript`, official `data.ts`).
            let smooth = session_view::TimelineHost::smooth_timeline(self);
            let delivery_open = |kind: &str| {
                e.done.inbox && !e.done.transcript
                    && ((ty == "session.inbox.enqueued" && e.data["item"]["type"] == "user" && e.data["item"]["delivery"] == kind)
                        || (ty == "session.inbox.delivery.changed" && e.data["delivery"] == kind))
            };
            let (queue_open, steer_open) = (delivery_open("queue"), delivery_open("steer"));
            // A delivered steer's Pending fades as its prompt lands.
            let animate = smooth && (queue_open || steer_open || e.done.inbox_notice || e.done.queued_delivery || e.done.steer_delivery
                || (e.done.transcript && animates_transcript(ty)));
            if animate { tx.animated(); }
            if smooth && (queue_open || e.done.queued_delivery) { tx.follow_edge(); }
            if smooth && e.done.inbox { tx.unclipped_flights(); }
            // A queued delivery launches out of the tray into its new bubble while the tray
            // collapses smoothly in lockstep with the timeline (only when pinned at the tail so a
            // scrolled-up timeline never flies a bubble downward over the composer).
            let from = if smooth
                && e.done.queued_delivery
                && e.data["sessionID"].as_str().is_some_and(|sid| self.timeline_fx.ends.at_end(sid))
            {
                if let Some(qid) = e.data["inboxID"].as_str() {
                    tx.motion(opencode_ui::roll::SLIDE);
                    let gate = session_view::TimelineHost::working_state(self).fades.launch(qid);
                    tx.launch_gated(format!("queued-{qid}"), format!("u-{qid}/bubble"), gate);
                }
                e.data["inboxID"].as_str().map(|id| format!("u-{id}"))
            } else {
                None
            };
            let live = (e.done.transcript || e.done.inbox || e.done.status) && tail_event(ty);
            let is_none = !matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::Live { .. } | TailChange::Page);
            if from.is_some() || (live && is_none) {
                let route = (*self.route).clone();
                *self.kernel.slots.get_mut(&TAIL_CHANGE) = TailChange::Live { route, from };
            }
        }
        self.react_with(e, Some(tx)) | promoted
    }

    fn showing_here(&self, sid: &str) -> bool {
        matches!(&*self.route, Route::Session { server, id } if id == sid && *server == servers::runtime::current())
    }

    /// The shown session's tail changes without a stream event: Stop turns a run's actions back
    /// to Send, and a resumed run turns them around again. Opt the tail in as a stream event does,
    /// so the resized row glides on its springs instead of snapping.
    pub(crate) fn tail_moves(&mut self, sid: &str) {
        if !self.showing_here(sid) || matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::Live { .. } | TailChange::Page) { return; }
        let route = (*self.route).clone();
        *self.kernel.slots.get_mut(&TAIL_CHANGE) = TailChange::Live { route, from: None };
    }

    pub(crate) fn tail_page(&mut self, sid: &str) {
        if self.showing_here(sid) { *self.kernel.slots.get_mut(&TAIL_CHANGE) = TailChange::Page; }
    }

    pub(crate) fn finish_tail_change(&mut self, tx: &mut Tx) {
        if matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::None) { return; }
        let TailChange::Live { route, from } = std::mem::take(self.kernel.slots.get_mut(&TAIL_CHANGE)) else { return };
        let Route::Session { id, .. } = &route else { return };
        // Only a step the drop left open is a gap: `UNSEEN` alone marks none yet.
        let has_gap = self.kernel.slots.untracked(&STREAM_GAPS).0.get(id).is_some_and(|g| g.iter().any(|s| s != opencode_kit::model::UNSEEN));
        if *self.route != route || !self.timeline_fx.ends.at_end(id) || self.timeline_fx.ends.due(id) || has_gap { return; }
        let stack = format!("scroll-{id}/timeline");
        if !session_view::TimelineHost::smooth_timeline(self) {
            // The shipped live-row growth and reordering stay on in either presentation.
            tx.grow_visible_tail(stack);
            return;
        }
        // The tray's room is keyed inside the composer's region: the handoff names both, or
        // Rune's key path finds no such panel and the row grows against a snapping viewport.
        if let Some(from) = from { tx.grow_visible_tail_from(stack.clone(), from, "composer-dock/queue-room"); }
        tx.grow_visible_tail_with_ink(stack);
    }

    fn apply_transcript_event(&mut self, ty: &str, data: &Value, sid: &str, now: i64) -> (bool, bool) {
        let has_gap = self.kernel.slots.untracked(&STREAM_GAPS).0.contains_key(sid);
        let is_running = rune::Tracked::untracked(&self.running).contains(sid);
        let gaps_slot = &mut self.kernel.slots;
        let Some(((applied, reread), child_summary)) = self.transcript_edits.edit_event(&mut self.transcripts, sid, ty, data, is_running, |t| {
            let (dirty, reread) = if has_gap {
                let gaps = gaps_slot.get_mut(&STREAM_GAPS);
                let Some(gapped) = gaps.0.get_mut(sid) else { unreachable!("checked contains_key") };
                let res = t.apply_caught_from(ty, data, now, gapped);
                if gapped.is_empty() { gaps.0.remove(sid); }
                res
            } else {
                (t.apply_from(ty, data, now), false)
            };
            (dirty, (dirty.is_some(), reread))
        }) else {
            return (false, false);
        };
        if reread { self.reload_session(sid); }
        (applied, child_summary)
    }

    fn apply_event_shared(&mut self, ty: &str, data: &Value) -> Done {
        let sid = data["sessionID"].as_str().unwrap_or("");
        let now = *self.now_ms;
        if matches!(ty, "session.text.delta" | "session.reasoning.delta" | "session.tool.progress") {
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
            done.queued_delivery = delivered(|i, id| i.queued().any(|item| item.id == id));
            done.steer_delivery = delivered(|i, id| i.steering().any(|item| item.id == id));
            let compaction_delivery = delivered(|i, id| i.compaction.as_deref() == Some(id));
            let had_waiting = in_inbox(&self.inboxes, waiting);
            done.inbox = self.apply_inbox(ty, data, sid);
            done.inbox_notice = done.inbox && (had_waiting || in_inbox(&self.inboxes, waiting));
            self.prune_empty_inbox(sid);
            if (done.steer_delivery || compaction_delivery) && rune::Tracked::untracked(&self.stops).confirmed(sid) {
                done.status |= self.stops.resumed(sid);
            }
        }
        if ty.starts_with("session.revert.") && !sid.is_empty() { (done.revert, done.reread_inbox) = self.apply_revert(ty, data, sid); }
        done.selected = self.apply_selected(ty, data, sid);
        done.info = done.selected.as_ref().is_some_and(|s| s.has_durable) | self.apply_created(ty, data, sid, now) | self.apply_archive(ty, data, sid);
        if ty == "session.deleted" && !sid.is_empty() {
            let (removed, deleted) = self.apply_deleted(sid);
            (done.info, done.deleted) = (done.info | removed, deleted);
        }
        if Transcript::may_apply(ty) {
            (done.transcript, done.child_summary) = self.apply_transcript_event(ty, data, sid, now);
        }
        // An echo can land before its inbox delivery: it is the steer's row (fade: `react_live`).
        if done.transcript && matches!(ty, "session.user.message" | "session.prompted")
            && let Some(id) = data["messageID"].as_str()
            && self.inboxes.get(sid).is_some_and(|i| i.steering().any(|item| item.id == id))
            && let Some(item) = self.inboxes.get_mut(sid).and_then(|i| i.remove(id))
        {
            if !item.files.is_empty() { opencode_kit::model::set_user_files(id, item.files); }
            self.prune_empty_inbox(sid);
            done.inbox = true; done.steer_delivery = true;
        }
        if !sid.is_empty()
            && (done.transcript || !rune::Tracked::untracked(&self.transcripts).contains_key(sid))
            && matches!(ty, "session.user.message" | "session.prompted" | "session.step.started" | "session.compaction.started" | "session.shell.started")
            && rune::Tracked::untracked(&self.stops).confirmed(sid)
        {
            done.status |= self.stops.resumed(sid);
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
            if dir_diff { self.sessions[idx].directory = opencode_kit::model::intern_directory(directory); done.info = true; }
            if let Some(project) = proj { self.sessions[idx].project = opencode_kit::model::intern_project(project); done.info = true; }
        }
        // A desktop attached to the session's browser, or the last one let it go (`data.ts`).
        if ty == "session.permissions" && let Some(idx) = self.session_index(sid) {
            let next = opencode_kit::model::BrowserGrant::of(&data["permissions"]);
            if rune::Tracked::untracked(&self.sessions)[idx].browser != next { self.write_session_meta_at(idx, |s| s.browser = next); }
        }
        if crate::recent_page::reloads_on(ty, data) { self.schedule_recent_reload(); }
        if ty == "project.updated" && let Some(updated) = opencode_kit::model::parse_project(data) {
            match self.projects.iter_mut().find(|p| p.id == updated.id && updated.id != "global") {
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

    /// Running sessions, read state and pending requests, in the server's copy.
    fn apply_status(&mut self, ty: &str, data: &Value, sid: &str) -> bool {
        match ty {
            "session.execution.started" => {
                self.stops.active_sync.note_execution(sid, true);
                if let Some(missing) = self.missing_ancestor(sid) { self.fetch_info(&missing); }
                let waiting = self.inbox_for(sid).is_some_and(crate::stop::resuming);
                self.stops.started(sid, waiting);
                crate::rewind::take_back::forget(self, sid);
                // The run's start, as the server stamps `time.busy`: the inbox's Working age.
                if let Some(idx) = self.session_index(sid) {
                    let busy = opencode_kit::model::OptTimestamp::some(event_ms(data, *self.now_ms));
                    if rune::Tracked::untracked(&self.sessions)[idx].busy != busy { self.write_session_meta_at(idx, |s| s.busy = busy); }
                }
                !rune::Tracked::untracked(&self.running).contains(sid) && self.running.insert(sid.to_owned())
            }
            t if is_execution_ended(t) => {
                self.stops.active_sync.note_execution(sid, false);
                let was = rune::Tracked::untracked(&self.running).contains(sid) && self.running.remove(sid);
                crate::stop::confirmed(self, sid);
                crate::rewind::take_back::run_ended(self, sid);
                if is_shutdown_interrupt(ty, data) { return was; }
                if let Some(idx) = self.session_index(sid) {
                    let idle = opencode_kit::model::OptTimestamp::some(event_ms(data, *self.now_ms));
                    if rune::Tracked::untracked(&self.sessions)[idx].idle != idle { self.write_session_meta_at(idx, |s| s.idle = idle); }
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
                    let before = inbox.items.len();
                    inbox.items.retain(|i| i.id.as_str() < to);
                    changed |= inbox.items.len() != before;
                    reread_inbox = true;
                }
            }
            self.prune_empty_inbox(sid);
        }
        (changed, reread_inbox)
    }

    /// Drops an empty, unsynced inbox map entry once drained so `self.inboxes` does not grow monotonically.
    fn prune_empty_inbox(&mut self, sid: &str) {
        if self.inboxes.get(sid).is_some_and(opencode_kit::model::Inbox::is_prunable) { self.inboxes.remove(sid); }
    }

    /// Whether `sid`'s transcript is on screen: the open session's family (its page, agent
    /// rows and subagent panels) is the only place transcripts draw.
    fn shows_transcript(&self, sid: &str) -> bool {
        matches!(&*self.route, Route::Session { id: open, .. } if open.as_str() == sid || self.root_of(open) == self.root_of(sid))
    }
    fn showing_transcript_directly(&self, sid: &str) -> bool {
        matches!(&*self.route, Route::Session { id: open, .. } if open.as_str() == sid || self.displayed_session(open) == Some(sid))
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

    /// An event the server's copy took, in this window: what it shows and does. True when its
    /// view changed.
    pub(crate) fn react(&mut self, e: &StreamEvent) -> bool { self.react_with(e, None) }

    fn react_with(&mut self, e: &StreamEvent, tx: Option<&mut Tx>) -> bool {
        let (ty, data, done) = (e.ty.as_str(), &e.data, &e.done);
        let sid = data["sessionID"].as_str().unwrap_or("");
        if let Some(raw) = e.raw_progress.as_deref() {
            if self.wants_tool_progress_meta() && let Some(full) = raw.materialize_data(sid) {
                if matches!(rune::Tracked::untracked(&self.source), Source::Fixture) {
                    self.fixture_run.served.record(ty, &full);
                }
                crate::plugin_host::server_event(self, ty, &full);
                opencode_ui::drop_off_ui(full);
            }
        } else {
            if matches!(*self.source, Source::Fixture) { self.fixture_run.served.record(ty, data); }
            crate::plugin_host::server_event(self, ty, data);
        }
        if matches!(ty, "session.text.delta" | "session.reasoning.delta" | "session.tool.progress") {
            crate::speech::event(self, ty, data, sid);
            let shows_family = (ty == "session.text.delta").then(|| {
                let shows = self.shows_transcript(sid);
                if shows { crate::telemetry::streamed(&self.window.id, sid, data); }
                shows
            });
            return done.transcript
                && (self.showing_transcript_directly(sid)
                    || (done.child_summary && shows_family.unwrap_or_else(|| self.shows_transcript(sid))));
        }
        let mut changed = (is_execution_ended(ty) || matches!(ty, "session.tool.called" | "session.reasoning.started" | "session.execution.started"))
            && self.note_agent(ty, data, sid);
        changed |= crate::subagents::marks::event(self, ty, data, sid, &done.deleted);
        changed |= done.status | self.status_landed(ty, data) | self.note_review_event(ty, data);
        crate::files::watch::on_event(self, ty, data, sid);
        if ty.starts_with("pty.") || ty.starts_with("persistent-pty.") { changed |= self.apply_pty_event(ty, data); }
        if matches!(ty, "session.execution.succeeded" | "session.execution.failed" | "permission.asked" | "form.created") {
            crate::notifications::event(self, e, sid);
            crate::sounds::event(self, e, sid);
        }
        crate::speech::event(self, ty, data, sid);
        if ty.starts_with("session.inbox.") && !sid.is_empty() {
            let landed = self.inbox_landed(ty, data, sid);
            if landed { self.tail_moves(sid); }
            changed |= done.inbox | landed;
            crate::background::admitted(self, ty, data, sid);
        }
        if ty.starts_with("shell.") { changed |= crate::subagents::shells::event(self, ty, data); }
        if opencode_kit::model::is_job_event(ty) { changed |= crate::subagents::jobs::event(self, ty, data); }
        if ty.starts_with("session.revert.") && !sid.is_empty() {
            changed |= done.revert | self.revert_landed(ty, data, sid);
            if done.reread_inbox { self.reread_inbox(sid); }
        }
        if !sid.is_empty() { self.pages_on_history_event(ty, sid); }
        if let Some(selected) = &done.selected { self.selected_landed(sid, selected); }
        changed |= done.info || (done.usage_only && self.shows_session_usage(sid));
        // What the tab saved of its session (its folder) follows the move.
        if ty == "session.moved" && done.info { self.note_tab_titles(); self.ensure_session_worktrees(sid, true); }
        if matches!(ty, "session.archived" | "session.unarchived" | "session.deleted") { self.session_search.invalidate(); }
        if matches!(ty, "session.deleted" | "session.archived" | "session.unarchived" | "session.created" | "session.renamed" | "session.moved") {
            changed |= self.sync_home_project_sessions_event(&servers::runtime::active(self).clone(), ty, data, &done.deleted);
        }
        // A transcript shows only in its own family's page, and a child's steady text/reasoning
        // deltas leave its parent card unchanged unless the child itself is open.
        changed |= done.transcript && (self.showing_transcript_directly(sid) || (done.child_summary && self.shows_transcript(sid)));
        if ty == "session.step.failed" {
            changed |= crate::free_limit::on_step_failed(self, data);
            if matches!(&*self.route, Route::Session { id, .. } if id.as_str() == sid) {
                changed |= crate::connect::on_step_failed(self, data);
                changed |= crate::rewind::take_back::recall_on_limit(self, sid, data);
            }
        }
        changed |= crate::go_limit::on_event(self, ty, sid, data, &done.deleted, done.selected.is_some());
        if !sid.is_empty() {
            let reloads = &self.kernel.slots.untracked(&STREAM_GAPS).1;
            match ty {
                "session.execution.started" | "session.inbox.delivered" | "session.prompted" | "session.user.message"
                    if self.showing_here(sid) || rune::Tracked::untracked(&self.transcripts).contains_key(sid) =>
                {
                    let mut set = reloads.borrow_mut();
                    if set.len() >= 64 { set.retain(|id| rune::Tracked::untracked(&self.transcripts).contains_key(id)); }
                    set.insert(sid.to_owned());
                }
                "session.deleted" => {
                    let mut set = reloads.borrow_mut();
                    set.remove(sid);
                    for del in &done.deleted { set.remove(del); }
                }
                t if is_execution_ended(t) && !is_shutdown_interrupt(ty, data) => { reloads.borrow_mut().remove(sid); }
                "session.step.started" if self.showing_here(sid) => {
                    // Re-read only on the first step after a new execution, prompt, or inbox delivery,
                    // or when not yet synced/running or recovering from a stream gap.
                    let prompted = reloads.borrow_mut().remove(sid);
                    if prompted || !rune::Tracked::untracked(&self.running).contains(sid)
                        || !rune::Tracked::untracked(&self.transcripts).contains_key(sid)
                        || !self.pages.sync.live(sid) || self.kernel.slots.untracked(&STREAM_GAPS).0.contains_key(sid)
                    {
                        self.reload_session(sid);
                    }
                }
                _ => {}
            }
        }
        if ty == "worktree.updated" && let Some(project) = data["projectID"].as_str() { self.worktree_updated(project); }
        if ty == "plugin.updated" {
            crate::settings::pages::extensions::on_plugin_updated(self);
            crate::settings::pages::project_extensions::on_updated(self, data["eventLocation"]["directory"].as_str());
        }
        #[cfg(not(target_arch = "wasm32"))]
        match ty {
            "plugin.updated" => {
                let srv = servers::runtime::active(self).clone();
                crate::surfaces::browser::rpc::on_plugin_updated(self, &srv);
            }
            t if t == opencode_kit::browser_rpc::CONTROL_EVENT => {
                let srv = servers::runtime::active(self).clone();
                crate::surfaces::browser::rpc::on_control_event(self, &srv, data);
                changed = true;
            }
            "session.created" | "session.moved" | "session.deleted" if !sid.is_empty() => {
                let srv = servers::runtime::active(self).clone();
                crate::surfaces::browser::rpc::on_session_lifecycle(self, &srv, ty, sid);
            }
            "location.shutdown" => {
                if let Some(dir) = data["eventLocation"]["directory"].as_str().filter(|d| !d.is_empty()) {
                    let srv = servers::runtime::active(self).clone();
                    crate::surfaces::browser::rpc::on_location_shutdown(self, &srv, dir);
                }
            }
            _ => {}
        }
        changed |= self.invalidate_catalogs_on_event(ty, data, tx);
        changed |= crate::session::meta::flags::on_sse_event(self, ty, data);
        if done.project || done.renamed { self.session_search.invalidate(); changed = true; }
        changed
    }

    /// After `apply_status`, in this window: its sidebar's request times, its question dock and
    /// replies on their way. A focused window reports the open session's new idle mark viewed
    /// (`session_viewed::poll`).
    fn status_landed(&mut self, ty: &str, data: &Value) -> bool {
        match ty {
            "vcs.branch.updated" => {
                let Some(dir) = data["eventLocation"]["directory"].as_str() else { return false };
                let branch = data["branch"].as_str().map(str::to_owned);
                let server = servers::runtime::active(self).clone();
                let detached = branch.as_deref().is_none_or(str::is_empty);
                self.sidebar_inbox.branches.updated_vcs(&server, dir, branch.clone(), detached);
                crate::view::location_card::branch_updated(self, &server, dir, branch.clone());
                self.note_review_branch_updated(dir, branch);
                true
            }
            "permission.asked" | "form.created" => {
                let id = if data["form"].is_object() { &data["form"]["id"] } else { &data["id"] };
                if let Some(id) = id.as_str() { self.sidebar_inbox.asked(id, event_ms(data, *self.now_ms)); }
                false
            }
            "permission.replied" | "form.replied" | "form.cancelled" => {
                let rid = reply_request_id(ty, data);
                self.kernel.slots.get_mut(&crate::question::QUESTION).forget(rid);
                self.kernel.slots.get_mut(&crate::permission::PERMISSION_SENT).0.remove(rid);
                false
            }
            _ => false,
        }
    }

    /// After `apply_revert`, in this window: a revert it asked for keeps its own mark over a
    /// stale event's.
    fn revert_landed(&mut self, ty: &str, data: &Value, sid: &str) -> bool {
        if let Some(next) = crate::rewind::landed(self, ty, data, sid)
            && let Some(idx) = self.session_index(sid)
            && rune::Tracked::untracked(&self.sessions)[idx].revert() != next.as_deref()
        {
            let boundary = next.clone();
            self.write_session_meta_at(idx, |info| info.set_revert(next));
            if let Some(b) = boundary.as_deref() { self.unpack_cold_for_revert(sid, b); }
            crate::windows::peer::touch(self);
            return true;
        }
        false
    }

    /// Records newly created child sessions synchronously on the SSE stream so `has_running_child`,
    /// `root_of`, and family status know `parent` before the server read settles, then fetches the
    /// authoritative `SessionInfo` (`packages/client/src/solid/data.ts:901-905` calls `session.sync`).
    fn apply_created(&mut self, ty: &str, data: &Value, sid: &str, now: i64) -> bool {
        if ty != "session.created" || sid.is_empty() { return false; }
        let Some(parent) = data["parentID"].as_str().filter(|p| !p.is_empty()) else { return false };
        if let Some(idx) = self.session_index(sid) {
            if rune::Tracked::untracked(&self.sessions)[idx].parent.is_none() {
                self.sessions[idx].parent = opencode_kit::model::intern_parent(parent);
                return true;
            }
            return false;
        }
        let created = event_ms(data, now);
        self.sessions.push(opencode_kit::model::SessionInfo {
            id: opencode_kit::model::SharedStr::new(sid),
            parent: opencode_kit::model::intern_parent(parent),
            project: opencode_kit::model::intern_project(data["projectID"].as_str().unwrap_or("")),
            title: Box::from(data["title"].as_str().unwrap_or("")),
            directory: opencode_kit::model::intern_directory(data["location"]["directory"].as_str().unwrap_or("")),
            updated: created,
            model: opencode_kit::model::intern_model_opt(opencode_kit::model::ModelRef::parse(&data["model"])),
            agent: opencode_kit::model::intern_agent_opt(data["agent"].as_str().unwrap_or("")),
            created,
            cold: opencode_kit::model::SessionCold::pack(
                None,
                None,
                opencode_kit::model::OptTimestamp::NONE,
                opencode_kit::model::SessionMetadata::from_ref(&data["metadata"]),
            ),
            browser: opencode_kit::model::BrowserGrant::of(&data["permissions"]),
            ..Default::default()
        });
        self.fetch_info(sid);
        true
    }

    /// Archives and metadata changed from other clients (`inbox-archive.ts`, `opencode#67546`).
    fn apply_archive(&mut self, ty: &str, data: &Value, sid: &str) -> bool {
        match ty {
            "session.unarchived" => {
                self.unarchive_session_locally(sid);
                if self.session(sid).is_none() { self.fetch_info(sid); return false; }
                true
            }
            "session.metadata.updated" => {
                let Some(idx) = self.session_index(sid) else { return false };
                let next = opencode_kit::model::SessionMetadata::from_ref(&data["metadata"]);
                if *rune::Tracked::untracked(&self.sessions)[idx].metadata() == next { return false; }
                self.write_session_meta_at(idx, |s| s.set_metadata(next));
                true
            }
            "session.archived" => {
                let Some(idx) = self.session_index(sid) else {
                    if !data["parentID"].as_str().is_some_and(|p| !p.is_empty()) { crate::inbox_model::reset_archived(self); }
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
