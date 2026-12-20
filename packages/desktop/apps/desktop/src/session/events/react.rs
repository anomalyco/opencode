//! Per-window live stream reactions (`react_live`, `react`, `react_with`), tail-change motion
//! handoffs, and window-local status/revert settlements extracted from [`super`].

use std::sync::Arc;

use rune::Tx;
use serde_json::Value;

use super::{
    StreamEvent, TAIL_CHANGE, TailChange, animates_transcript, event_ms,
    is_execution_ended, is_shutdown_interrupt, reply_request_id, tail_event,
};
use crate::{App, Route, Source, servers};

impl App {
    pub(crate) fn launch_visible_queue_row(from: &str, target: &str, id: &str, opens_turn: bool, tx: &mut Tx) {
        // Both reads see the same paint, before the inbox commit shrinks the tray.
        // Mounted rows include the half-row peek and rows beyond the viewport.
        let clip = std::rc::Rc::new(std::cell::Cell::new(None));
        let bounds = clip.clone();
        tx.read_presented("queue-scroll", move |_: &mut App, drawn, tx| {
            tx.live_only();
            bounds.set(drawn.map(|([_, y, _, h], _)| (y, y + h)));
        });
        let (source, target, prompt) = (from.to_owned(), target.to_owned(), id.to_owned());
        tx.read_presented(from, move |s: &mut App, drawn, tx| {
            tx.local_only();
            let Some(([_, y, w, h], opacity)) = drawn else { return };
            if w <= 0.0 || h <= 0.0 || opacity <= 0.0
                || clip.get().is_some_and(|(top, bottom)| y < top - 0.5 || y + h > bottom + 0.5)
            {
                return;
            }
            let fades = &session_view::TimelineHost::working_state(s).fades;
            let gate = opens_turn.then(|| fades.launch(&prompt));
            if target.ends_with("/attachments") {
                // The merged frame Tx can have a zero clock; use the attachment row's clock.
                let now = session_view::TimelineHost::clock(s);
                fades.deliver_files(prompt, crate::queue::QueueHost::time_scale(s), now);
            }
            if let Some(gate) = gate {
                tx.launch_gated(source, target, gate);
            } else {
                tx.launch(source, target);
            }
        });
    }

    pub(crate) fn react_live(&mut self, e: &StreamEvent, tx: &mut Tx) -> bool {
        let ty = e.ty.as_ref();
        let id = e.session_id.as_ref();
        // Promote a pending start as soon as the server emits any event for its session ID
        // (or roll it back quietly if the server deleted it).
        let mut promoted = false;
        if ty.starts_with("session.") && !id.is_empty() {
            promoted = self.note_start_event(ty, id, tx);
        }
        if tx.window_visible()
            && !crate::incoming::alerts_held(self)
            && !matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::Page)
            && !id.is_empty()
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
                e.done.inbox
                    && !e.done.transcript
                    && ((ty == "session.inbox.enqueued"
                        && e.data["item"]["type"] == "user"
                        && e.data["item"]["delivery"] == kind)
                        || (ty == "session.inbox.delivery.changed" && e.data["delivery"] == kind))
            };
            let (queue_open, steer_open) = (delivery_open("queue"), delivery_open("steer"));
            // Undo can reach the stream before the HTTP receipt. Only this
            // window knows if the row was on screen. When delivery shares
            // the commit, leave all departing ink to the flight.
            if let Some(rev) = e.done.queue_cancel_rev
                && self.inboxes.get(id).is_some_and(|i| i.revision() == rev)
                && !matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::Live { from: Some(_), .. })
            {
                crate::queue::dismiss_row(self, id, Some(tx));
            }
            // A delivered steer's Pending fades as its prompt lands.
            let animate = smooth
                && (queue_open
                    || steer_open
                    || e.done.inbox_notice
                    || e.done.queued_delivery
                    || e.done.steer_delivery
                    || (e.done.transcript && animates_transcript(ty)));
            if animate {
                tx.animated();
            }
            if smooth && (queue_open || e.done.queued_delivery) {
                tx.follow_edge();
            }
            if smooth && e.done.inbox {
                tx.unclipped_flights();
            }
            // A queued delivery launches out of the tray into its new bubble while the tray
            // collapses. As for direct sends, never fly over pills or a detached timeline. Both
            // ends are the rows this window and the projection drew: the strip row keeps its
            // prompt's first key through an edit (`queued-{origin}`), and a files-only delivery
            // mounts `ui-{id}`, never a bubble.
            let from = if e.done.queued_delivery
                && crate::queue::QueueHost::queue_flights(self, id)
                && self.timeline_fx.ends.can_launch_prompt(id)
                && let Some(face) = &e.done.queued_face
                && !crate::queue::QueueHost::queue_ops(self).get(id).is_some_and(|q| q.removing(&face.id))
            {
                let key = crate::queue::row_key_id(
                    crate::queue::QueueHost::queue_ops(self).get(id),
                    &face.id,
                );
                tx.motion(opencode_ui::roll::SLIDE);
                Self::launch_visible_queue_row(&key, &face.face, &face.id, true, tx);
                Some(face.row.clone())
            } else {
                None
            };
            let live = (e.done.transcript || e.done.inbox || e.done.status) && tail_event(ty);
            let is_none = !matches!(
                self.kernel.slots.untracked(&TAIL_CHANGE),
                TailChange::Live { .. } | TailChange::Page
            );
            if from.is_some() || (live && is_none) {
                let route = (*self.route).clone();
                *self.kernel.slots.get_mut(&TAIL_CHANGE) = TailChange::Live { route, from };
            }
        }
        // Like PendingSecretCard in packages/session-ui/src/tools/secret.tsx, focus a new
        // inline request once. A child session's request is focused by the dock morph.
        if ty == "form.created" && e.done.status {
            let form = e.data.get("form").unwrap_or(&e.data);
            if let Some(id) = form["id"].as_str()
                && let Some(opencode_kit::model::Pending::Form { session, secret: Some(_), .. }) =
                    self.pending.iter().find(|p| p.id() == id)
                && self.showing_here(session)
                && self.dock_face_str().is_none()
            {
                self.composer.focused = false;
                self.kernel.slots.get_mut(&crate::question::QUESTION).secret.draft_mut(id).edit.set_focused(true);
                tx.focus_when_shown(format!("secret-input-{id}"), false);
            }
        }
        let reacted = self.react_with(e, Some(tx));
        // An inbox event can admit the next waiting Requeue; this commit still owns the `Tx`.
        reacted | promoted | crate::queue::flush_descents(self, tx)
    }

    pub(super) fn showing_here(&self, sid: &str) -> bool {
        matches!(
            &*self.route,
            Route::Session { server, id } if id == sid && *server == servers::runtime::current()
        )
    }

    /// The shown session's tail changes without a stream event: Stop turns a run's actions back
    /// to Send, and a resumed run turns them around again. Opt the tail in as a stream event does,
    /// so the resized row glides on its springs instead of snapping.
    pub(crate) fn tail_moves(&mut self, sid: &str) {
        if !self.showing_here(sid)
            || matches!(
                self.kernel.slots.untracked(&TAIL_CHANGE),
                TailChange::Live { .. } | TailChange::Page
            )
        {
            return;
        }
        let route = (*self.route).clone();
        *self.kernel.slots.get_mut(&TAIL_CHANGE) = TailChange::Live { route, from: None };
    }

    pub(crate) fn tail_page(&mut self, sid: &str) {
        if self.showing_here(sid) {
            *self.kernel.slots.get_mut(&TAIL_CHANGE) = TailChange::Page;
        }
    }

    pub(crate) fn finish_tail_change(&mut self, tx: &mut Tx) {
        if matches!(self.kernel.slots.untracked(&TAIL_CHANGE), TailChange::None) {
            return;
        }
        let TailChange::Live { route, from } =
            std::mem::take(self.kernel.slots.get_mut(&TAIL_CHANGE))
        else {
            return;
        };
        let Route::Session { id, .. } = &route else {
            return;
        };
        // Only a step the drop left open is a gap: `UNSEEN` alone marks none yet.
        let has_gap = self.transcript_edits.has_visible_gap(id);
        if !tx.window_visible()
            || *self.route != route
            || !self.timeline_fx.ends.at_end(id)
            || self.timeline_fx.ends.due(id)
            || has_gap
        {
            return;
        }
        let stack = format!("scroll-{id}/timeline");
        if !session_view::TimelineHost::smooth_timeline(self) {
            // The shipped live-row growth and reordering stay on in either presentation.
            tx.grow_visible_tail(stack);
            return;
        }
        // The tray's room is keyed inside the composer's region: the handoff names both, or
        // Rune's key path finds no such panel and the row grows against a snapping viewport.
        if let Some(from) = from {
            tx.grow_visible_tail_from(stack.clone(), from, "composer-dock/queue-room");
        }
        tx.grow_visible_tail_with_ink(stack);
    }

    /// An event the server's copy took, in this window: what it shows and does. True when its
    /// view changed.
    #[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
    pub(crate) fn react(&mut self, e: &StreamEvent) -> bool {
        self.react_with(e, None)
    }

    fn react_with(
        &mut self,
        e: &StreamEvent,
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut tx: Option<&mut Tx>,
    ) -> bool {
        let (ty, data, done) = (e.ty.as_ref(), e.data.as_ref(), &e.done);
        let sid = e.session_id.as_ref();
        if matches!(ty, "session.asset.removed" | "session.revert.staged" | "session.revert.cleared"
            | "session.revert.committed" | "session.moved" | "session.deleted")
            || (matches!(ty, "session.asset.added" | "session.asset.updated") && data["asset"]["source"] == "reply")
        {
            crate::session::media::invalidate(self, Some(sid));
        }
        if let Some(raw) = e.raw_progress.as_deref() {
            if self.wants_tool_progress_meta()
                && let Some(full) = raw.materialize_data(sid)
            {
                let full_arc = Arc::new(full);
                if matches!(rune::Tracked::untracked(&self.source), Source::Fixture) {
                    self.fixture_run.served.record(ty, &full_arc);
                }
                crate::plugin_host::server_event(self, ty, &full_arc);
                crate::plugin_host::drop_arc_value_off_ui(full_arc);
            }
        } else if let Some(prepared) = e.prepared_tool.as_deref() {
            let is_fixture = matches!(rune::Tracked::untracked(&self.source), Source::Fixture);
            if (is_fixture
                || (self.wants_tool_event_data()
                    && crate::plugin_host::wants_event_for_active_server(self, ty)))
                && let Some(full) = prepared.materialize_full_data()
            {
                let full_arc = Arc::new(full);
                if is_fixture {
                    self.fixture_run.served.record(ty, &full_arc);
                }
                crate::plugin_host::server_event(self, ty, &full_arc);
                crate::plugin_host::drop_arc_value_off_ui(full_arc);
            }
        } else if let Some(raw) = e.raw_delta.as_deref() {
            let is_fixture = matches!(rune::Tracked::untracked(&self.source), Source::Fixture);
            if is_fixture
                || (self.wants_delta_data()
                    && crate::plugin_host::wants_event_for_active_server(self, ty))
            {
                let full_arc = Arc::new(raw.to_value());
                if is_fixture {
                    self.fixture_run.served.record(ty, &full_arc);
                }
                crate::plugin_host::server_event(self, ty, &full_arc);
                crate::plugin_host::drop_arc_value_off_ui(full_arc);
            }
        } else if let Some(raw) = e.raw_step.as_deref() {
            let is_fixture = matches!(rune::Tracked::untracked(&self.source), Source::Fixture);
            if is_fixture || self.wants_step_data() {
                let full_arc = Arc::new(raw.to_value());
                if is_fixture {
                    self.fixture_run.served.record(ty, &full_arc);
                }
                crate::plugin_host::server_event(self, ty, &full_arc);
                crate::plugin_host::drop_arc_value_off_ui(full_arc);
            }
        } else if let Some(raw) = e.raw_part_lifecycle.as_deref() {
            let is_fixture = matches!(rune::Tracked::untracked(&self.source), Source::Fixture);
            if is_fixture
                || (self.wants_part_lifecycle_data()
                    && crate::plugin_host::wants_event_for_active_server(self, ty))
            {
                let full_arc = Arc::new(raw.to_value());
                if is_fixture {
                    self.fixture_run.served.record(ty, &full_arc);
                }
                crate::plugin_host::server_event(self, ty, &full_arc);
                crate::plugin_host::drop_arc_value_off_ui(full_arc);
            }
        } else if let Some(raw) = e.raw_usage.as_deref() {
            let is_fixture = matches!(rune::Tracked::untracked(&self.source), Source::Fixture);
            if is_fixture || self.wants_usage_data() {
                let full_arc = Arc::new(raw.to_value());
                if is_fixture {
                    self.fixture_run.served.record(ty, &full_arc);
                }
                crate::plugin_host::server_event(self, ty, &full_arc);
                crate::plugin_host::drop_arc_value_off_ui(full_arc);
            }
        } else if !super::tool_progress::is_null_event_data(&e.data) {
            if matches!(*self.source, Source::Fixture) {
                self.fixture_run.served.record(ty, data);
            }
            crate::plugin_host::server_event(self, ty, &e.data);
        }
        if ty == "session.usage.updated" {
            return done.usage_only
                && self.shows_session_usage(sid)
                && !tx.is_some_and(|tx| crate::view::invalidate_session_header(self, tx));
        }
        if matches!(
            ty,
            "session.text.delta"
                | "session.reasoning.delta"
                | "session.step.streamed"
                | "session.tool.progress"
        ) {
            crate::speech::event(self, ty, data, sid);
            let shows_family = (ty == "session.text.delta").then(|| {
                let shows = self.shows_transcript(sid);
                if shows {
                    crate::telemetry::streamed_at(&self.window.id, sid, e.hub_at);
                }
                shows
            });
            return done.transcript
                && (self.showing_transcript_directly(sid)
                    || (done.child_summary
                        && shows_family.unwrap_or_else(|| self.shows_transcript(sid))));
        }
        let mut changed = (is_execution_ended(ty)
            || matches!(
                ty,
                "session.tool.called" | "session.reasoning.started" | "session.execution.started"
            ))
            && self.note_agent(ty, data, sid);
        changed |= crate::subagents::marks::event(self, ty, data, sid, &done.deleted);
        changed |= done.status | self.status_landed(ty, data) | self.note_review_event(ty, data);
        if ty == "session.moved" && let Some(directory) = data["location"]["directory"].as_str() {
            // Re-selecting a restored folder leaves both directory and project unchanged; run
            // before `watch_on_event` so `recover_location` owns the single refresh instead of
            // bumping a just-started `session.moved` refresh from `Running` to `RunningStale`.
            changed |= crate::location_missing::moved(self, sid, directory);
        }
        if let Some(m) = crate::files::split::ready_module(self) { (m.watch_on_event)(self, ty, data, sid); }
        if ty.starts_with("pty.") || ty.starts_with("persistent-pty.") {
            changed |= self.apply_pty_event(ty, data);
        }
        if !crate::incoming::alerts_held(self)
            && matches!(
                ty,
                "session.execution.succeeded"
                    | "session.execution.failed"
                    | "permission.asked"
                    | "form.created"
            )
        {
            crate::notifications::event(self, e, sid);
            crate::sounds::event(self, e, sid);
        }
        crate::speech::event(self, ty, data, sid);
        if ty.starts_with("session.inbox.") && !sid.is_empty() {
            let landed = self.inbox_landed(ty, data, sid);
            if landed {
                self.tail_moves(sid);
            }
            changed |= done.inbox | landed;
            crate::background::admitted(self, ty, data, sid);
        }
        if done.transcript && matches!(ty, "session.user.message" | "session.prompted") && !sid.is_empty() {
            crate::queue::prompt_delivered_landed(self, sid, data["messageID"].as_str().unwrap_or(""), done.inbox);
        }
        if ty.starts_with("shell.") {
            changed |= crate::subagents::shells::event(self, ty, data);
        }
        if opencode_kit::model::is_job_event(ty) {
            changed |= crate::subagents::jobs::event(self, ty, data);
        }
        if ty.starts_with("session.revert.") && !sid.is_empty() {
            changed |= done.revert | self.revert_landed(ty, data, sid);
            if done.reread_inbox {
                self.reread_inbox(sid);
            }
        }
        if !sid.is_empty() {
            self.pages_on_history_event(ty, sid);
        }
        if let Some(selected) = &done.selected {
            self.selected_landed(sid, selected);
        }
        let usage_changed = !changed && !done.info && done.usage_only && self.shows_session_usage(sid);
        changed |= done.info
            || (usage_changed
                && !tx
                    .as_deref_mut()
                    .is_some_and(|tx| crate::view::invalidate_session_header(self, tx)));
        if done.info {
            changed |= self.reconcile_child_tabs(tx.as_deref_mut());
        }
        if ty == "session.moved" && done.info {
            self.note_tab_titles();
            self.ensure_session_worktrees(sid, true);
        }
        if matches!(ty, "session.archived" | "session.unarchived" | "session.deleted") {
            self.session_search.invalidate();
        }
        if matches!(
            ty,
            "session.deleted"
                | "session.archived"
                | "session.unarchived"
                | "session.created"
                | "session.renamed"
                | "session.moved"
        ) {
            changed |= self.sync_home_project_sessions_event(
                &servers::runtime::active(self).clone(),
                ty,
                data,
                &done.deleted,
            );
        }
        // A transcript shows only in its own family's page, and a child's steady text/reasoning
        // deltas leave its parent card unchanged unless the child itself is open.
        changed |= done.transcript
            && (self.showing_transcript_directly(sid)
                || (done.child_summary && self.shows_transcript(sid)));
        if ty == "session.step.failed" {
            changed |= crate::free_limit::on_step_failed(self, data);
            if matches!(&*self.route, Route::Session { id, .. } if id.as_str() == sid) {
                changed |= crate::connect::on_step_failed(self, data);
                changed |= crate::rewind::limit_recall::recall_on_limit(self, sid, data);
            }
        }
        changed |=
            crate::go_limit::on_event(self, ty, sid, data, &done.deleted, done.selected.is_some());
        if !sid.is_empty() {
            match ty {
                "session.execution.started"
                | "session.inbox.delivered"
                | "session.prompted"
                | "session.user.message"
                    if self.showing_here(sid)
                        || rune::Tracked::untracked(&self.transcripts).contains_key(sid) =>
                {
                    let transcripts = rune::Tracked::untracked(&self.transcripts);
                    let reloads = self.transcript_edits.step_reloads();
                    if reloads.len() >= 64 {
                        reloads.retain(|id| transcripts.contains_key(id));
                    }
                    reloads.insert(sid.to_owned());
                }
                "session.deleted" => {
                    self.transcript_edits
                        .retain_gaps(|id| id != sid && !done.deleted.iter().any(|d| d == id));
                }
                t if is_execution_ended(t) && !is_shutdown_interrupt(ty, data) => {
                    self.transcript_edits.step_reloads().remove(sid);
                }
                "session.step.started" => {
                    if self.showing_here(sid) {
                        // Re-read only on the first step after a new execution, prompt, or inbox delivery,
                        // or when not yet synced/running or recovering from a stream gap.
                        let prompted = self.transcript_edits.step_reloads().remove(sid);
                        if prompted
                            || !rune::Tracked::untracked(&self.running).contains(sid)
                            || !rune::Tracked::untracked(&self.transcripts).contains_key(sid)
                            || !self.pages.sync.live(sid)
                            || self.transcript_edits.has_unhealed_gap(sid)
                        {
                            self.reload_session(sid);
                        }
                    } else if rune::Tracked::untracked(&self.transcripts).contains_key(sid)
                        && self.transcript_edits.has_unhealed_gap(sid)
                    {
                        self.transcript_edits.step_reloads().remove(sid);
                        self.reload_session(sid);
                    }
                }
                _ => {}
            }
        }
        if ty == "worktree.updated"
            && let Some(project) = data["projectID"].as_str()
        {
            self.worktree_updated(project);
        }
        if ty == "plugin.updated" {
            crate::settings::on_invalidate(self, crate::settings::SettingsInvalidation::PluginUpdated(data["eventLocation"]["directory"].as_str()));
            let srv = servers::runtime::active(self).clone();
            crate::plugin_host::on_sidecar_plugins_updated(self, &srv);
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
                if ty == "session.deleted"
                    && let Some(parent) = done.deleted_parent.as_deref()
                {
                    changed |= crate::surfaces::browser::rpc::on_descendant_removed(
                        self,
                        &srv,
                        parent,
                        tx.as_deref_mut(),
                    );
                }
            }
            "session.execution.started" if !sid.is_empty() => {
                let srv = servers::runtime::active(self).clone();
                crate::surfaces::browser::rpc::on_execution_started(self, &srv, sid);
            }
            t if is_execution_ended(t) && !is_shutdown_interrupt(ty, data) && !sid.is_empty() => {
                let srv = servers::runtime::active(self).clone();
                changed |= crate::surfaces::browser::rpc::on_execution_ended(
                    self,
                    &srv,
                    sid,
                    tx.as_deref_mut(),
                );
            }
            "location.shutdown" => {
                if let Some(dir) = data["eventLocation"]["directory"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                {
                    let srv = servers::runtime::active(self).clone();
                    crate::surfaces::browser::rpc::on_location_shutdown(self, &srv, dir);
                }
            }
            _ => {}
        }
        changed |= self.invalidate_catalogs_on_event(ty, data, tx);
        changed |= crate::session::meta::flags::on_sse_event(self, ty, data);
        if done.project || done.renamed {
            self.session_search.invalidate();
            changed = true;
        }
        changed
    }

    /// After `apply_status`, in this window: its sidebar's request times, its question dock and
    /// replies on their way. A focused window reports the open session's new idle mark viewed
    /// (`session_viewed::poll`).
    fn status_landed(&mut self, ty: &str, data: &Value) -> bool {
        match ty {
            "vcs.branch.updated" => {
                let Some(dir) = data["eventLocation"]["directory"].as_str() else {
                    return false;
                };
                let branch = data["branch"].as_str().map(str::to_owned);
                let server = servers::runtime::active(self).clone();
                let detached = branch.as_deref().is_none_or(str::is_empty);
                self.sidebar_inbox
                    .branches
                    .updated_vcs(&server, dir, branch.clone(), detached);
                crate::view::location_card::branch_updated(self, &server, dir, branch.clone());
                self.note_review_branch_updated(dir, branch);
                true
            }
            "permission.asked" | "form.created" => {
                let id = if data["form"].is_object() {
                    &data["form"]["id"]
                } else {
                    &data["id"]
                };
                if let Some(id) = id.as_str() {
                    self.sidebar_inbox.asked(id, event_ms(data, *self.now_ms));
                }
                false
            }
            "permission.replied" | "form.replied" | "form.cancelled" => {
                let rid = reply_request_id(ty, data);
                self.kernel
                    .slots
                    .get_mut(&crate::question::QUESTION)
                    .forget(rid);
                self.remove_permission_sent(rid);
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
            if let Some(b) = boundary.as_deref() {
                self.unpack_cold_for_revert(sid, b);
            }
            crate::windows::peer::touch(self);
            return true;
        }
        false
    }
}
