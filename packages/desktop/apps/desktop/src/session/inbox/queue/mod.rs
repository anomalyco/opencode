//! Desktop host adapter for `opencode-feature-inbox::queue` (`features/inbox`).
//!
//! `QUEUE_OPS`, `QUEUE_DRAG`, `QUEUE_RUNS`, and `QUEUE_HOLD` stay registered eagerly at `Default`
//! so direct `StateSlots` readers and `ServerQueues` accessors remain `O(1)` without a split guard.
//! All interactive queue workflows, `panel`, edit/drag/rewrite handlers, inbox reconciliation,
//! and `<App as QueueHost>` vtable dispatch sit behind `#[rune::split("inbox")]` in [`split`];
//! `opencode-feature-inbox::send_failed` sits behind `#[rune::split("inbox_send_failed")]`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod drafts;
#[cfg(target_arch = "wasm32")]
mod rewrite_split;
// Keep `queue*` scenes registered without `stories` for `pgo-train-macos.sh` (`--scene queue`).
#[cfg(not(target_arch = "wasm32"))]
mod scenes;
pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

pub(crate) use drafts::owns_session_draft;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_inbox::queue::base_rows;
pub use opencode_feature_inbox::queue::{
    ConfirmedEdit, QueueHost, TimelineEnds, delivered_ends, ends_for, machine, pending_label,
    row_key, row_key_id,
};

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_inbox::queue::{execute_restore, execute_rewrite};
use opencode_feature_inbox::queue::{
    EditWire, Offered, QueueJob, QueueReply, Removed, RowReveals, apply_reply, drag, run,
};
use opencode_feature_inbox::send_failed::SendFailedHost;
use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::client::{PathAttachment, Prompt, Write};
use opencode_kit::model::{Attachment, Delivery, Inbox, InboxItem, PromptComment, Transcript};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::palette::Pal;
use rune::{El, KeyEvent, TextEdit, Tx};
use rustc_hash::FxHashMap;

use crate::{App, Route, Source};

/// Split-safe facade for `opencode_feature_inbox::queue::view`.
pub mod view {
    use rune::{Live, Tx};

    use crate::App;

    pub fn enqueue_target(host: &mut App, session: &str, id: &str, tx: &mut Tx) -> Option<(String, Live<f32>)> {
        super::split::enqueue_target(host, session, id, tx)
    }
}

/// Split-safe facade for `opencode_feature_inbox::queue::transfer`.
pub mod transfer {
    use opencode_ui::palette::Pal;
    use rune::{El, Tx};

    use crate::App;

    pub fn enqueue_card(host: &mut App, session: &str, prompt: &str, file: &str, caption: impl Fn(&Pal) -> El + 'static, tx: &mut Tx) {
        super::split::enqueue_card(host, session, prompt, file, caption, tx);
    }
}

pub fn rows(host: &App, session: &str) -> Vec<machine::Row> { split::rows(host, session) }

/// Whether [`rows`] would return at least one visible row, without allocating or reading labels.
pub fn has_rows(host: &App, session: &str) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if split::ready_module(host).is_none() {
        return !crate::send_failed::split::rows(host, session).is_empty();
    }
    let inbox = host.inboxes.get(session);
    match host.kernel.slots.get(&QUEUE_OPS).for_server(host.checkout.active_untracked()).get(session) {
        Some(q) => q.has_rows(inbox),
        None => inbox.is_some_and(|i| i.queued().next().is_some()),
    }
}
pub fn panel(host: &App, p: &Pal, session: &str, busy: bool) -> El { split::panel(host, p, session, busy) }

pub fn alternate_hint_for_room<H: QueueHost + 'static>(p: &Pal, room_key: &str, sm: bool, steer: bool, has_queue: bool) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { opencode_feature_inbox::queue::alternate_hint_for_room::<H>(p, room_key, sm, steer, has_queue) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::send_failed::fallback::alternate_hint_fallback::<H>(p, room_key, sm, steer, has_queue) }
}

pub fn dismiss_row(host: &App, session: &str, tx: Option<&mut Tx>) { split::dismiss_row(host, session, tx); }
pub fn flush_descents(host: &mut App, tx: &mut Tx) -> bool { split::flush_descents(host, tx) }
pub fn first_steerable(host: &App, session: &str) -> Option<machine::Row> { split::first_steerable(host, session) }
pub fn launch_row_steer(host: &App, session: &str, from: &str, id: &str, target: &str, tx: &mut Tx) { split::launch_row_steer(host, session, from, id, target, tx); }
pub fn prompt_delivered(host: &mut App, sid: &str, id: &str) -> Option<InboxItem> {
    let item = split::prompt_delivered(host, sid, id);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    rewrite_split::prune_first_for_session(host, sid);
    item
}
pub fn prompt_delivered_landed(host: &mut App, sid: &str, id: &str, had_inbox: bool) { split::prompt_delivered_landed(host, sid, id, had_inbox); }
pub(super) fn park_edit(host: &mut App, session: &str) { split::park_edit(host, session); }
pub(super) fn resume_edit(host: &mut App, session: &str) { split::resume_edit(host, session); }
pub(super) fn leave_edit(host: &mut App, session: &str) { split::leave_edit(host, session); }
pub(super) fn leave_edits(host: &mut App) { split::leave_edits(host); }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn flush_pending_rewrite_undo(s: &mut App) { rewrite_split::flush_for_hide(s); }

pub(super) fn composer_draft(host: &App) -> machine::Draft {
    let composer = QueueHost::composer(host);
    machine::Draft {
        entry: opencode_ui::prompt_history::Entry::of(composer),
        caret: composer.range().1,
        files: QueueHost::composer_files(host).to_vec(),
        paths: QueueHost::composer_paths(host).to_vec(),
        context: QueueHost::composer_context(host).to_vec(),
        quotes: QueueHost::composer_quotes(host),
        shell: QueueHost::composer_shell(host),
    }
}

/// Per-server queue state machines so `Half::swap` / `with_server` checkouts never mix sessions
/// across active and parked servers.
#[derive(Default)]
pub(crate) struct ServerQueues {
    by_server: FxHashMap<ServerKey, HashMap<String, machine::Queue>>,
    /// Queue drafts parked per server when another server owned the shared `RESTORE` slot.
    parked_drafts: FxHashMap<ServerKey, FxHashMap<String, drafts::ParkedDraft>>,
    /// Monotonic revision bumped whenever `parked_drafts` mutates (for full draft syncs).
    parked_drafts_rev: u64,
    /// Skips `resume_queue_edit` right after `park_queue_edit` ignores an alias-equivalent
    /// same-session server transition in `show_draft`.
    alias_resume_skip: RefCell<Option<(ServerKey, String)>>,
    reveals: RefCell<FxHashMap<ServerKey, RowReveals>>,
    empty: HashMap<String, machine::Queue>,
    /// Window-scoped deadline currently armed under `QUEUE_TIMERS_WAKE_KEY`.
    armed_wake: Cell<Option<f64>>,
    /// Window-scoped composer → queue match, independent of the timeline's Pending gate.
    pub(crate) card: opencode_feature_inbox::queue::transfer::CardHandoff,
}

impl ServerQueues {
    pub(crate) fn next_card_key(&self, file: &str) -> String { self.card.next_key(file) }
    pub(crate) fn parked_drafts_rev(&self) -> u64 { self.parked_drafts_rev }
    pub(crate) fn for_server(&self, server: &ServerKey) -> &HashMap<String, machine::Queue> { peer_get(&self.by_server, server).unwrap_or(&self.empty) }

    fn for_server_mut(&mut self, server: ServerKey) -> &mut HashMap<String, machine::Queue> {
        let key = peer_key(&self.by_server, &server).unwrap_or(server);
        self.by_server.entry(key).or_default()
    }

    pub(crate) fn has(&self, app: &App, session: &str) -> bool { self.for_server(app.checkout.active_untracked()).contains_key(session) }
    pub(crate) fn has_active(&self, server: &ServerKey, session: &str) -> bool { self.for_server(server).get(session).is_some_and(|q| !q.is_prunable()) }

    fn with_reveals(&self, server: &ServerKey, f: impl FnOnce(&RowReveals)) {
        let mut map = self.reveals.borrow_mut();
        let Some(key) = peer_key(&map, server) else { return };
        let empty = map.get(&key).is_some_and(|rev| { f(rev); rev.is_empty() });
        if empty { map.remove(&key); }
    }

    pub(crate) fn forget_reveals_session(&self, server: &ServerKey, session: &str) { self.with_reveals(server, |r| r.forget_session(session)); }
    pub(crate) fn retain_reveals_sessions(&self, server: &ServerKey, keep: impl FnMut(&str) -> bool) { self.with_reveals(server, |r| r.retain_sessions(keep)); }

    pub(crate) fn edit_any(&self, session: &str) -> Option<&machine::Edit> {
        let current = crate::servers::runtime::current();
        self.for_server(&current).get(session).and_then(machine::Queue::edit)
    }

    pub(super) fn server_editing_for(&self, server: &ServerKey, session: &str) -> Option<ServerKey> {
        self.by_server
            .iter()
            .find(|(k, m)| crate::servers::runtime::same_peer_key(k, server) && m.get(session).is_some_and(|q| q.editing().is_some()))
            .map(|(k, _)| k.clone())
    }

    pub(super) fn unique_server_editing(&self, session: &str) -> Option<ServerKey> {
        let mut found: Option<&ServerKey> = None;
        for (k, m) in &self.by_server {
            if m.get(session).is_some_and(|q| q.editing().is_some()) {
                match found {
                    None => found = Some(k),
                    Some(prev) if crate::servers::runtime::same_peer_key(prev, k) => {}
                    Some(_) => return None,
                }
            }
        }
        found.cloned()
    }

    pub(crate) fn has_edit(&self, session: &str) -> bool { self.by_server.values().any(|m| m.get(session).is_some_and(|q| q.editing().is_some())) }

    pub(super) fn servers_with_edits(&self) -> Vec<ServerKey> {
        self.by_server.iter().filter(|(_, m)| m.values().any(|q| q.editing().is_some())).map(|(k, _)| k.clone()).collect()
    }
}

fn peer_key<V>(map: &FxHashMap<ServerKey, V>, server: &ServerKey) -> Option<ServerKey> {
    if map.contains_key(server) {
        Some(server.clone())
    } else {
        map.keys().find(|k| crate::servers::runtime::same_peer_key(k, server)).cloned()
    }
}

fn peer_get<'a, V>(map: &'a FxHashMap<ServerKey, V>, server: &ServerKey) -> Option<&'a V> {
    map.get(server).or_else(|| map.iter().find(|(k, _)| crate::servers::runtime::same_peer_key(k, server)).map(|(_, v)| v))
}

#[derive(Default)]
struct ServerDrags {
    by_server: FxHashMap<ServerKey, drag::Drag>,
    empty: drag::Drag,
}

#[derive(Default)]
struct ServerRuns {
    by_server: FxHashMap<ServerKey, run::Runs>,
    empty: run::Runs,
}

pub(crate) static QUEUE_OPS: Slot<ServerQueues> = Slot::new();
static QUEUE_DRAG: Slot<ServerDrags> = Slot::new();
static QUEUE_RUNS: Slot<ServerRuns> = Slot::new();
/// Stories hold a fixture's queue reply to show a change the server has not answered yet.
static QUEUE_HOLD: Slot<bool> = Slot::new();

/// Parked-server readiness probe for queue operation bounds and post-landing descent cleanup.
pub(crate) fn parked_readiness(s: &App, key: &ServerKey, now: f64, now_inst: rune::time::Instant) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness;
    let Some(ops) = s.kernel.slots.try_untracked(&QUEUE_OPS) else { return ParkedReadiness::Idle };
    let mut out = ParkedReadiness::Idle;
    for q in ops.for_server(key).values() {
        if q.has_unsettled_descent() { return ParkedReadiness::ReadyNow; }
        if let Some(due) = q.wake_due() {
            out = out.merge(ParkedReadiness::from_clock_due(due, now, now_inst));
            if out.is_ready() { return out; }
        }
    }
    out
}

impl QueueHost for App {
    fn inboxes(&self) -> &HashMap<String, Inbox> { &self.inboxes }
    fn inboxes_mut(&mut self) -> &mut HashMap<String, Inbox> { &mut self.inboxes }
    fn transcripts(&self) -> &HashMap<String, Transcript> { &self.transcripts }
    fn transcripts_mut(&mut self) -> &mut HashMap<String, Transcript> { &mut self.transcripts }
    fn queue_ops(&self) -> &HashMap<String, machine::Queue> { self.kernel.slots.get(&QUEUE_OPS).for_server(self.checkout.active_untracked()) }
    fn queue_ops_mut(&mut self) -> &mut HashMap<String, machine::Queue> {
        let key = self.checkout.active_untracked().clone();
        self.kernel.slots.get_mut(&QUEUE_OPS).for_server_mut(key)
    }
    fn queue_drag(&self) -> &drag::Drag {
        let drag = self.kernel.slots.get(&QUEUE_DRAG);
        peer_get(&drag.by_server, self.checkout.active_untracked()).unwrap_or(&drag.empty)
    }
    fn queue_drag_mut(&mut self) -> &mut drag::Drag {
        let server = self.checkout.active_untracked().clone();
        let by = &mut self.kernel.slots.get_mut(&QUEUE_DRAG).by_server;
        let key = peer_key(by, &server).unwrap_or(server);
        by.entry(key).or_default()
    }
    fn queue_runs(&self) -> &run::Runs {
        let runs = self.kernel.slots.get(&QUEUE_RUNS);
        peer_get(&runs.by_server, self.checkout.active_untracked()).unwrap_or(&runs.empty)
    }
    fn queue_runs_mut(&mut self) -> &mut run::Runs {
        let server = self.checkout.active_untracked().clone();
        let by = &mut self.kernel.slots.get_mut(&QUEUE_RUNS).by_server;
        let key = peer_key(by, &server).unwrap_or(server);
        by.entry(key).or_default()
    }
    fn queue_reveals(&self) -> RowReveals {
        let key = self.checkout.active_untracked();
        let mut map = self.kernel.slots.untracked(&QUEUE_OPS).reveals.borrow_mut();
        if let Some(r) = peer_get(&map, key) { return r.clone(); }
        let r = RowReveals::default();
        map.insert(key.clone(), r.clone());
        r
    }
    fn queue_card(&self) -> &opencode_feature_inbox::queue::transfer::CardHandoff { &self.kernel.slots.get(&QUEUE_OPS).card }
    fn queue_card_mut(&mut self) -> &mut opencode_feature_inbox::queue::transfer::CardHandoff { &mut self.kernel.slots.get_mut(&QUEUE_OPS).card }
    fn is_fixture(&self) -> bool { matches!(*self.source, Source::Fixture) }
    fn hold_queue_replies(&self) -> bool { *self.kernel.slots.get(&QUEUE_HOLD) }
    fn time_scale(&self) -> f32 { crate::knobs::time_scale(self) }
    fn launch_delivery(&self, from: &str, target: &str, id: &str, opens_turn: bool, tx: &mut Tx) { App::launch_visible_queue_row(from, target, id, opens_turn, tx); }
    fn timers_wake(&self) -> Option<&Cell<Option<f64>>> { Some(&self.kernel.slots.untracked(&QUEUE_OPS).armed_wake) }
    fn queue_flights(&self, session: &str) -> bool { self.tray_flights(session) && self.timeline_fx.ends.at_end(session) }
    fn tray_flights(&self, session: &str) -> bool {
        matches!(
            &*self.route,
            Route::Session { id, server }
                if id == session && crate::servers::runtime::same_peer_key(server, self.checkout.active_untracked())
        ) && crate::view::session_timeline_visible(self)
            && (self.fixture_run.stage.is_some()
                || crate::session_state::view(self, session) == crate::session_state::View::Session)
            && !self.session_untracked(session).is_some_and(|i| i.parent.is_some())
            && !crate::location_missing::replaces_composer(self)
            && !self.dock_shown()
            && session_view::TimelineHost::smooth_timeline(self)
            && !session_view::TimelineHost::reduced_motion(self)
    }
    fn can_write(&self) -> bool { App::can_write(self) }
    fn is_read_only(&self) -> bool { matches!(*self.source, Source::Live { allow_send: false, .. }) }
    fn write(&mut self, write: Write) -> bool { App::write(self, write) }
    fn write_quiet(&mut self, write: Write) -> Offered {
        use crate::session::inbox::send::Unsent;
        match App::write_quiet(self, write) {
            Ok(true) => Offered::Sent,
            Ok(false) | Err(Unsent::NoWriter) => Offered::NoWriter,
            Err(Unsent::ReadOnly) => Offered::ReadOnly,
        }
    }
    fn send_write(&self, session: &str, prompt: Prompt) -> Write { App::send_write(self, session, prompt) }
    fn composer(&self) -> &TextEdit { &self.composer }
    fn composer_mut(&mut self) -> &mut TextEdit { &mut self.composer }
    fn has_pending_draft_blobs(&self, session: &str) -> bool { self.kernel.slots.untracked(&crate::restore::RESTORE).has_pending_draft_blobs(session) }
    fn composer_files(&self) -> &[Attachment] { &self.composer_ext.attach.files }
    fn take_composer_files(&mut self) -> Vec<Attachment> { std::mem::take(&mut self.composer_ext.attach.files) }
    fn composer_paths(&self) -> &[PathAttachment] { &self.composer_ext.attach.paths }
    fn extend_composer_paths(&mut self, paths: Vec<PathAttachment>) { self.composer_ext.attach.paths.extend(paths); }
    fn extend_composer_attachments(&mut self, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        self.composer_ext.attach.files.extend(files);
        self.composer_ext.attach.paths.extend(paths);
    }
    fn set_composer_attachments(&mut self, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        self.composer_ext.attach.files = files;
        self.composer_ext.attach.paths = paths;
    }
    fn composer_context(&self) -> &[opencode_runtime::ContextFile] { &self.composer_ext.attach.context }
    fn set_composer_context(&mut self, context: Vec<opencode_runtime::ContextFile>) { self.composer_ext.attach.context = context; }
    fn composer_quotes(&self) -> Vec<PromptComment> { self.kernel.slots.get(&crate::quote::QUOTE).quotes() }
    fn set_composer_quotes(&mut self, quotes: Vec<PromptComment>) {
        let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
        let _ = q.take();
        for c in quotes { q.push(c); }
    }
    fn composer_shell(&self) -> bool { self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() }
    fn sync_composer_shell(&mut self, shell: bool) {
        if shell != self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
            use session_view::composer::mode::{Event, Mode};
            self.composer_mode(Event::Synced(if shell { Mode::Shell } else { Mode::Normal }));
        }
    }
    fn take_composer_comments(&mut self) -> Vec<PromptComment> { self.kernel.slots.get_mut(&crate::quote::QUOTE).take() }
    fn clear_line_comments(&mut self, session: &str) { App::clear_line_comments(self, session); }
    fn composer_holds_session(&self, session: &str) -> bool { drafts::composer_holds_session(self, session) }
    fn set_parked_draft(&mut self, session: &str, draft: machine::Draft) { drafts::set_parked_draft(self, session, draft); }
    fn merge_parked_draft(&mut self, session: &str, text: String, files: Vec<Attachment>, paths: Vec<PathAttachment>) { drafts::merge_parked_draft(self, session, text, files, paths); }
    fn edit_wire(&self) -> EditWire {
        let wire = self.mention_wire();
        EditWire { text: wire.text, display: wire.display, agents: wire.agents, skills: wire.skills, files: wire.files, attachment_mentions: wire.attachment_mentions }
    }
    fn has_staged_revert(&self, session: &str) -> bool { self.session_untracked(session).is_some_and(opencode_kit::model::SessionInfo::has_revert) }
    fn dock_shown(&self) -> bool { App::dock_shown(self) }
    fn on_steered(&mut self, session: &str, id: &str) { self.steered(session, id); }
    fn on_steer_reverted(&mut self, session: &str, id: &str) { self.steer_reverted(session, id); }
    fn on_prompt_accepted(&mut self, session: &str, id: &str) -> bool { self.prompt_accepted(session, id) }
    fn on_inbox_changed(&mut self, session: &str) { crate::rewind::inbox_changed(self, session); }
    fn on_peer_touch(&mut self) { crate::windows::peer::touch(self); }
    fn offer_undo_removed(&mut self, session: &str, removed: Removed) {
        let server = self.checkout.active_untracked().clone();
        crate::undo::offer(self, opencode_i18n::t!("rune.undo.queueRemoved"), crate::undo::Undoable::Unqueued { server, session: session.to_owned(), removed });
    }
    fn queue_can_wait(&self, session: &str) -> bool { self.busy(session) }
    fn toast_failed_wire(&mut self, title: &str, error: &WireError) { crate::status_toast::failed_wire(self, title, error); }
    fn spawn_queue_job(&mut self, job: QueueJob) {
        let key = self.checkout.active_untracked().clone();
        match job {
            QueueJob::DeferFailed { session, attempt, now } => self.later(Box::new(move |app: &mut App, tx| {
                crate::servers::runtime::with_server(app, &key, |app| apply_reply(app, QueueReply::DeferredFailed { session, attempt, now }, tx));
            })),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            QueueJob::Restore(task) => rewrite_split::spawn_restore(self, key, task, |app, reply, tx| apply_reply(app, reply, tx)),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            QueueJob::Rewrite(task) => rewrite_split::spawn_rewrite(self, key, task, |app, reply, tx| apply_reply(app, reply, tx)),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            QueueJob::Restore(task) => self.job_async(move |srv| async move {
                let reply = execute_restore(&srv, task).await;
                Box::new(move |app: &mut App, tx: &mut Tx| {
                    crate::servers::runtime::with_server(app, &key, |app| apply_reply(app, reply, tx));
                }) as crate::jobs::Apply
            }),
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            QueueJob::Rewrite(task) => {
                let deliver = self.deliverer();
                self.job_async(move |srv| async move {
                    let progress_key = key.clone();
                    let reply = execute_rewrite(&srv, task, move |update| {
                        let k = progress_key.clone();
                        deliver(Box::new(move |app: &mut App, tx| {
                            crate::servers::runtime::with_server(app, &k, |app| apply_reply(app, update, tx));
                        }));
                    })
                    .await;
                    Box::new(move |app: &mut App, tx: &mut Tx| {
                        crate::servers::runtime::with_server(app, &key, |app| apply_reply(app, reply, tx));
                    }) as crate::jobs::Apply
                });
            }
        }
    }
    fn submit_alternate(&mut self, tx: &mut Tx) { self.submit(true, tx); }
    fn send_failed(&self) -> Option<&dyn SendFailedHost> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { Some(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::send_failed::outbox_split::as_host(self) }
    }
    fn send_failed_mut(&mut self) -> Option<&mut dyn SendFailedHost> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { Some(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::send_failed::outbox_split::as_host_mut(self) }
    }
    #[cfg(target_arch = "wasm32")]
    fn host_any_mut(&mut self) -> Option<&mut dyn std::any::Any> { Some(self) }
}

impl App {
    /// Holds (or releases) fixture queue replies so a story can show a change before its answer.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_hold_queue_replies(&mut self, hold: bool) { *self.kernel.slots.get_mut(&QUEUE_HOLD) = hold; }

    pub fn inbox_for(&self, session: &str) -> Option<&Inbox> {
        self.inboxes.get(session).filter(|i| !i.items.is_empty() || i.waiting_notices().next().is_some())
    }

    /// Dispatches `Request::Inbox` for `session` on the active live request channel, recording an
    /// owner-scoped pending read only when `r.send(...)` succeeds (rolling back and pruning on failure).
    pub(crate) fn send_inbox_request(&mut self, session: &str) -> bool {
        let Source::Live { requests: Some(r), .. } = rune::Tracked::untracked(&self.source) else { return false };
        let r = r.clone();
        let owner = crate::windows::peer::token(self);
        let since = self.inboxes.entry(session.to_owned()).or_default().begin_list_read(owner);
        if r.send(opencode_kit::client::Request::Inbox { session: session.to_owned(), since }).is_ok() {
            true
        } else {
            if let Some(ib) = self.inboxes.get_mut(session) { ib.end_list_read(owner, since); }
            crate::shell::memory_reclaim::prune_settled_inbox(self, session);
            false
        }
    }

    /// Releases this window's read. Only current replies may promote a start or merge rows.
    pub(crate) fn settle_inbox_read(&mut self, session: &str, since: u64, rows: Option<&[serde_json::Value]>, tx: &mut Tx) -> bool {
        let owner = crate::windows::peer::token(self);
        let accepted = rune::Tracked::untracked(&self.inboxes).get(session).is_some_and(|ib| ib.accepts_list_read(owner, since));
        if accepted && let Some(items) = rows {
            if self.queue.starts.has(session) { self.promote_start(session, None, tx); }
            self.inbox_listed(session, items, since);
        }
        if let Some(ib) = self.inboxes.get_mut(session) { ib.end_list_read(owner, since); }
        crate::shell::memory_reclaim::prune_settled_inbox(self, session);
        accepted
    }

    /// Clears all pending `Request::Inbox` reads across `self.inboxes` on connection reset,
    /// immediately pruning any drained unkept entries.
    pub(crate) fn clear_inbox_list_reads(&mut self) {
        if !rune::Tracked::untracked(&self.inboxes).values().any(Inbox::has_pending_list_read) { return; }
        let cleared: Vec<String> = self.inboxes.iter_mut().filter_map(|(sid, ib)| ib.clear_list_reads().then(|| sid.clone())).collect();
        for sid in &cleared { crate::shell::memory_reclaim::prune_settled_inbox(self, sid); }
    }

    pub fn admit(&mut self, session: &str, prompt: Prompt, delivery: Delivery) { self.admit_with(session, prompt, delivery, false); }
    pub fn admit_with(&mut self, session: &str, prompt: Prompt, delivery: Delivery, first: bool) -> bool { split::admit_with(self, session, prompt, delivery, first) }
    pub fn first_queued(&mut self, session: &str, id: &str, after: Vec<String>, force: bool) { split::first_queued(self, session, id, after, force); }
    pub fn steer_first_queued(&mut self, session: &str) { split::steer_first(self, session); }
    pub fn steer_queued(&mut self, session: &str, id: &str) { split::steer_queued(self, session, id); }
    pub fn queue_pending(&mut self, session: &str, id: &str, tx: &mut Tx) { split::queue_pending(self, session, id, tx); }
    pub fn withdraw(&mut self, session: &str, id: &str, tx: &mut Tx) { split::withdraw(self, session, id, tx); }
    pub(crate) fn unwithdraw(&mut self, session: &str, removed: Removed) { split::unwithdraw(self, session, removed); }
    pub fn undo_queued(&mut self, session: &str, id: &str) { split::undo_queued(self, session, id); }
    pub fn reorder_queued(&mut self, session: &str, ids: Vec<String>) { split::reorder_queued(self, session, ids); }
    pub(crate) fn queue_settled(&mut self, session: &str, attempt: u32, result: Result<(), Option<WireError>>, tx: Option<&mut Tx>) { split::queue_settled(self, session, attempt, result, tx); }
    pub(crate) fn queue_timers(&mut self, tx: &mut Tx) -> bool { split::poll_timers(self, tx) }
    pub(crate) fn queue_timers_parked(&mut self, tx: &mut Tx) -> bool { split::poll_timers_parked(self, tx) }

    pub(crate) fn forget_server_queues(&mut self, server: &ServerKey) {
        use crate::servers::runtime::same_peer_key;
        split::cancel_for_server(self, server);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rewrite_split::cancel_for_server(self, server);
        crate::undo::prune_unqueued_for_server(self, server);
        if same_peer_key(server, self.checkout.active_untracked()) && crate::windows::peer::is_unjoined(self) {
            self.clear_inbox_list_reads();
        }
        // Keep in-memory parked drafts when `server` stays configured (connection replace,
        // port/auth change, or sign-out); drop them on permanent removal or non-live runs.
        let keep_parked = self.live() && crate::servers::registry::list(self).iter().any(|e| same_peer_key(&e.key(), server));
        if self.kernel.slots.try_untracked(&QUEUE_RUNS).is_some_and(|r| r.by_server.keys().any(|k| same_peer_key(k, server))) {
            let runs_by = &mut self.kernel.slots.get_mut(&QUEUE_RUNS).by_server;
            let run_keys: Vec<ServerKey> = runs_by.keys().filter(|k| same_peer_key(k, server)).cloned().collect();
            for k in run_keys { if let Some(mut runs) = runs_by.remove(&k) { runs.abort_all(); } }
        }
        let has_ops = self.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|slot| {
            slot.reveals.borrow_mut().retain(|k, _| !same_peer_key(k, server));
            if !keep_parked { let _ = slot.alias_resume_skip.borrow_mut().take_if(|(k, _)| same_peer_key(k, server)); }
            (!keep_parked && slot.has_parked_server(server)) || slot.by_server.keys().any(|k| same_peer_key(k, server))
        });
        let removed_ops: Vec<_> = if has_ops {
            let slot = self.kernel.slots.get_mut(&QUEUE_OPS);
            if !keep_parked { slot.forget_parked_server(server); }
            let op_keys: Vec<ServerKey> = slot.by_server.keys().filter(|k| same_peer_key(k, server)).cloned().collect();
            op_keys.into_iter().filter_map(|k| slot.by_server.remove(&k).map(|ops| (k, ops))).collect()
        } else { Vec::new() };
        for (k, ops) in removed_ops {
            let mut editing: Vec<_> = ops.into_iter().filter(|(sid, q)| q.editing().is_some() && self.owns_queue_draft(&k, sid)).collect();
            let restore = |s: &mut App, items: &mut Vec<(String, machine::Queue)>| { for (sid, mut q) in items.drain(..) { split::leave_removed_queue(s, &sid, &mut q); } };
            if !editing.is_empty()
                && crate::servers::runtime::with_server_no_snap(self, &k, |s| restore(s, &mut editing)).is_none()
                && same_peer_key(self.checkout.active_untracked(), &k)
            {
                restore(self, &mut editing);
            }
        }
        if !keep_parked && self.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|s| s.has_parked_server(server)) {
            self.kernel.slots.get_mut(&QUEUE_OPS).forget_parked_server(server);
        }
        if self.kernel.slots.try_untracked(&QUEUE_DRAG).is_some_and(|d| d.by_server.keys().any(|k| same_peer_key(k, server))) {
            self.kernel.slots.get_mut(&QUEUE_DRAG).by_server.retain(|k, _| !same_peer_key(k, server));
        }
    }

    pub(crate) fn forget_session_queues(&mut self, ids: &[String]) {
        use crate::servers::runtime::same_peer_key;
        if ids.is_empty() { return; }
        let server = self.checkout.active_untracked().clone();
        split::cancel_for_sessions(self, &server, ids);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rewrite_split::cancel_for_sessions(self, &server, ids);
        for id in ids {
            if self.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|ops| ops.for_server(&server).get(id.as_str()).and_then(machine::Queue::editing).is_some()) { leave_edit(self, id); }
            let run_key = self.kernel.slots.try_untracked(&QUEUE_RUNS)
                .and_then(|r| peer_key(&r.by_server, &server).filter(|k| r.by_server.get(k).is_some_and(|runs| runs.has_session(id))));
            if let Some(key) = run_key && let Some(runs) = self.kernel.slots.get_mut(&QUEUE_RUNS).by_server.get_mut(&key) { runs.abort_session(id); }
            let (op_key, has_parked) = self.kernel.slots.try_untracked(&QUEUE_OPS).map_or((None, false), |ops| {
                ops.forget_reveals_session(&server, id);
                let _ = ops.alias_resume_skip.borrow_mut().take_if(|(k, sid)| same_peer_key(k, &server) && sid.as_str() == id.as_str());
                let op_key = peer_key(&ops.by_server, &server).filter(|k| ops.by_server.get(k).is_some_and(|m| m.contains_key(id.as_str())));
                let has_parked = !ops.parked_drafts.is_empty() && ops.parked_drafts.iter().any(|(k, m)| same_peer_key(k, &server) && m.contains_key(id.as_str()));
                (op_key, has_parked)
            });
            if op_key.is_some() || has_parked {
                let ops = self.kernel.slots.get_mut(&QUEUE_OPS);
                if let Some(key) = op_key && let Some(map) = ops.by_server.get_mut(&key) { map.remove(id.as_str()); }
                if has_parked { ops.forget_parked_session(&server, id); }
            }
        }
    }

    pub fn apply_inbox(&mut self, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
        let changed = split::apply_inbox(self, ty, data, sid);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rewrite_split::on_inbox_event(self, sid, ty, data);
        changed
    }
    pub fn inbox_landed(&mut self, ty: &str, data: &serde_json::Value, sid: &str) -> bool { split::inbox_landed(self, ty, data, sid) }
    pub fn inbox_listed(&mut self, sid: &str, rows: &[serde_json::Value], since: u64) {
        split::inbox_listed(self, sid, rows, since);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rewrite_split::prune_first_for_session(self, sid);
    }
    pub fn settle_inbox(&mut self, session: &str, fetched: &[String]) {
        split::settle_inbox(self, session, fetched);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rewrite_split::prune_first_for_session(self, session);
    }

    pub fn queue_editing(&self) -> Option<&str> {
        let Route::Session { id, .. } = &*self.route else { return None };
        self.kernel.slots.get(&QUEUE_OPS).for_server(self.checkout.active_untracked()).get(id.as_str()).and_then(machine::Queue::editing)
    }

    pub fn edit_queued(&mut self, session: &str, id: &str) -> bool { split::edit_queued(self, session, id) }
    pub fn confirm_queue_edit(&mut self, alternate: bool) -> ConfirmedEdit { split::confirm_edit(self, alternate) }
    pub(crate) fn queue_edit_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { split::key(self, ev, tx) }
}

/// Kernel feature registration for the session prompt queue and durable prompt outbox.
pub struct InboxFeature;

impl Feature<App> for InboxFeature {
    fn id(&self) -> &'static str { "feature.inbox" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&split::INBOX_SPLIT)
            .register_slot(&QUEUE_OPS)
            .register_slot(&QUEUE_DRAG)
            .register_slot(&QUEUE_RUNS)
            .register_slot(&QUEUE_HOLD);
        builder.register_escape_layer(
            EscapeLayer::new(
                "escape.run",
                crate::overlays::escape_band::SESSION_ACTION,
                crate::stop::escape_stops,
                |s, ev, tx| { crate::stop::key(s, ev, tx); },
            )
            .after("escape.opening"),
        );
        #[cfg(target_arch = "wasm32")]
        {
            #[cfg(not(rune_wasm_split))]
            builder.add_setup("inbox_rewrite.eager", |_, _| rewrite_split::install_eager());
            #[cfg(rune_wasm_split)]
            {
                builder.add_setup("inbox_rewrite.waker", rewrite_split::setup_waker);
                builder.add_close("inbox_rewrite.close", rewrite_split::on_close);
                builder.add_close("inbox_ui.close", split::on_close);
            }
        }
        builder.add_setup("inbox.waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            split::set_waker(s, w);
        });
        // Precaution: shares `App::toast` with `app.output_errors`.
        // `inbox.sends` is already in `FAST_EXIT_KNOWN_UNFLAGGED` and drives the split loader on
        // the active server before draining outbox mail (wakeups also route through `deliverer()`).
        builder
            .schedule(crate::tick::stage::INGEST_PAGES, "inbox.sends", |s, _, tx| {
                let changed = split::poll_sends_tick(s, tx);
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                let changed = changed | rewrite_split::poll_if_pending(s, tx);
                changed
            })
            .after("app.output_errors")
            .per_server(|s, _, _| { s.poll_sends(); false });
        // Known: `inbox.sends` (`take_mail`/receipts) unblocks `pump_outbox`.
        builder
            .schedule(crate::tick::stage::INGEST_PAGES, "inbox.outbox", |s, _, tx| s.tick_outbox(tx))
            .after("inbox.sends")
            .per_server(|s, _, tx| { s.tick_outbox(tx); false });
    }
}
