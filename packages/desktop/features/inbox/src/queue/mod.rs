//! Prompts sent while a session is busy, as OpenCode Desktop shows them. Enter steers: the
//! prompt shows at the end of the timeline, muted and marked Pending, until the server delivers
//! it at the turn's next step boundary. ⌘⏎ queues: the prompt waits in a panel above the
//! composer until the turn ends, where it can be steered (Send once the turn has stopped),
//! taken back into the composer, or removed.

use std::cell::Cell;
use std::collections::HashMap;

use opencode_kit::client::{AgentInput, FileInput, PathAttachment, Prompt, SkillInput, Write};
use opencode_kit::model::{self, Attachment, Delivery, Inbox, InboxItem, PromptComment, Transcript};
use opencode_kit::wire_error::WireError;
use opencode_ui::prompt_history::Entry;
use rune::machine::Attempt;
use rune::{TextEdit, Tx};

pub(crate) mod core_ops;
pub mod delivery;
pub mod drag;
pub mod edit;
pub mod machine;
pub mod restore;
#[cfg(target_arch = "wasm32")]
pub mod rewrite_bridge;
pub mod run;
mod sync;
pub mod transfer;
pub mod view;

pub use delivery::{TimelineEnds, delivered_ends, ends_for};
pub use edit::{ConfirmedEdit, base_rows, composer_draft, confirm_edit, edit_queued, editing, key, leave_edit, leave_edits, leave_removed_queue, park_edit, resume_edit, rows};
pub use restore::{Removed, RestoreTask, execute_restore, unwithdraw};
pub use run::{QueueJob, QueueReply, RewriteTask, Run, Runs, apply_reply, execute_rewrite};
pub use sync::{apply_inbox, inbox_landed, inbox_listed, prompt_delivered, prompt_delivered_landed, settle_inbox};
pub(crate) use sync::sync_queue;
pub use transfer::{Descent, flush as flush_descents};
pub use view::{RowReveals, alternate_hint, alternate_hint_for_room, launch_row_steer, panel, pending_label, row_key, row_key_id};

use crate::send_failed::{self, SendFailedHost, Sent, State as SendState};
use machine::{Effect, Event, Operation, Stage};

const QUEUE_TIMERS_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7175_6575_6574_6d72);

/// Composer mention wire encoding needed when confirming a queued prompt edit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditWire {
    pub text: String,
    pub display: String,
    pub agents: Vec<AgentInput>,
    pub skills: Vec<SkillInput>,
    pub files: Vec<FileInput>,
    pub attachment_mentions: HashMap<String, Vec<opencode_kit::prompt::Mention>>,
}

/// What became of a write offered quietly (`QueueHost::write_quiet`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offered {
    /// Handed to the server's writer.
    Sent,
    /// The window has no writer for it.
    NoWriter,
    /// The build may not send.
    ReadOnly,
}

/// Object-safe host boundary for the session prompt queue strip, edit-in-composer workflow,
/// drag-to-reorder, and inbox SSE/listing reconciliation.
pub trait QueueHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    /// Per-session server inbox items and waiting notices.
    fn inboxes(&self) -> &HashMap<String, Inbox>;
    /// Mutable per-session inbox map.
    fn inboxes_mut(&mut self) -> &mut HashMap<String, Inbox>;

    /// Loaded session transcripts (used to settle delivered inbox items and notices).
    fn transcripts(&self) -> &HashMap<String, Transcript>;
    /// Mutable session transcripts.
    fn transcripts_mut(&mut self) -> &mut HashMap<String, Transcript>;

    /// Per-session queue operation state machines.
    fn queue_ops(&self) -> &HashMap<String, machine::Queue>;
    /// Mutable per-session queue operation state machines.
    fn queue_ops_mut(&mut self) -> &mut HashMap<String, machine::Queue>;

    /// Active pointer/keyboard drag state for queue row reordering.
    fn queue_drag(&self) -> &drag::Drag;
    /// Mutable drag state.
    fn queue_drag_mut(&mut self) -> &mut drag::Drag;

    /// In-flight queue rewrite chains by `(session, attempt)`.
    fn queue_runs(&self) -> &run::Runs;
    /// Mutable in-flight rewrite registry.
    fn queue_runs_mut(&mut self) -> &mut run::Runs;

    /// Per-window, per-server persistent `Live<f32>` row reveal channels for this server checkout.
    fn queue_reveals(&self) -> RowReveals;
    /// Window-scoped file card handoff and its persistent source generation.
    fn queue_card(&self) -> &transfer::CardHandoff;
    fn queue_card_mut(&mut self) -> &mut transfer::CardHandoff;

    /// Whether the app is running against an offline fixture (mutates locally without a server).
    fn is_fixture(&self) -> bool { false }
    /// A story holds a fixture's reply to show a change while the server has not answered it.
    fn hold_queue_replies(&self) -> bool { false }
    /// Whether this window may mutate live server state (live + `allow_send` + no storybook stage).
    fn can_write(&self) -> bool;
    /// Whether this live window is read-only (`--read-only` or unattended).
    fn is_read_only(&self) -> bool { false }
    /// Window animation clock multiplier (`1.0` normal, `< 1.0` slow motion, `0.0` paused).
    fn time_scale(&self) -> f32 { 1.0 }
    /// Carry a visible tray row to its timeline face. Only a new turn holds Working.
    fn launch_delivery(&self, from: &str, target: &str, id: &str, opens_turn: bool, tx: &mut Tx);
    /// Window-scoped cell tracking the deadline currently armed under `QUEUE_TIMERS_WAKE_KEY`.
    fn timers_wake(&self) -> Option<&Cell<Option<f64>>> { None }
    /// Sends a server write; returns `false` when the write could not be queued.
    fn write(&mut self, write: Write) -> bool;
    /// [`Self::write`] without the host's own toast when the write can't go.
    fn write_quiet(&mut self, write: Write) -> Offered {
        if self.write(write) { Offered::Sent } else { Offered::NoWriter }
    }
    /// A composer card can reach the visible tray even while reading older messages.
    fn tray_flights(&self, _session: &str) -> bool { false }
    /// Whether a steered row in `session` flies out of the tray into its bubble.
    fn queue_flights(&self, _session: &str) -> bool { false }
    /// Builds the write used to send `prompt` to `session` (`Send`).
    fn send_write(&self, session: &str, prompt: Prompt) -> Write {
        Write::Send { session: session.to_owned(), prompt }
    }

    /// Whether `session`'s active draft has attachment blobs still hydrating from storage.
    fn has_pending_draft_blobs(&self, _session: &str) -> bool { false }

    /// Active composer text editor.
    fn composer(&self) -> &TextEdit;
    /// Mutable active composer text editor.
    fn composer_mut(&mut self) -> &mut TextEdit;
    /// Composer file attachments currently staged.
    fn composer_files(&self) -> &[Attachment];
    /// Takes all staged composer file attachments.
    fn take_composer_files(&mut self) -> Vec<Attachment>;
    /// Composer path attachments currently staged.
    fn composer_paths(&self) -> &[PathAttachment];
    /// Restores path attachments back onto the composer (e.g. when admission fails).
    fn extend_composer_paths(&mut self, paths: Vec<PathAttachment>);
    /// Appends file and path attachments onto the composer (e.g. undo / failed edit merge).
    fn extend_composer_attachments(&mut self, files: Vec<Attachment>, paths: Vec<PathAttachment>);
    /// Replaces staged composer file and path attachments (e.g. edit load/restore).
    fn set_composer_attachments(&mut self, files: Vec<Attachment>, paths: Vec<PathAttachment>);
    /// Selection context items currently staged on the composer.
    fn composer_context(&self) -> &[opencode_runtime::ContextFile] { &[] }
    /// Replaces staged selection context items on the composer (edit load/restore).
    fn set_composer_context(&mut self, _context: Vec<opencode_runtime::ContextFile>) {}
    /// Quote comments currently staged on the composer.
    fn composer_quotes(&self) -> Vec<PromptComment> { Vec::new() }
    /// Replaces staged quote comments on the composer (edit load/restore).
    fn set_composer_quotes(&mut self, _quotes: Vec<PromptComment>) {}
    /// Whether the composer is currently in shell mode.
    fn composer_shell(&self) -> bool { false }
    /// Synchronizes the composer's shell mode when loading or restoring an edit stash.
    fn sync_composer_shell(&mut self, _shell: bool) {}
    /// Takes all staged quote comments from the composer on admission.
    fn take_composer_comments(&mut self) -> Vec<PromptComment> { Vec::new() }
    /// Clears pending code/diff line comments for `session` on admission.
    fn clear_line_comments(&mut self, _session: &str) {}
    /// Whether the active composer currently holds `session`'s draft.
    fn composer_holds_session(&self, session: &str) -> bool {
        self.active_session_id() == Some(session)
    }
    /// Replaces the saved/parked draft of a non-shown `session`.
    fn set_parked_draft(&mut self, session: &str, draft: machine::Draft) {
        let _ = (session, draft);
    }
    /// Merges text and attachments into the saved/parked draft of a non-shown `session`.
    fn merge_parked_draft(&mut self, session: &str, text: String, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        let _ = (session, text, files, paths);
    }
    /// Encodes current composer mentions into wire fields for confirming an edited queued prompt.
    fn edit_wire(&self) -> EditWire;

    /// Whether `session` currently has a staged revert boundary.
    fn has_staged_revert(&self, session: &str) -> bool {
        let _ = session;
        false
    }
    /// Whether a blocking dock (question or permission) currently covers the composer.
    fn dock_shown(&self) -> bool {
        false
    }

    /// Notified when a steer prompt or steered edit is admitted for `session`.
    fn on_steered(&mut self, session: &str, id: &str) {
        let _ = (session, id);
    }
    /// Notified when an optimistic steer or steered edit is rolled back before server admission.
    fn on_steer_reverted(&mut self, session: &str, id: &str) {
        let _ = (session, id);
    }
    /// Notified when an own user prompt is enqueued via SSE (for recent-session recency).
    fn on_prompt_accepted(&mut self, session: &str, id: &str) -> bool {
        let _ = (session, id);
        false
    }
    /// Notified after `session`'s inbox syncs (e.g. rewind state invalidation).
    fn on_inbox_changed(&mut self, session: &str) {
        let _ = session;
    }
    /// Marks shared server peer data dirty so sibling windows repaint.
    fn on_peer_touch(&mut self) {}
    /// Offers an undo toast for a removed queued prompt.
    fn offer_undo_removed(&mut self, session: &str, removed: Removed) {
        let _ = (session, removed);
    }
    /// Whether a prompt queued to `session` now would wait its turn rather than run at once.
    fn queue_can_wait(&self, session: &str) -> bool {
        let _ = session;
        false
    }
    /// Shows a wire-error failure toast.
    fn toast_failed_wire(&mut self, title: &str, error: &WireError);
    /// Schedules an off-thread rewrite job or next-poll deferred failure reply.
    fn spawn_queue_job(&mut self, job: QueueJob);
    /// Submits the composer with alternate delivery (triggered by [`alternate_hint`]).
    fn submit_alternate(&mut self, tx: &mut Tx) {
        let _ = tx;
    }

    /// Sibling durable-outbox host interface when the host also participates in `send_failed`.
    fn send_failed(&self) -> Option<&dyn SendFailedHost> { None }
    /// Mutable sibling durable-outbox host interface.
    fn send_failed_mut(&mut self) -> Option<&mut dyn SendFailedHost> { None }
    /// Type-erased mutable host handle used on WebAssembly to capture split-load origin context.
    #[cfg(target_arch = "wasm32")]
    fn host_any_mut(&mut self) -> Option<&mut dyn std::any::Any> { None }
}

/// The open session's undelivered prompts.
pub fn inbox_for<'a>(host: &'a dyn QueueHost, session: &str) -> Option<&'a Inbox> {
    host.inboxes().get(session).filter(|i| !i.items.is_empty() || i.waiting_notices().next().is_some())
}

/// Admits a prompt sent while the session is busy.
pub fn admit(host: &mut dyn QueueHost, session: &str, prompt: Prompt, delivery: Delivery) {
    admit_with(host, session, prompt, delivery, false);
}

/// Like [`admit`], with `first = true` for `Alt+Enter` queue-first (`#63109`).
pub fn admit_with(host: &mut dyn QueueHost, session: &str, mut prompt: Prompt, delivery: Delivery, first: bool) -> bool {
    prompt.delivery = Some(delivery);
    let id = prompt.id.clone().unwrap_or_default();
    let files = host.composer_files().to_vec();
    let item = InboxItem {
        id: id.clone(),
        text: prompt.display_text.clone().unwrap_or_else(|| prompt.text.clone()),
        delivery,
        files: files.clone(),
    };
    let sent = Sent::new(session, &id, Entry::of(host.composer()), files, prompt.attachments.clone(), true).with_prompt(&prompt);
    let write = host.send_write(session, prompt);
    let journaled = host.can_write() && host.send_failed().is_some();
    if host.can_write() {
        let paths = sent.paths.clone();
        let ok = match host.send_failed_mut() {
            #[cfg(target_arch = "wasm32")]
            Some(sf) if first => send_failed::split_bridge::enqueue_prompt_first(sf, sent, write),
            #[cfg(not(target_arch = "wasm32"))]
            Some(sf) if first => send_failed::enqueue_prompt_first(sf, sent, write),
            #[cfg(target_arch = "wasm32")]
            Some(sf) => send_failed::split_bridge::enqueue_prompt(sf, sent, write),
            #[cfg(not(target_arch = "wasm32"))]
            Some(sf) => send_failed::enqueue_prompt(sf, sent, write),
            None => inbox_write(host, write),
        };
        if !ok {
            host.extend_composer_paths(paths);
            return false;
        }
    } else {
        if !inbox_write(host, write) {
            return false;
        }
        if let Some(sf) = host.send_failed_mut() {
            sf.unsent_mut().note(sent);
        }
    }
    let taken_files = host.take_composer_files();
    model::set_user_files(&id, taken_files);
    let taken_comments = host.take_composer_comments();
    model::set_user_comments(&id, taken_comments);
    host.clear_line_comments(session);
    let waiting = host.send_failed().is_some_and(|sf| sf.unsent().state(&id) == Some(SendState::Waiting));
    if waiting {
        if let Some(sf) = host.send_failed_mut() {
            #[cfg(target_arch = "wasm32")] send_failed::split_bridge::show_outbox(sf);
            #[cfg(not(target_arch = "wasm32"))] send_failed::show_outbox(sf);
        }
    } else {
        host.inboxes_mut().entry(session.to_owned()).or_default().upsert(item);
    }
    host.composer_mut().clear();
    if delivery == Delivery::Steer {
        host.on_steered(session, &id);
    } else if first && !journaled {
        first_queued(host, session, &id, Vec::new(), false);
    }
    true
}

/// Moves an admitted queued prompt ahead of existing queued prompts (`Alt+Enter`, `#63109`).
pub fn first_queued(host: &mut dyn QueueHost, session: &str, id: &str, after: Vec<String>, force: bool) {
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::first_queued(host, session, id, after, force);
    #[cfg(not(target_arch = "wasm32"))]
    first_queued_impl(host, session, id, after, force);
}

#[inline(never)]
pub(super) fn first_queued_impl(host: &mut dyn QueueHost, session: &str, id: &str, after: Vec<String>, force: bool) {
    let reverted = host.has_staged_revert(session);
    let now = host.clock();
    core_ops::step_queue(host, session, Event::FirstRequested { id: id.to_owned(), after, reverted, force, now });
}

/// Steers the first queued prompt when the normal-mode composer is empty (`Mod+Enter`, `#63111`).
pub fn steer_first(host: &mut dyn QueueHost, session: &str) {
    let Some(first) = first_steerable(host, session) else {
        return;
    };
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::cancel_for_session(host, session, Some(&first.id));
    #[cfg(target_arch = "wasm32")]
    let promoted_waiting = host.send_failed_mut().is_some_and(|sf| send_failed::split_bridge::steer_waiting_outbox(sf, session, &first.id));
    #[cfg(not(target_arch = "wasm32"))]
    let promoted_waiting = host.send_failed_mut().is_some_and(|sf| send_failed::steer_waiting_outbox(sf, session, &first.id));
    if promoted_waiting {
        host.on_steered(session, &first.id);
        host.on_peer_touch();
        return;
    }
    let now = host.clock();
    step_queue(host, session, Event::SteerFirstRequested { now });
}

/// The row [`steer_first`] would steer.
pub fn first_steerable(host: &dyn QueueHost, session: &str) -> Option<machine::Row> {
    if host.queue_ops().get(session).is_some_and(|q| !matches!(q.state, machine::State::Idle)) {
        return None;
    }
    edit::rows(host, session).into_iter().next().filter(|r| !r.pending)
}

/// Steers a queued prompt (sends it now when the turn has stopped).
pub fn steer_queued(host: &mut dyn QueueHost, session: &str, id: &str) {
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::cancel_for_session(host, session, Some(id));
    queue_op(host, session, Operation::Steer { id: id.to_owned() });
}

/// Moves a pending steer back to the queue (its menu's Move to queue).
pub fn queue_pending(host: &mut dyn QueueHost, session: &str, id: &str, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::cancel_for_session(host, session, Some(id));
    queue_op(host, session, Operation::Requeue { id: id.to_owned() });
    if !host.queue_flights(session) {
        tx.instant();
    }
    transfer::flush(host, tx);
}

/// The row is leaving this window without a flight. Keep the exit on the
/// exact tray that replaced it, even if the same view is built twice.
pub fn dismiss_row(host: &dyn QueueHost, session: &str, tx: Option<&mut Tx>) {
    #[cfg(target_arch = "wasm32")]
    crate::ui_split_bridge::dismiss_row(host, session, tx);
    #[cfg(not(target_arch = "wasm32"))]
    dismiss_row_impl(host, session, tx);
}

#[inline(never)]
pub(crate) fn dismiss_row_impl(host: &dyn QueueHost, session: &str, tx: Option<&mut Tx>) {
    if !host.tray_flights(session) { return; }
    let Some(inbox) = host.inboxes().get(session) else { return };
    #[cfg(target_arch = "wasm32")]
    let current = crate::ui_split_bridge::rows(host, session);
    #[cfg(not(target_arch = "wasm32"))]
    let current = rows(host, session);
    host.queue_reveals().dismiss(session, inbox.revision(), current);
    if let Some(tx) = tx { tx.animated(); }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn retain_session_rows(reveals: &RowReveals, session: &str, rows: &[view::Row], ops: Option<&machine::Queue>) {
    reveals.retain_session_rows(session, rows, ops);
}

/// Removes a queued prompt.
pub fn withdraw(host: &mut dyn QueueHost, session: &str, id: &str, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::cancel_for_session(host, session, Some(id));
    let queued = host.inboxes().get(session).is_some_and(|i| i.queued().any(|i| i.id == id));
    if queued {
        queue_op(host, session, Operation::Remove { id: id.to_owned() });
        if host.queue_ops().get(session).is_some_and(|q| q.removing(id)) {
            dismiss_row(host, session, Some(tx));
        }
    } else {
        queue_op(host, session, Operation::Delete { id: id.to_owned() });
    }
    transfer::flush(host, tx);
}

/// Withdraws a queued prompt into the composer.
pub fn undo_queued(host: &mut dyn QueueHost, session: &str, id: &str) {
    let Some(item) = host.inboxes().get(session).and_then(|i| i.items.iter().find(|i| i.id == id)).cloned() else { return };
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::cancel_for_session(host, session, Some(&item.id));
    let files = model::user_files(&item.id);
    let files = if files.is_empty() { item.files } else { files.to_vec() };
    let (shell, now) = (host.composer_shell(), host.clock());
    step_queue(host, session, Event::UndoRequested { id: item.id, text: item.text, files, shell, now });
}

/// A row dropped in a new place: the queue is rewritten in `ids`' order (`reorder.requested`).
pub fn reorder_queued(host: &mut dyn QueueHost, session: &str, ids: Vec<String>) {
    #[cfg(target_arch = "wasm32")]
    rewrite_bridge::reorder_queued(host, session, ids);
    #[cfg(not(target_arch = "wasm32"))]
    reorder_queued_impl(host, session, ids);
}

#[inline(never)]
pub(super) fn reorder_queued_impl(host: &mut dyn QueueHost, session: &str, ids: Vec<String>) {
    let reverted = host.has_staged_revert(session);
    let (current, now) = (core_ops::rows(host, session), host.clock());
    core_ops::step_queue(host, session, Event::ReorderRequested { ids, reverted, rows: current, now });
}

fn inbox_write(host: &mut dyn QueueHost, w: Write) -> bool {
    host.is_fixture() || host.write(w)
}

fn queue_op(host: &mut dyn QueueHost, session: &str, operation: Operation) {
    let now = host.clock();
    step_queue(host, session, Event::Requested { operation, now });
}

/// Steps `session`'s queue state machine and applies every resulting effect.
pub fn step_queue(host: &mut dyn QueueHost, session: &str, event: Event) {
    if let Event::Moved { moved, .. } = &event
        && let Some(sf) = host.send_failed_mut()
    {
        #[cfg(target_arch = "wasm32")] send_failed::split_bridge::remap_first_after(sf, session, moved);
        #[cfg(not(target_arch = "wasm32"))] send_failed::remap_first_after(sf, session, moved);
    }
    let was_busy = host.queue_ops().get(session).is_some_and(machine::Queue::busy);
    let current = edit::rows(host, session);
    let base = edit::base_rows(host, session);
    let effects = host.queue_ops_mut().entry(session.to_owned()).or_default().step(event, &current, &base);
    for effect in effects {
        let Some(effect) = edit::apply_draft_effect(host, session, effect) else { continue };
        match effect {
            Effect::Rollback(pose) => run::apply_rollback(host, session, pose),
            Effect::Run { attempt, operation } => run::run_queue_op(host, session, attempt, operation),
            Effect::Abort { attempt } => host.queue_runs().abort(session, attempt),
            Effect::Failed(Some(e)) => host.toast_failed_wire(opencode_i18n::t!("rune.queue.changeFailed"), &e),
            Effect::Failed(None) if host.is_read_only() => host.toast_fail(
                opencode_i18n::t!("rune.send.nothingSent").into(),
                opencode_i18n::t!("rune.jobs.readOnly").into(),
            ),
            Effect::Failed(None) => host.toast_fail(
                opencode_i18n::t!("rune.queue.changeFailed").into(),
                opencode_i18n::t!("rune.send.disconnected").into(),
            ),
            Effect::Reverted => host.toast_say(opencode_i18n::t!("session.queue.reverted").into(), String::new()),
            Effect::UndoShell => host.toast_say(opencode_i18n::t!("session.queue.undoShell").into(), String::new()),
            Effect::Load(_) | Effect::Park(_) | Effect::Resume(_) | Effect::Restore(_) | Effect::Merge { .. } => {}
        }
    }
    let now_busy = host.queue_ops().get(session).is_some_and(machine::Queue::busy);
    if was_busy
        && !now_busy
        && let Some(sf) = host.send_failed_mut()
    {
        #[cfg(target_arch = "wasm32")] send_failed::split_bridge::pump_outbox(sf);
        #[cfg(not(target_arch = "wasm32"))] send_failed::pump_outbox(sf);
    }
}

/// `Incoming::Settled` for a queue change of `session`.
pub fn queue_settled(host: &mut dyn QueueHost, session: &str, attempt: u32, result: Result<(), Option<WireError>>, mut tx: Option<&mut Tx>) {
    let (attempt, now) = (Attempt(attempt), host.clock());
    let Some((a, active)) = host.queue_ops().get(session).and_then(|q| q.running()).map(|(a, o)| (a, o.clone())) else { return };
    if a != attempt {
        return;
    }
    let why = result.err();
    if why.is_none() {
        let mut removed_for_undo = None;
        match &active {
            Operation::Steer { id } | Operation::Requeue { id } => {
                let target = if matches!(active, Operation::Steer { .. }) { Delivery::Steer } else { Delivery::Queue };
                let delivered = host.transcripts().get(session).is_some_and(|t| t.contains_id(id));
                if let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    if delivered { inbox.remove(id); } else { inbox.set_delivery(id, target); }
                }
            }
            Operation::Remove { id } | Operation::Undo { id, .. } | Operation::Delete { id } => {
                if let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    let at = inbox.queued().position(|i| i.id == *id).unwrap_or(0);
                    let item = inbox.remove(id);
                    if item.as_ref().is_some_and(|i| i.delivery == Delivery::Queue) && matches!(active, Operation::Undo { .. }) {
                        dismiss_row(host, session, tx.as_deref_mut());
                    }
                    if let (Some(item), false) = (item, matches!(active, Operation::Undo { .. })) {
                        let files = model::user_files(&item.id);
                        let files = if files.is_empty() { item.files } else { files.to_vec() };
                        let payload = model::inbox_payload(&item.id);
                        removed_for_undo = Some(Removed { text: item.text, files, delivery: item.delivery, payload, at });
                    }
                }
            }
            Operation::Edit(_) | Operation::First { .. } | Operation::Reorder { .. } => {}
        }
        if let Some(removed) = removed_for_undo { host.offer_undo_removed(session, removed); }
        if let Operation::Remove { id } | Operation::Undo { id, .. } | Operation::Delete { id } = &active {
            // The HTTP reply is final even without an SSE echo. Succeeded can pump the outbox.
            if let Some(sf) = host.send_failed_mut() {
                #[cfg(target_arch = "wasm32")] send_failed::split_bridge::drop_cancelled(sf, session, id);
                #[cfg(not(target_arch = "wasm32"))] send_failed::drop_cancelled(sf, session, id);
            }
            model::set_user_files(id, Vec::new());
        }
        if host.is_fixture() && let Operation::Steer { id } = &active { host.on_steered(session, id); }
        host.on_peer_touch();
        step_queue(host, session, Event::Succeeded { attempt, now });
        let edit_stale = host.queue_ops().get(session).and_then(machine::Queue::editing).is_some_and(|eid| {
            !host.inboxes().get(session).is_some_and(|i| i.queued().any(|it| it.id == eid))
        });
        if edit_stale { sync_queue(host, session, None); } else { host.on_inbox_changed(session); }
        after_settle(host, session, tx);
        return;
    }
    step_queue(host, session, Event::Failed { attempt, hidden: Vec::new(), why: why.flatten(), now });
    sync_queue(host, session, None);
    after_settle(host, session, tx);
}

fn after_settle(host: &mut dyn QueueHost, session: &str, tx: Option<&mut Tx>) {
    transfer::reconcile(host, session);
    if let Some(tx) = tx {
        transfer::flush(host, tx);
    }
}

/// Each frame on the active server: confirmed rows' hiding expires, post-landing chrome fades
/// finish cleanly, and a change past its bound ends as it got.
pub fn poll_timers(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    poll_timers_inner(host, tx, true)
}

/// Like [`poll_timers`] for a parked background server checkout.
pub fn poll_timers_parked(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    poll_timers_inner(host, tx, false)
}

fn poll_timers_inner(host: &mut dyn QueueHost, tx: &mut Tx, arm_wake: bool) -> bool {
    // A plain enqueue has no rewrite operation. Its window-level flight still needs
    // the active poll, even if a different server is now in the foreground.
    if host.queue_ops().is_empty() && (!arm_wake || !host.queue_card().is_flying()) {
        if arm_wake && let Some(armed) = host.timers_wake() && armed.replace(None).is_some() {
            tx.cancel_wake(QUEUE_TIMERS_WAKE_KEY);
        }
        return false;
    }
    let now = host.clock();
    let scale = transfer::animation_scale(host);
    let mut changed = transfer::settle(host, now, tx.t(), scale, arm_wake) | transfer::expire(host);
    if arm_wake {
        changed |= transfer::settle_card(host, now, tx.t(), scale);
    }
    let due: Vec<String> = host
        .queue_ops()
        .iter()
        .filter(|(_, q)| q.due().is_some_and(|d| now + 1e-9 >= d))
        .map(|(s, _)| s.clone())
        .collect();
    changed |= !due.is_empty();
    for session in due {
        let running = host.queue_ops().get(&session).and_then(|q| q.running()).map(|(a, o)| (a, o.clone()));
        let (stage, hidden) = match &running {
            Some((_, Operation::Undo { .. })) => (Stage::Committed, Vec::new()),
            Some((attempt, _)) => host.queue_runs().progress(&session, *attempt),
            None => (Stage::Running, Vec::new()),
        };
        // A settled rewrite can finish here while its listing is still in flight.
        run::retire_cancelled(host, &session, &hidden);
        step_queue(host, &session, Event::Tick { now, stage, hidden });
        if !matches!(stage, Stage::Committed | Stage::Settled)
            && let Some((attempt, _)) = running
            && host.queue_ops().get(&session).and_then(|q| q.running()).is_none_or(|(a, _)| a != attempt)
        {
            sync_queue(host, &session, None);
            transfer::reconcile(host, &session);
        }
    }
    changed |= transfer::flush(host, tx);
    if arm_wake {
        arm_timers_wake(host, now, scale, tx);
    }
    changed
}

pub(crate) fn arm_timers_wake(host: &dyn QueueHost, now: f64, scale: f32, tx: &mut Tx) {
    let next = host
        .queue_ops()
        .values()
        .filter_map(|q| q.active_wake_due(now, scale))
        .chain(host.queue_card().wake_due(now, scale))
        .filter(|d| d.is_finite())
        .reduce(f64::min);
    let Some(armed) = host.timers_wake() else {
        if let Some(at) = next {
            tx.wake_at_key(QUEUE_TIMERS_WAKE_KEY, at);
        }
        return;
    };
    let Some(at) = next else {
        if armed.replace(None).is_some() {
            tx.cancel_wake(QUEUE_TIMERS_WAKE_KEY);
        }
        return;
    };
    if let Some(prev) = armed.get()
        && prev > now + 1e-9
        && (prev - at).abs() <= 1e-9
    {
        return;
    }
    armed.set(Some(at));
    tx.wake_at_key(QUEUE_TIMERS_WAKE_KEY, at);
}
