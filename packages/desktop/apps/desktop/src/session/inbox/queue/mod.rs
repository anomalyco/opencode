//! Desktop host adapter for `opencode-feature-inbox::queue` (`features/inbox`).

pub use opencode_feature_inbox::queue::*;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use opencode_feature_inbox::send_failed::SendFailedHost;
use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::client::{PathAttachment, Prompt, Write};
use opencode_kit::model::{Attachment, Delivery, Inbox, PromptComment, Transcript};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use rune::{KeyEvent, TextEdit, Tx};

use crate::{App, Route, Source};

/// Per-server queue state machines so `Half::swap` / `with_server` checkouts never mix sessions
/// across active and parked servers.
#[derive(Default)]
pub(crate) struct ServerQueues {
    by_server: HashMap<ServerKey, HashMap<String, machine::Queue>>,
    reveals: RefCell<HashMap<ServerKey, RowReveals>>,
    empty: HashMap<String, machine::Queue>,
    /// Window-scoped deadline currently armed under `QUEUE_TIMERS_WAKE_KEY`.
    armed_wake: Cell<Option<f64>>,
    /// Window-scoped composer → queue match, independent of the timeline's Pending gate.
    pub(crate) card: transfer::CardHandoff,
}

impl ServerQueues {
    pub(crate) fn next_card_key(&self, file: &str) -> String {
        self.card.next_key(file)
    }

    pub(crate) fn for_server(&self, server: &ServerKey) -> &HashMap<String, machine::Queue> {
        self.by_server.get(server).unwrap_or(&self.empty)
    }

    fn for_server_mut(&mut self, server: ServerKey) -> &mut HashMap<String, machine::Queue> {
        self.by_server.entry(server).or_default()
    }

    pub(crate) fn has(&self, app: &App, session: &str) -> bool {
        self.for_server(app.checkout.active_untracked()).contains_key(session)
    }

    pub(crate) fn has_active(&self, server: &ServerKey, session: &str) -> bool {
        self.for_server(server).get(session).is_some_and(|q| !q.is_prunable())
    }

    fn with_reveals(&self, server: &ServerKey, f: impl FnOnce(&RowReveals)) {
        let mut map = self.reveals.borrow_mut();
        if let Some(rev) = map.get(server) {
            f(rev);
            if rev.is_empty() { map.remove(server); }
        }
    }

    pub(crate) fn forget_reveals_session(&self, server: &ServerKey, session: &str) {
        self.with_reveals(server, |r| r.forget_session(session));
    }

    pub(crate) fn retain_reveals_sessions(&self, server: &ServerKey, keep: impl FnMut(&str) -> bool) {
        self.with_reveals(server, |r| r.retain_sessions(keep));
    }

    pub(crate) fn edit_any(&self, session: &str) -> Option<&machine::Edit> {
        self.by_server.values().find_map(|m| m.get(session).and_then(machine::Queue::edit))
    }

    fn server_editing(&self, session: &str) -> Option<ServerKey> {
        self.by_server
            .iter()
            .find(|(_, m)| m.get(session).is_some_and(|q| q.editing().is_some()))
            .map(|(k, _)| k.clone())
    }

    fn servers_with_edits(&self) -> Vec<ServerKey> {
        self.by_server
            .iter()
            .filter(|(_, m)| m.values().any(|q| q.editing().is_some()))
            .map(|(k, _)| k.clone())
            .collect()
    }
}

#[derive(Default)]
struct ServerDrags {
    by_server: HashMap<ServerKey, drag::Drag>,
    empty: drag::Drag,
}

#[derive(Default)]
struct ServerRuns {
    by_server: HashMap<ServerKey, run::Runs>,
    empty: run::Runs,
}

pub(crate) static QUEUE_OPS: Slot<ServerQueues> = Slot::new();
static QUEUE_DRAG: Slot<ServerDrags> = Slot::new();
static QUEUE_RUNS: Slot<ServerRuns> = Slot::new();
/// Stories hold a fixture's queue reply to show a change the server has not answered yet.
static QUEUE_HOLD: Slot<bool> = Slot::new();

/// Parked-server readiness probe for queue operation bounds and post-landing descent cleanup.
pub(crate) fn parked_readiness(
    s: &App,
    key: &ServerKey,
    now: f64,
    now_inst: rune::time::Instant,
) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness;
    let Some(ops) = s.kernel.slots.try_untracked(&QUEUE_OPS) else {
        return ParkedReadiness::Idle;
    };
    let mut out = ParkedReadiness::Idle;
    for q in ops.for_server(key).values() {
        if q.has_unsettled_descent() {
            return ParkedReadiness::ReadyNow;
        }
        if let Some(due) = q.wake_due() {
            out = out.merge(ParkedReadiness::from_clock_due(due, now, now_inst));
            if out.is_ready() {
                return out;
            }
        }
    }
    out
}

impl QueueHost for App {
    fn inboxes(&self) -> &HashMap<String, Inbox> {
        &self.inboxes
    }

    fn inboxes_mut(&mut self) -> &mut HashMap<String, Inbox> {
        &mut self.inboxes
    }

    fn transcripts(&self) -> &HashMap<String, Transcript> {
        &self.transcripts
    }

    fn transcripts_mut(&mut self) -> &mut HashMap<String, Transcript> {
        &mut self.transcripts
    }

    fn queue_ops(&self) -> &HashMap<String, machine::Queue> {
        self.kernel.slots.get(&QUEUE_OPS).for_server(self.checkout.active_untracked())
    }

    fn queue_ops_mut(&mut self) -> &mut HashMap<String, machine::Queue> {
        let key = self.checkout.active_untracked().clone();
        self.kernel.slots.get_mut(&QUEUE_OPS).for_server_mut(key)
    }

    fn queue_drag(&self) -> &drag::Drag {
        let drag = self.kernel.slots.get(&QUEUE_DRAG);
        drag.by_server.get(self.checkout.active_untracked()).unwrap_or(&drag.empty)
    }

    fn queue_drag_mut(&mut self) -> &mut drag::Drag {
        let key = self.checkout.active_untracked().clone();
        self.kernel.slots.get_mut(&QUEUE_DRAG).by_server.entry(key).or_default()
    }

    fn queue_runs(&self) -> &run::Runs {
        let runs = self.kernel.slots.get(&QUEUE_RUNS);
        runs.by_server.get(self.checkout.active_untracked()).unwrap_or(&runs.empty)
    }

    fn queue_runs_mut(&mut self) -> &mut run::Runs {
        let key = self.checkout.active_untracked().clone();
        self.kernel.slots.get_mut(&QUEUE_RUNS).by_server.entry(key).or_default()
    }

    fn queue_reveals(&self) -> RowReveals {
        let key = self.checkout.active_untracked();
        let mut map = self.kernel.slots.untracked(&QUEUE_OPS).reveals.borrow_mut();
        map.get(key).cloned().unwrap_or_else(|| {
            let r = RowReveals::default();
            map.insert(key.clone(), r.clone());
            r
        })
    }

    fn queue_card(&self) -> &transfer::CardHandoff {
        &self.kernel.slots.get(&QUEUE_OPS).card
    }

    fn queue_card_mut(&mut self) -> &mut transfer::CardHandoff {
        &mut self.kernel.slots.get_mut(&QUEUE_OPS).card
    }

    fn is_fixture(&self) -> bool {
        matches!(*self.source, Source::Fixture)
    }

    fn hold_queue_replies(&self) -> bool {
        *self.kernel.slots.get(&QUEUE_HOLD)
    }

    fn time_scale(&self) -> f32 {
        crate::knobs::time_scale(self)
    }

    fn launch_delivery(&self, from: &str, target: &str, id: &str, opens_turn: bool, tx: &mut Tx) {
        App::launch_visible_queue_row(from, target, id, opens_turn, tx);
    }

    fn timers_wake(&self) -> Option<&Cell<Option<f64>>> {
        Some(&self.kernel.slots.untracked(&QUEUE_OPS).armed_wake)
    }

    fn queue_flights(&self, session: &str) -> bool {
        self.tray_flights(session) && self.timeline_fx.ends.at_end(session)
    }

    fn tray_flights(&self, session: &str) -> bool {
        matches!(
            &*self.route,
            Route::Session { id, server }
                if id == session && *server == *self.checkout.active_untracked()
        ) && crate::view::session_timeline_visible(self)
            && (self.fixture_run.stage.is_some()
                || crate::session_state::view(self, session) == crate::session_state::View::Session)
            && !self.session_untracked(session).is_some_and(|i| i.parent.is_some())
            && !crate::location_missing::replaces_composer(self)
            && !self.dock_shown()
            && session_view::TimelineHost::smooth_timeline(self)
            && !session_view::TimelineHost::reduced_motion(self)
    }

    fn can_write(&self) -> bool {
        App::can_write(self)
    }

    fn is_read_only(&self) -> bool {
        matches!(*self.source, Source::Live { allow_send: false, .. })
    }

    fn write(&mut self, write: Write) -> bool {
        App::write(self, write)
    }

    fn write_quiet(&mut self, write: Write) -> Offered {
        use crate::session::inbox::send::Unsent;
        match App::write_quiet(self, write) {
            Ok(true) => Offered::Sent,
            Ok(false) | Err(Unsent::NoWriter) => Offered::NoWriter,
            Err(Unsent::ReadOnly) => Offered::ReadOnly,
        }
    }

    fn send_write(&self, session: &str, prompt: Prompt) -> Write {
        App::send_write(self, session, prompt)
    }

    fn composer(&self) -> &TextEdit {
        &self.composer
    }

    fn composer_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }

    fn has_pending_draft_blobs(&self, session: &str) -> bool {
        self.kernel.slots.untracked(&crate::restore::RESTORE).has_pending_draft_blobs(session)
    }

    fn composer_files(&self) -> &[Attachment] {
        &self.composer_ext.attach.files
    }

    fn take_composer_files(&mut self) -> Vec<Attachment> {
        std::mem::take(&mut self.composer_ext.attach.files)
    }

    fn composer_paths(&self) -> &[PathAttachment] {
        &self.composer_ext.attach.paths
    }

    fn extend_composer_paths(&mut self, paths: Vec<PathAttachment>) {
        self.composer_ext.attach.paths.extend(paths);
    }

    fn extend_composer_attachments(&mut self, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        self.composer_ext.attach.files.extend(files);
        self.composer_ext.attach.paths.extend(paths);
    }

    fn set_composer_attachments(&mut self, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        self.composer_ext.attach.files = files;
        self.composer_ext.attach.paths = paths;
    }

    fn composer_context(&self) -> &[opencode_runtime::ContextFile] {
        &self.composer_ext.attach.context
    }

    fn set_composer_context(&mut self, context: Vec<opencode_runtime::ContextFile>) {
        self.composer_ext.attach.context = context;
    }

    fn composer_quotes(&self) -> Vec<PromptComment> {
        self.kernel.slots.get(&crate::quote::QUOTE).quotes()
    }

    fn set_composer_quotes(&mut self, quotes: Vec<PromptComment>) {
        let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
        let _ = q.take();
        for c in quotes {
            q.push(c);
        }
    }

    fn composer_shell(&self) -> bool {
        self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
    }

    fn sync_composer_shell(&mut self, shell: bool) {
        if shell != self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
            use session_view::composer::mode::{Event, Mode};
            self.composer_mode(Event::Synced(if shell { Mode::Shell } else { Mode::Normal }));
        }
    }

    fn take_composer_comments(&mut self) -> Vec<PromptComment> {
        self.kernel.slots.get_mut(&crate::quote::QUOTE).take()
    }

    fn clear_line_comments(&mut self, session: &str) {
        App::clear_line_comments(self, session);
    }

    fn composer_holds_session(&self, session: &str) -> bool {
        crate::restore::composer_holds(self, session)
    }

    fn set_parked_draft(&mut self, session: &str, draft: machine::Draft) {
        if let Some(key) = crate::restore::draft_key(&Route::here(session.into())) {
            let mode = if draft.shell {
                session_view::composer::mode::Mode::Shell
            } else {
                session_view::composer::mode::Mode::Normal
            };
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(key.clone(), mode);
            let parked = crate::restore::Parked::from_parts(
                draft.entry.pills,
                Some(draft.caret.min(draft.entry.text.len())),
                draft.files,
                draft.paths,
                draft.context,
                draft.quotes,
            );
            self.park_draft(key, draft.entry.text, parked);
        }
    }

    fn merge_parked_draft(&mut self, session: &str, text: String, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        if let Some(key) = crate::restore::draft_key(&Route::here(session.into())) {
            let server = crate::servers::runtime::current();
            let r = self.kernel.slots.get_mut(&crate::restore::RESTORE);
            let current = r.draft_text_owned(&key).unwrap_or_default();
            let merged = machine::merged_text(&current, &text);
            r.set_draft_text(key.clone(), merged);
            if r.draft_owner(&key).is_none() { r.set_draft_owner(key.clone(), server); }
            let parked = r.parked.entry(key).or_default();
            parked.files.extend(files.into_iter().map(crate::restore::ParkedFile::loaded));
            parked.paths.extend(paths);
        }
    }

    fn edit_wire(&self) -> EditWire {
        let wire = self.mention_wire();
        EditWire {
            text: wire.text,
            display: wire.display,
            agents: wire.agents,
            skills: wire.skills,
            files: wire.files,
            attachment_mentions: wire.attachment_mentions,
        }
    }

    fn has_staged_revert(&self, session: &str) -> bool {
        self.session_untracked(session).is_some_and(opencode_kit::model::SessionInfo::has_revert)
    }

    fn dock_shown(&self) -> bool {
        App::dock_shown(self)
    }

    fn on_steered(&mut self, session: &str, id: &str) {
        self.steered(session, id);
    }

    fn on_steer_reverted(&mut self, session: &str, id: &str) {
        self.steer_reverted(session, id);
    }

    fn on_prompt_accepted(&mut self, session: &str, id: &str) -> bool {
        self.prompt_accepted(session, id)
    }

    fn on_inbox_changed(&mut self, session: &str) {
        crate::rewind::inbox_changed(self, session);
    }

    fn on_peer_touch(&mut self) {
        crate::windows::peer::touch(self);
    }

    fn offer_undo_removed(&mut self, session: &str, removed: Removed) {
        crate::undo::offer(self, opencode_i18n::t!("rune.undo.queueRemoved"), crate::undo::Undoable::Unqueued { session: session.to_owned(), removed });
    }

    fn queue_can_wait(&self, session: &str) -> bool {
        self.busy(session)
    }

    fn toast_failed_wire(&mut self, title: &str, error: &WireError) {
        crate::status_toast::failed_wire(self, title, error);
    }

    fn spawn_queue_job(&mut self, job: QueueJob) {
        let key = self.checkout.active_untracked().clone();
        match job {
            QueueJob::DeferFailed { session, attempt, now } => {
                self.later(Box::new(move |app: &mut App, tx| {
                    crate::servers::runtime::with_server(app, &key, |app| {
                        apply_reply(app, QueueReply::DeferredFailed { session, attempt, now }, tx);
                    });
                }));
            }
            QueueJob::Restore(task) => {
                self.job(move |srv| {
                    let reply = execute_restore(srv, task);
                    Box::new(move |app: &mut App, tx: &mut Tx| {
                        crate::servers::runtime::with_server(app, &key, |app| apply_reply(app, reply, tx));
                    })
                });
            }
            QueueJob::Rewrite(task) => {
                let deliver = self.deliverer();
                self.job(move |srv| {
                    let progress_key = key.clone();
                    let reply = execute_rewrite(srv, task, move |update| {
                        let k = progress_key.clone();
                        deliver(Box::new(move |app: &mut App, tx| {
                            crate::servers::runtime::with_server(app, &k, |app| apply_reply(app, update, tx));
                        }));
                    });
                    Box::new(move |app: &mut App, tx: &mut Tx| {
                        crate::servers::runtime::with_server(app, &key, |app| apply_reply(app, reply, tx));
                    })
                });
            }
        }
    }

    fn submit_alternate(&mut self, tx: &mut Tx) {
        self.submit(true, tx);
    }

    fn send_failed(&self) -> Option<&dyn SendFailedHost> {
        Some(self)
    }

    fn send_failed_mut(&mut self) -> Option<&mut dyn SendFailedHost> {
        Some(self)
    }
}

impl App {
    /// Holds (or releases) fixture queue replies so a story can show a change before its answer.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_hold_queue_replies(&mut self, hold: bool) {
        *self.kernel.slots.get_mut(&QUEUE_HOLD) = hold;
    }

    pub fn inbox_for(&self, session: &str) -> Option<&Inbox> {
        inbox_for(self, session)
    }

    /// Dispatches `Request::Inbox` for `session` on the active live request channel, recording an
    /// owner-scoped pending read only when `r.send(...)` succeeds (rolling back and pruning on failure).
    pub(crate) fn send_inbox_request(&mut self, session: &str) -> bool {
        let Source::Live { requests: Some(r), .. } = rune::Tracked::untracked(&self.source) else {
            return false;
        };
        let r = r.clone();
        let owner = crate::windows::peer::token(self);
        let since = self
            .inboxes
            .entry(session.to_owned())
            .or_default()
            .begin_list_read(owner);
        if r.send(opencode_kit::client::Request::Inbox { session: session.to_owned(), since }).is_ok() {
            true
        } else {
            if let Some(ib) = self.inboxes.get_mut(session) {
                ib.end_list_read(owner, since);
            }
            crate::shell::memory_reclaim::prune_settled_inbox(self, session);
            false
        }
    }

    /// Releases this window's read. Only current replies may promote a start or merge rows.
    pub(crate) fn settle_inbox_read(
        &mut self,
        session: &str,
        since: u64,
        rows: Option<&[serde_json::Value]>,
        tx: &mut Tx,
    ) -> bool {
        let owner = crate::windows::peer::token(self);
        let accepted = rune::Tracked::untracked(&self.inboxes)
            .get(session)
            .is_some_and(|ib| ib.accepts_list_read(owner, since));
        if accepted && let Some(items) = rows {
            if self.queue.starts.has(session) {
                self.promote_start(session, None, tx);
            }
            self.inbox_listed(session, items, since);
        }
        if let Some(ib) = self.inboxes.get_mut(session) {
            ib.end_list_read(owner, since);
        }
        crate::shell::memory_reclaim::prune_settled_inbox(self, session);
        accepted
    }

    /// Clears all pending `Request::Inbox` reads across `self.inboxes` on connection reset,
    /// immediately pruning any drained unkept entries.
    pub(crate) fn clear_inbox_list_reads(&mut self) {
        if !rune::Tracked::untracked(&self.inboxes)
            .values()
            .any(Inbox::has_pending_list_read)
        {
            return;
        }
        let cleared: Vec<String> = self
            .inboxes
            .iter_mut()
            .filter_map(|(sid, ib)| ib.clear_list_reads().then(|| sid.clone()))
            .collect();
        for sid in &cleared {
            crate::shell::memory_reclaim::prune_settled_inbox(self, sid);
        }
    }

    pub fn admit(&mut self, session: &str, prompt: Prompt, delivery: Delivery) {
        admit(self, session, prompt, delivery);
    }

    pub fn admit_with(&mut self, session: &str, prompt: Prompt, delivery: Delivery, first: bool) -> bool {
        admit_with(self, session, prompt, delivery, first)
    }

    pub fn first_queued(&mut self, session: &str, id: &str, after: Vec<String>, force: bool) {
        first_queued(self, session, id, after, force);
    }

    pub fn steer_first_queued(&mut self, session: &str) {
        steer_first(self, session);
    }

    pub fn steer_queued(&mut self, session: &str, id: &str) {
        steer_queued(self, session, id);
    }

    pub fn queue_pending(&mut self, session: &str, id: &str, tx: &mut Tx) {
        queue_pending(self, session, id, tx);
    }

    pub fn withdraw(&mut self, session: &str, id: &str, tx: &mut Tx) {
        withdraw(self, session, id, tx);
    }

    pub(crate) fn unwithdraw(&mut self, session: &str, removed: Removed) {
        unwithdraw(self, session, removed);
    }

    pub fn undo_queued(&mut self, session: &str, id: &str) {
        undo_queued(self, session, id);
    }

    pub fn reorder_queued(&mut self, session: &str, ids: Vec<String>) {
        reorder_queued(self, session, ids);
    }

    pub(crate) fn queue_settled(&mut self, session: &str, attempt: u32, result: Result<(), Option<WireError>>, tx: Option<&mut Tx>) {
        queue_settled(self, session, attempt, result, tx);
    }

    pub(crate) fn queue_timers(&mut self, tx: &mut Tx) -> bool {
        poll_timers(self, tx)
    }

    pub(crate) fn queue_timers_parked(&mut self, tx: &mut Tx) -> bool {
        poll_timers_parked(self, tx)
    }

    /// True when `session`'s composer or parked draft slot belongs strictly to `server` (window-wide, not swapped by `Half::swap`).
    fn owns_queue_draft(&self, server: &ServerKey, session: &str) -> bool {
        let Some(r) = self.kernel.slots.try_untracked(&crate::restore::RESTORE) else { return false };
        match (r.shown.as_deref(), rune::Tracked::untracked(&self.route)) {
            (Some(s), _) if s == session => r.shown_server() == Some(server),
            (None, Route::Session { server: sv, id }) if id == session => sv == server,
            (None, Route::Draft(id)) if id == session => false,
            _ => r.draft_owner(session) == Some(server) && { let t = rune::Tracked::untracked(&self.tabs); t.iter().any(|x| !x.is_draft() && x.server == *server && x.id == session) && !t.iter().any(|x| !x.is_draft() && x.server != *server && x.id == session) },
        }
    }

    pub(crate) fn forget_server_queues(&mut self, server: &ServerKey) {
        if *server == *self.checkout.active_untracked() && crate::windows::peer::is_unjoined(self) {
            self.clear_inbox_list_reads();
        }
        if let Some(mut runs) = self.kernel.slots.get_mut(&QUEUE_RUNS).by_server.remove(server) { runs.abort_all(); }
        let slot = self.kernel.slots.get_mut(&QUEUE_OPS);
        slot.reveals.borrow_mut().remove(server);
        if let Some(ops) = slot.by_server.remove(server) {
            let mut editing: Vec<_> = ops.into_iter().filter(|(sid, q)| q.editing().is_some() && self.owns_queue_draft(server, sid)).collect();
            let restore = |s: &mut App, items: &mut Vec<(String, machine::Queue)>| { for (sid, mut q) in items.drain(..) { leave_removed_queue(s, &sid, &mut q); } };
            if !editing.is_empty() && crate::servers::runtime::with_server_no_snap(self, server, |s| restore(s, &mut editing)).is_none() { restore(self, &mut editing); }
        }
        self.kernel.slots.get_mut(&QUEUE_DRAG).by_server.remove(server);
    }

    pub(crate) fn forget_session_queues(&mut self, ids: &[String]) {
        let server = self.checkout.active_untracked().clone();
        for id in ids {
            leave_edit(self, id);
            self.queue_runs_mut().abort_session(id);
            self.queue_ops_mut().remove(id);
            if let Some(ops) = self.kernel.slots.try_untracked(&QUEUE_OPS) { ops.forget_reveals_session(&server, id); }
        }
    }

    pub fn apply_inbox(&mut self, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
        apply_inbox(self, ty, data, sid)
    }

    pub fn inbox_landed(&mut self, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
        inbox_landed(self, ty, data, sid)
    }

    pub fn inbox_listed(&mut self, sid: &str, rows: &[serde_json::Value], since: u64) {
        inbox_listed(self, sid, rows, since);
    }

    pub fn settle_inbox(&mut self, session: &str, fetched: &[String]) {
        settle_inbox(self, session, fetched);
    }

    pub fn queue_editing(&self) -> Option<&str> {
        editing(self)
    }

    pub fn edit_queued(&mut self, session: &str, id: &str) -> bool {
        edit_queued(self, session, id)
    }

    pub fn confirm_queue_edit(&mut self, alternate: bool) -> ConfirmedEdit {
        confirm_edit(self, alternate)
    }

    pub(crate) fn park_queue_edit(&mut self, session: &str) {
        if self.queue_ops().get(session).and_then(machine::Queue::editing).is_some() {
            park_edit(self, session);
        } else if let Some(key) = self.kernel.slots.untracked(&QUEUE_OPS).server_editing(session) {
            crate::servers::runtime::with_server_no_snap(self, &key, |s| park_edit(s, session));
        }
    }

    pub(crate) fn resume_queue_edit(&mut self, session: &str) {
        if self.queue_ops().get(session).and_then(machine::Queue::editing).is_some() {
            resume_edit(self, session);
        } else if let Some(key) = self.kernel.slots.untracked(&QUEUE_OPS).server_editing(session) {
            crate::servers::runtime::with_server_no_snap(self, &key, |s| resume_edit(s, session));
        }
    }

    /// Leaves any active queue edit for `session` on the currently checked-out server only.
    pub(crate) fn leave_session_queue_edit_local(&mut self, session: &str) {
        if self.queue_ops().get(session).and_then(machine::Queue::editing).is_some() {
            leave_edit(self, session);
        }
    }

    pub(crate) fn leave_session_queue_edit(&mut self, session: &str) {
        if self.queue_ops().get(session).and_then(machine::Queue::editing).is_some() {
            leave_edit(self, session);
        } else if let Some(key) = self.kernel.slots.untracked(&QUEUE_OPS).server_editing(session) {
            crate::servers::runtime::with_server_no_snap(self, &key, |s| leave_edit(s, session));
        }
    }

    pub(crate) fn leave_queue_edits(&mut self) {
        for key in self.kernel.slots.untracked(&QUEUE_OPS).servers_with_edits() {
            crate::servers::runtime::with_server_no_snap(self, &key, |s| leave_edits(s));
        }
    }

    pub(crate) fn active_queue_edit_stash(
        &self,
        session: &str,
    ) -> Option<(
        opencode_runtime::SavedDraft,
        Vec<opencode_runtime::ContextFile>,
        session_view::composer::mode::Mode,
    )> {
        if !crate::restore::composer_holds(self, session) {
            return None;
        }
        let edit = self
            .queue_ops()
            .get(session)
            .and_then(machine::Queue::edit)
            .or_else(|| self.kernel.slots.get(&QUEUE_OPS).edit_any(session))?;
        let stash = &edit.stash;
        let mode = if stash.shell {
            session_view::composer::mode::Mode::Shell
        } else {
            session_view::composer::mode::Mode::Normal
        };
        Some((
            opencode_runtime::SavedDraft {
                entry: opencode_runtime::Entry {
                    text: stash.entry.text.clone(),
                    pills: stash.entry.pills.clone(),
                },
                caret: stash.caret,
                files: stash.files.clone(),
                paths: stash.paths.clone(),
                quotes: stash.quotes.clone(),
            },
            stash.context.clone(),
            mode,
        ))
    }

    pub(crate) fn queue_edit_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        key(self, ev, tx)
    }

}

/// Kernel feature registration for the session prompt queue and durable prompt outbox.
pub struct InboxFeature;

impl Feature<App> for InboxFeature {
    fn id(&self) -> &'static str {
        "feature.inbox"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&QUEUE_OPS)
            .register_slot(&QUEUE_DRAG)
            .register_slot(&QUEUE_RUNS)
            .register_slot(&QUEUE_HOLD);
        builder.register_escape_layer(
            EscapeLayer::new(
                "escape.run",
                crate::overlays::escape_band::SESSION_ACTION,
                crate::stop::escape_stops,
                |s, ev, tx| {
                    crate::stop::key(s, ev, tx);
                },
            )
            .after("escape.opening"),
        );
        // Precaution: shares `App::toast` with `app.output_errors`.
        builder
            .schedule(crate::tick::stage::INGEST_PAGES, "inbox.sends", |s, _, _| s.poll_sends())
            .after("app.output_errors")
            .per_server(|s, _, _| {
                s.poll_sends();
                false
            });
        // Known: `inbox.sends` (`take_mail`/receipts) unblocks `pump_outbox`.
        builder
            .schedule(crate::tick::stage::INGEST_PAGES, "inbox.outbox", |s, _, tx| {
                s.tick_outbox(tx)
            })
            .after("inbox.sends")
            .per_server(|s, _, tx| {
                s.tick_outbox(tx);
                false
            });
    }
}
