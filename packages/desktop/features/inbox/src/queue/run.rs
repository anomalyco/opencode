//! Running a queue change against the server (`queue.ts` `run`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::client::rewrite::{Progress, Replace};
use opencode_kit::client::{Server, Ticket, TicketKind, Write};
use opencode_kit::model::{Delivery, InboxItem, InboxRead};
use opencode_kit::wire_error::WireError;
use rune::Tx;
use rune::machine::Attempt;

use super::QueueHost;
use super::machine::{AdmittedPose, EditOp, Event, Operation, ReorderKind, Stage};

/// What a chain in flight has done so far (`MutationProgress`).
#[derive(Default)]
pub struct Run {
    stage: Stage,
    hidden: Vec<String>,
    abort: Arc<AtomicBool>,
}

/// Each chain in flight, by session and attempt.
#[derive(Default)]
pub struct Runs(HashMap<(String, u32), Arc<Mutex<Run>>>);

impl Runs {
    /// How far the chain at `attempt` got, for its bound.
    pub fn progress(&self, session: &str, attempt: Attempt) -> (Stage, Vec<String>) {
        self.0.get(&(session.to_owned(), attempt.0)).map_or((Stage::Running, Vec::new()), |r| {
            let r = r.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (r.stage, r.hidden.clone())
        })
    }

    /// Stops the chain at `attempt` at its next step.
    pub fn abort(&self, session: &str, attempt: Attempt) {
        if let Some(r) = self.0.get(&(session.to_owned(), attempt.0)) {
            r.lock().unwrap_or_else(std::sync::PoisonError::into_inner).abort.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn has(&self, session: &str, attempt: Attempt) -> bool {
        self.0.contains_key(&(session.to_owned(), attempt.0))
    }

    /// True when any rewrite chain is currently in flight for `session`.
    pub fn has_session(&self, session: &str) -> bool {
        self.0.keys().any(|(s, _)| s == session)
    }

    pub(crate) fn insert(&mut self, session: String, attempt: Attempt, run: Arc<Mutex<Run>>) {
        self.0.insert((session, attempt.0), run);
    }

    pub(crate) fn remove(&mut self, session: &str, attempt: Attempt) {
        self.0.remove(&(session.to_owned(), attempt.0));
    }

    /// Aborts and clears every in-flight rewrite chain on this server.
    pub fn abort_all(&mut self) {
        for run in self.0.values() {
            run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).abort.store(true, Ordering::SeqCst);
        }
        self.0.clear();
    }

    /// Aborts and clears any in-flight rewrite chains belonging to `session`.
    pub fn abort_session(&mut self, session: &str) {
        self.0.retain(|(s, _), run| {
            if s == session {
                run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).abort.store(true, Ordering::SeqCst);
                false
            } else {
                true
            }
        });
    }
}

/// Off-thread queue edit or reorder rewrite chain executed via [`execute_rewrite`].
pub struct RewriteTask {
    session: String,
    attempt: Attempt,
    operation: Operation,
    run: Arc<Mutex<Run>>,
    abort: Arc<AtomicBool>,
    read: InboxRead,
}

/// A post-mutation snapshot stays registered until the UI consumes or drops the reply.
pub struct Listing {
    read: InboxRead,
    since: u64,
    items: Option<Vec<serde_json::Value>>,
}

impl Listing {
    pub(super) async fn fetch(srv: &Server, session: &str, read: InboxRead) -> Self {
        let since = read.stamp();
        let items = srv.inbox_items(session).await.ok();
        Self { read, since, items }
    }

    pub(super) fn apply(self, host: &mut dyn QueueHost, session: &str) -> bool {
        let Some(inbox) = host.inboxes().get(session) else { return false };
        if !inbox.owns_background_read(&self.read) { return false; }
        let accepted = inbox.accepts_listing(self.since) && self.items.is_some();
        if let Some(items) = self.items {
            super::inbox_listed(host, session, &items, self.since);
        }
        if let Some(inbox) = host.inboxes_mut().get_mut(session) {
            inbox.end_background_read(self.read);
        }
        accepted
    }
}

/// Background work or deferred reply scheduled by [`QueueHost::spawn_queue_job`].
pub enum QueueJob {
    Rewrite(RewriteTask),
    Restore(super::RestoreTask),
    DeferFailed { session: String, attempt: Attempt, now: f64 },
}

/// Progress update or completion from a [`QueueJob`], applied on the UI thread by [`apply_reply`].
pub enum QueueReply {
    Progress { session: String, attempt: Attempt, progress: Progress },
    Finished {
        session: String,
        attempt: Attempt,
        ok: bool,
        hidden: Vec<String>,
        why: Option<WireError>,
        listed: Listing,
    },
    DeferredFailed { session: String, attempt: Attempt, now: f64 },
    Restored {
        session: String,
        id: String,
        result: Result<(), Option<WireError>>,
        guard: super::restore::RestoreGuard,
        listed: Listing,
        removed: Box<super::Removed>,
    },
}

/// Executes a [`RewriteTask`] off the UI thread against `srv`.
pub async fn execute_rewrite(srv: &Server, task: RewriteTask, on_progress: impl Fn(QueueReply) + Send) -> QueueReply {
    let RewriteTask { session, attempt, operation, run, abort, read } = task;
    let run_progress = Arc::clone(&run);
    let session_progress = session.clone();
    let mut progress = move |p: Progress| {
        {
            let mut r = run_progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match &p {
                Progress::Committed => r.stage = Stage::Committed,
                Progress::Hidden(id) => r.hidden.push(id.clone()),
                Progress::Moved(_) | Progress::Admitted => {}
            }
        }
        if matches!(p, Progress::Moved(_) | Progress::Admitted) {
            on_progress(QueueReply::Progress { session: session_progress.clone(), attempt, progress: p });
        }
    };
    let result = match &operation {
        Operation::Reorder { kind: ReorderKind::Exact(ids), .. } => srv.rewrite_queue(&session, Some(ids), None, &abort, &mut progress).await,
        Operation::Reorder { kind: ReorderKind::First { id, after }, .. } => srv.rewrite_queue_first(&session, id, after, &abort, &mut progress).await,
        Operation::Edit(e) if e.delivery == Delivery::Queue => {
            let replace = Replace { original: e.original.clone(), admission: e.admission.clone(), moved: e.moved.iter().cloned().collect() };
            srv.rewrite_queue(&session, None, Some(&replace), &abort, &mut progress).await
        }
        Operation::Edit(e) => {
            srv.steer_edit(&session, &e.original, &e.moved_id, &e.admission, &abort, &mut progress).await
        }
        _ => Ok(()),
    };
    drop(progress);
    let why = result.err();
    let ok = why.is_none();
    if ok {
        run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).stage = Stage::Settled;
    }
    let hidden = run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).hidden.clone();
    let listed = Listing::fetch(srv, &session, read).await;
    QueueReply::Finished { session, attempt, ok, hidden, why, listed }
}

/// Each Hidden is a confirmed HTTP cancellation, even if the next one failed.
/// Retire it before a listing can retain the echo or settlement can pump the outbox.
pub(super) fn retire_cancelled(host: &mut dyn QueueHost, session: &str, hidden: &[String]) {
    if !hidden.is_empty() && let Some(sf) = host.send_failed_mut() {
        for id in hidden {
            super::send_failed::drop_cancelled(sf, session, id);
        }
    }
}

/// Applies a [`QueueReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn QueueHost, reply: QueueReply, tx: &mut Tx) {
    if let QueueReply::DeferredFailed { session, attempt, now } = reply {
        super::step_queue(host, &session, Event::Failed { attempt, hidden: Vec::new(), why: None, now });
        super::sync_queue(host, &session, None);
        super::transfer::reconcile(host, &session);
        super::transfer::flush(host, tx);
        return;
    }
    #[cfg(target_arch = "wasm32")]
    super::rewrite_bridge::apply_reply(host, reply);
    #[cfg(not(target_arch = "wasm32"))]
    apply_rewrite_reply_impl(host, reply);
    super::transfer::flush(host, tx);
}

#[inline(never)]
pub(super) fn apply_rewrite_reply_impl(host: &mut dyn QueueHost, reply: QueueReply) {
    match reply {
        QueueReply::Progress { session, attempt, progress } => queue_progress(host, &session, attempt, progress),
        QueueReply::Finished { session, attempt, ok, hidden, why, listed } => {
            super::core_ops::retire_cancelled(host, &session, &hidden);
            host.queue_runs_mut().remove(&session, attempt);
            let had_listed = super::core_ops::apply_listing(listed, host, &session);
            let now = host.clock();
            let event = if ok { Event::Succeeded { attempt, now } } else { Event::Failed { attempt, hidden, why, now } };
            super::core_ops::step_queue(host, &session, event);
            if !ok && !had_listed {
                super::core_ops::sync_queue(host, &session, None);
            }
            super::core_ops::reconcile(host, &session);
        }
        QueueReply::DeferredFailed { .. } => {}
        QueueReply::Restored { session, id, result, guard, listed, removed } => {
            drop(guard);
            if let Some(sf) = host.send_failed_mut() {
                super::core_ops::retire_restores(sf);
            }
            super::core_ops::apply_listing(listed, host, &session);
            super::restore::apply_restored(host, &session, &id, result, *removed);
            if let Some(sf) = host.send_failed_mut() {
                super::core_ops::pump_outbox(sf);
            }
        }
    }
}

pub(super) fn item_role(host: &dyn QueueHost, session: &str, id: &str) -> Option<Delivery> {
    if host.transcripts().get(session).is_some_and(|t| t.contains_id(id)) {
        return None;
    }
    host.inboxes()
        .get(session)
        .and_then(|i| i.items.iter().find(|it| it.id == id))
        .map(|it| it.delivery)
}

pub(super) fn run_queue_op(host: &mut dyn QueueHost, session: &str, attempt: Attempt, operation: Operation) {
    if matches!(operation, Operation::Edit(_) | Operation::First { .. } | Operation::Reorder { .. }) {
        #[cfg(target_arch = "wasm32")]
        return super::rewrite_bridge::run_rewrite(host, session, attempt, operation);
        #[cfg(not(target_arch = "wasm32"))]
        return run_rewrite_impl(host, session, attempt, operation);
    }
    let (s, id) = (session.to_owned(), operation.id().to_owned());
    let expected_role = match &operation {
        Operation::Steer { .. } | Operation::Remove { .. } | Operation::Undo { .. } => Delivery::Queue,
        Operation::Requeue { .. } | Operation::Delete { .. } => Delivery::Steer,
        Operation::Edit(_) | Operation::First { .. } | Operation::Reorder { .. } => unreachable!(),
    };
    if item_role(host, session, &id) != Some(expected_role) {
        let now = host.clock();
        super::step_queue(host, session, Event::NoOp { attempt, now });
        return;
    }
    let write = match &operation {
        Operation::Steer { .. } => Write::Deliver { session: s, item: id, delivery: Delivery::Steer },
        Operation::Requeue { .. } => Write::Deliver { session: s, item: id, delivery: Delivery::Queue },
        // A removal offers Undo, so it must not report success for a prompt already delivered.
        Operation::Remove { .. } | Operation::Delete { .. } => Write::Unqueue { session: s, item: id },
        Operation::Undo { .. } => Write::Cancel { session: s, item: id },
        Operation::Edit(_) | Operation::First { .. } | Operation::Reorder { .. } => unreachable!(),
    };
    if host.is_fixture() {
        match &operation {
            Operation::Steer { id } if host.hold_queue_replies() => {
                let rev = host.inboxes_mut().get_mut(session).and_then(|inbox| {
                    inbox.set_delivery(id, Delivery::Steer);
                    inbox.item_revision(id)
                });
                if let (Some(rev), Some(q)) = (rev, host.queue_ops_mut().get_mut(session)) {
                    q.note_admitted_pose(
                        attempt,
                        AdmittedPose::Delivery { id: id.clone(), previous: Delivery::Queue, mutation_rev: rev, revert_steer: true },
                    );
                }
                host.on_steered(session, id);
                return;
            }
            Operation::Requeue { id } => {
                let rev = super::transfer::admit(host, session, id, attempt.0);
                if let (Some(rev), Some(q)) = (rev, host.queue_ops_mut().get_mut(session)) {
                    q.note_admitted_pose(
                        attempt,
                        AdmittedPose::Delivery { id: id.clone(), previous: Delivery::Steer, mutation_rev: rev, revert_steer: false },
                    );
                }
                if host.hold_queue_replies() {
                    return;
                }
            }
            _ if host.hold_queue_replies() => return,
            _ => {}
        }
        return super::queue_settled(host, session, attempt.0, Ok(()), None);
    }
    let ticket = Ticket { kind: TicketKind::Inbox, session: session.to_owned(), attempt: attempt.0 };
    if host.write_quiet(Write::Tracked { ticket, write: Box::new(write) }) != super::Offered::Sent {
        return super::queue_settled(host, session, attempt.0, Err(None), None);
    }
    match &operation {
        Operation::Steer { id } => {
            let rev = host.inboxes_mut().get_mut(session).and_then(|inbox| {
                inbox.set_delivery(id, Delivery::Steer);
                inbox.item_revision(id)
            });
            if let (Some(rev), Some(q)) = (rev, host.queue_ops_mut().get_mut(session)) {
                q.note_admitted_pose(
                    attempt,
                    AdmittedPose::Delivery { id: id.clone(), previous: Delivery::Queue, mutation_rev: rev, revert_steer: true },
                );
            }
            host.on_steered(session, id);
        }
        Operation::Requeue { id } => {
            let rev = super::transfer::admit(host, session, id, attempt.0);
            if let (Some(rev), Some(q)) = (rev, host.queue_ops_mut().get_mut(session)) {
                q.note_admitted_pose(
                    attempt,
                    AdmittedPose::Delivery { id: id.clone(), previous: Delivery::Steer, mutation_rev: rev, revert_steer: false },
                );
            }
        }
        _ => {}
    }
}

/// An edit or reorder: its chain runs off the app's thread and reports back here.
#[inline(never)]
pub(super) fn run_rewrite_impl(host: &mut dyn QueueHost, session: &str, attempt: Attempt, operation: Operation) {
    let operation = super::core_ops::activate_operation(host, session, operation);
    match &operation {
        Operation::Edit(e) if super::core_ops::item_role(host, session, &e.original) != Some(Delivery::Queue) => {
            let now = host.clock();
            if host.is_fixture() {
                super::core_ops::step_queue(host, session, Event::Failed { attempt, hidden: Vec::new(), why: None, now });
                super::core_ops::sync_queue(host, session, None);
            } else {
                host.spawn_queue_job(QueueJob::DeferFailed { session: session.to_owned(), attempt, now });
            }
            return;
        }
        Operation::Reorder { kind: ReorderKind::First { id, .. }, .. } if super::core_ops::item_role(host, session, id) != Some(Delivery::Queue) => {
            let now = host.clock();
            super::core_ops::step_queue(host, session, Event::NoOp { attempt, now });
            return;
        }
        _ => {}
    }
    if host.is_fixture() {
        if let Operation::Edit(e) = &operation
            && !e.moved.is_empty()
        {
            super::core_ops::step_queue(host, session, Event::Moved { attempt, moved: e.moved.clone() });
        }
        fixture_rewrite(host, session, &operation);
        let now = host.clock();
        super::core_ops::step_queue(host, session, Event::Succeeded { attempt, now });
        super::core_ops::sync_queue(host, session, None);
        return;
    }
    if !host.can_write() {
        let now = host.clock();
        host.spawn_queue_job(QueueJob::DeferFailed { session: session.to_owned(), attempt, now });
        return;
    }
    let Some(read) = super::core_ops::begin_background_read(host, session) else {
        let now = host.clock();
        host.spawn_queue_job(QueueJob::DeferFailed { session: session.to_owned(), attempt, now });
        return;
    };
    if let Operation::Edit(e) = &operation
        && e.delivery == Delivery::Steer
        && let Some(rev) = optimistic_steer_edit(host, session, e, false)
    {
        super::core_ops::note_admitted_pose(
            host,
            session,
            attempt,
            AdmittedPose::InsertedSteerEdit { moved_id: e.moved_id.clone(), mutation_rev: rev },
        );
    }
    let run = Arc::new(Mutex::new(Run::default()));
    let abort = run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).abort.clone();
    host.queue_runs_mut().insert(session.to_owned(), attempt, run.clone());
    host.spawn_queue_job(QueueJob::Rewrite(RewriteTask {
        session: session.to_owned(),
        attempt,
        operation,
        run,
        abort,
        read,
    }));
}

/// Restores an admitted optimistic pose strictly when its item still carries `mutation_rev`.
pub(super) fn apply_rollback(host: &mut dyn QueueHost, session: &str, pose: AdmittedPose) {
    let delivered = |h: &dyn QueueHost, id: &str| h.transcripts().get(session).is_some_and(|t| t.contains_id(id));
    match pose {
        AdmittedPose::Delivery { id, previous, mutation_rev, revert_steer } => {
            if delivered(host, &id) {
                if let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    inbox.remove(&id);
                }
                return;
            }
            let current_matches = host
                .inboxes()
                .get(session)
                .and_then(|inbox| inbox.item_revision(&id))
                == Some(mutation_rev);
            if current_matches {
                if let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    inbox.set_delivery(&id, previous);
                }
                if revert_steer {
                    host.on_steer_reverted(session, &id);
                }
            }
        }
        AdmittedPose::InsertedSteerEdit { moved_id, mutation_rev } => {
            if !delivered(host, &moved_id)
                && host.inboxes().get(session).and_then(|inbox| inbox.item_revision(&moved_id)) == Some(mutation_rev)
                && let Some(inbox) = host.inboxes_mut().get_mut(session)
            {
                inbox.remove(&moved_id);
            }
            let still_present = delivered(host, &moved_id)
                || host.inboxes().get(session).is_some_and(|ib| ib.items.iter().any(|i| i.id == moved_id));
            if !still_present {
                opencode_kit::model::set_user_files(&moved_id, Vec::new());
                opencode_kit::mention::set_user_path_attachments(&moved_id, Vec::new());
                opencode_kit::model::set_user_comments(&moved_id, Vec::new());
                host.on_steer_reverted(session, &moved_id);
            }
        }
    }
}

/// A chain's progress: the ids it re-admits under, or the edit's admission.
fn queue_progress(host: &mut dyn QueueHost, session: &str, attempt: Attempt, progress: Progress) {
    match progress {
        Progress::Moved(moved) => super::core_ops::step_queue(host, session, Event::Moved { attempt, moved }),
        Progress::Admitted => {
            if let Some(id) = super::core_ops::running_steered_edit_id(host, session, attempt) {
                host.on_steered(session, &id);
            }
            super::core_ops::step_queue(host, session, Event::Admitted { attempt });
        }
        Progress::Committed | Progress::Hidden(_) => {}
    }
}

fn fixture_rewrite(host: &mut dyn QueueHost, session: &str, operation: &Operation) {
    let mut steered_id = None;
    {
        let inbox = host.inboxes_mut().entry(session.to_owned()).or_default();
        match operation {
            Operation::Reorder { kind: ReorderKind::Exact(ids), .. } => {
                let mut queued: Vec<InboxItem> = inbox
                    .items
                    .extract_if(.., |i| i.delivery == Delivery::Queue)
                    .collect();
                let mut ordered = Vec::with_capacity(queued.len());
                for id in ids {
                    if let Some(at) = queued.iter().position(|i| i.id == *id) {
                        ordered.push(queued.remove(at));
                    }
                }
                ordered.extend(queued);
                inbox.replace_queued_order(ordered);
            }
            Operation::Reorder { kind: ReorderKind::First { id, after }, .. } => {
                let mut queued: Vec<InboxItem> = inbox
                    .items
                    .extract_if(.., |i| i.delivery == Delivery::Queue)
                    .collect();
                if let Some(pos) = queued.iter().position(|i| i.id == *id) {
                    let target = queued.remove(pos);
                    let insert_at = queued
                        .iter()
                        .rposition(|i| after.iter().any(|a| a == &i.id))
                        .map_or(0, |k| k + 1);
                    queued.insert(insert_at, target);
                }
                inbox.replace_queued_order(queued);
            }
            Operation::Edit(e) if e.delivery == Delivery::Queue => {
                remap_fixture_queued_edit(inbox, e);
            }
            Operation::Edit(e) => {
                steered_id = Some(e.as_ref().clone());
            }
            _ => {}
        }
    }
    if let Some(e) = steered_id {
        let _ = optimistic_steer_edit(host, session, &e, true);
    }
}

fn remap_fixture_queued_edit(inbox: &mut opencode_kit::model::Inbox, e: &EditOp) {
    for (old, next) in &e.moved {
        inbox.remap_item(old, next, |item| {
            if *old == e.original {
                item.text.clone_from(&e.text);
                item.files.clone_from(&e.prompt.files);
                item.delivery = e.delivery;
            }
        });
        if old == next {
            if *old == e.original {
                opencode_kit::model::set_user_comments(next, e.prompt.quotes.clone());
            }
            continue;
        }
        let comments = opencode_kit::model::user_comments(old).to_vec();
        if *old == e.original {
            let _ = opencode_kit::model::parse_inbox_item(&serde_json::json!({
                "id": next,
                "type": "user",
                "delivery": "queue",
                "payload": e.admission,
            }));
            opencode_kit::mention::set_user_path_attachments(next, e.prompt.paths.clone());
            if !e.prompt.quotes.is_empty() && opencode_kit::model::user_comments(next).is_empty() {
                opencode_kit::model::set_user_comments(next, e.prompt.quotes.clone());
            }
        } else {
            let files = opencode_kit::model::user_files(old).to_vec();
            let paths = opencode_kit::mention::user_path_attachments(old).to_vec();
            if let Some(payload) = opencode_kit::model::inbox_payload(old) {
                let _ = opencode_kit::model::parse_inbox_item(&serde_json::json!({
                    "id": next,
                    "type": "user",
                    "delivery": "queue",
                    "payload": payload,
                }));
            }
            if !files.is_empty() {
                opencode_kit::model::set_user_files(next, files);
            }
            if !paths.is_empty() {
                opencode_kit::mention::set_user_path_attachments(next, paths);
            }
            if !comments.is_empty() && opencode_kit::model::user_comments(next).is_empty() {
                opencode_kit::model::set_user_comments(next, comments);
            }
        }
        opencode_kit::model::forget_inbox_payload(old);
        opencode_kit::model::set_user_files(old, Vec::new());
        opencode_kit::mention::set_user_path_attachments(old, Vec::new());
        opencode_kit::model::set_user_comments(old, Vec::new());
    }
}

fn optimistic_steer_edit(host: &mut dyn QueueHost, session: &str, e: &EditOp, remove_original: bool) -> Option<u64> {
    let id = &e.moved_id;
    opencode_kit::model::set_user_files(id, e.prompt.files.clone());
    opencode_kit::mention::set_user_path_attachments(id, e.prompt.paths.clone());
    opencode_kit::model::set_user_comments(id, e.prompt.quotes.clone());
    let rev = {
        let inbox = host.inboxes_mut().entry(session.to_owned()).or_default();
        if remove_original {
            inbox.remove(&e.original);
        }
        inbox.upsert(InboxItem {
            id: id.clone(),
            text: e.text.clone(),
            delivery: Delivery::Steer,
            files: e.prompt.files.clone(),
        });
        inbox.item_revision(id)
    };
    host.on_steered(session, id);
    rev
}
