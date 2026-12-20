//! Unloaded `wasm32` (`rune_wasm_split`) handlers, server-scoped origins, and wake-timer recovery
//! for `opencode-feature-inbox`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)` so `main.wasm` can keep
//! `s.inboxes` synchronized, probe persisted outbox metadata read-only, persist pending sends
//! durably before claiming admission, preserve ownership across chunk init, fence cancellations
//! against in-flight snapshots, and queue interactive requests while `#[rune::split("inbox")]`
//! loads — all without coercing `&App` to `&dyn QueueHost` or `&dyn SendFailedHost`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_feature_inbox::queue::{Removed, machine};
use opencode_feature_inbox::send_failed::outbox::{allocate_seq_between, record_first_after};
use opencode_feature_inbox::send_failed::store::next_seq;
use opencode_feature_inbox::send_failed::{Phase, SendFailedHost, Sent, reason};
use opencode_i18n::t;
use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{self, Delivery, InboxChange, InboxItem, Message};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_runtime::machines::send_failed::Operation;
use opencode_ui::palette::Pal;
use opencode_ui::prompt_history::Entry;
use rune::{El, Key, KeyEvent, Tracked, Tx};

use crate::jobs::Apply;
use crate::queue::split::lazy::{
    ItemOp, PendingAction, PendingDraft, PendingFirst, PendingItem, PendingOutboxAction,
    PendingReorder, PendingReplayStart, PendingSend, PendingSendFailed, PendingSendId,
    PendingUnwithdraw, SendOp, is_stale, push_non_send, reload_or_toast, request_load, retry_load,
    record_failed_unjournaled, take_failed_unjournaled, take_pending_send,
    take_pending_send_entry, take_stale_journaled,
};
use crate::queue::split::{INBOX_SPLIT, ready_module};
use crate::queue::{QUEUE_OPS, QueueHost};
use crate::send_failed::fallback::{
    PersistHandle, composer_fingerprint, delete_outbox_row, finish_inbox_lite, footer_el, panel_el,
    persist_outbox_row, probe_outbox_non_empty, restore_draft_if_empty, show_failed_bubble,
    write_to_operation,
};
use crate::servers::runtime::same_peer_key;
use crate::surfaces::split::{
    ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS, reload_browser_page, toast_load_failure,
};
use crate::{App, Route, Source};

/// Server-checkout identity and connection generation, independent of foreground `App::route`,
/// so temporary `with_server` checkouts while viewing another server's tab still replay cleanly.
#[derive(Clone)]
pub(crate) struct ServerOrigin {
    pub(crate) server: ServerKey,
    base: Option<String>,
    token: Weak<()>,
}

impl ServerOrigin {
    fn capture(s: &App) -> Self {
        let base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        Self { server: s.checkout.active_untracked().clone(), base, token: s.server_jobs_token() }
    }
    pub(crate) fn token_alive(&self) -> bool { self.token.upgrade().is_some() }
    pub(crate) fn belongs_to_server(&self, key: &ServerKey) -> bool { !self.token_alive() || same_peer_key(&self.server, key) }
    pub(crate) fn matches_checkout(&self, s: &App) -> bool {
        if !self.token_alive() { return false; }
        let cur_base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        cur_base.map(|b| b.trim_end_matches('/')) == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && same_peer_key(&self.server, s.checkout.active_untracked())
    }
    pub(crate) fn matches_checkout_session(&self, s: &App, sid: &str, known: bool, orig_dir: Option<&str>) -> bool {
        if !self.matches_checkout(s) { return false; }
        if let Some(dir) = orig_dir { return s.session_untracked(sid).is_some_and(|i| i.directory.as_str() == dir); }
        !known || s.session_untracked(sid).is_some()
    }
}

/// Outbox cancellation recorded while `inbox` is unloaded so `init_loaded` installs it into
/// `Store::Reading`'s cancellation fence before an in-flight snapshot can resurrect the prompt.
pub(crate) struct CancelledEntry { pub(crate) server: ServerKey, pub(crate) session: String, pub(crate) id: String }

/// Ownership record for an in-flight outbox `put`, preserved across `init_loaded` and `open_outbox`
/// until the `put` settles so async failure recovery runs exactly once without losing the payload.
pub(crate) struct InFlightPersist {
    pub(crate) origin: ServerOrigin,
    pub(crate) sent: Sent,
    generation: u64,
    committed_once: Arc<AtomicBool>,
}

/// Persisted outbox row retained after `Failed { stale: true }` so `outbox-delete` still works.
pub(crate) struct StaleJournaled { pub(crate) origin: ServerOrigin, pub(crate) base: String, pub(crate) session: String, pub(crate) id: String }

/// Unjournaled failed prompt preserved across `open_outbox`'s `Log::default()` reset during init.
pub(crate) struct FailedUnjournaled { pub(crate) origin: ServerOrigin, pub(crate) entry: Sent }

struct PersistSpec { base: String, seq: i64, op: Operation, clear_documents: Vec<(String, u64)>, committed_once: Arc<AtomicBool> }

struct ReputRow { origin: ServerOrigin, base: String, seq: i64, sent: Sent, op: Operation, why: String, committed_once: Arc<AtomicBool> }

fn lock_flight(list: &Mutex<Vec<InFlightPersist>>) -> std::sync::MutexGuard<'_, Vec<InFlightPersist>> {
    list.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn remove_in_flight(list: &Mutex<Vec<InFlightPersist>>, server: &ServerKey, id: &str) {
    lock_flight(list).retain(|e| !(same_peer_key(&e.origin.server, server) && e.sent.id == id));
}

fn finish_in_flight_ok(list: &Mutex<Vec<InFlightPersist>>, server: &ServerKey, id: &str, generation: u64) {
    lock_flight(list).retain(|e| !(same_peer_key(&e.origin.server, server) && e.sent.id == id && e.generation == generation));
}

fn take_in_flight(list: &Mutex<Vec<InFlightPersist>>, server: &ServerKey, id: &str, generation: Option<u64>) -> Option<InFlightPersist> {
    let mut guard = lock_flight(list);
    let pos = guard.iter().position(|e| {
        same_peer_key(&e.origin.server, server) && e.sent.id == id && generation.is_none_or(|g| e.generation == g)
    })?;
    Some(guard.swap_remove(pos))
}

pub(crate) fn prune_in_flight_server(list: &Mutex<Vec<InFlightPersist>>, server: &ServerKey) {
    lock_flight(list).retain(|e| !e.origin.belongs_to_server(server));
}

pub(crate) fn prune_in_flight_sessions(list: &Mutex<Vec<InFlightPersist>>, server: &ServerKey, ids: &[String]) {
    lock_flight(list).retain(|e| !(e.origin.belongs_to_server(server) && ids.iter().any(|sid| sid == &e.sent.session)));
}

fn start_persist(s: &mut App, origin: &ServerOrigin, snapshot: Sent, spec: PersistSpec) -> PersistHandle {
    static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    let generation = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
    let committed_cb = Arc::clone(&spec.committed_once);
    let in_flight = Arc::clone(&s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.in_flight);
    {
        let mut guard = lock_flight(&in_flight);
        guard.retain(|e| !(same_peer_key(&e.origin.server, &origin.server) && e.sent.id == snapshot.id));
        guard.push(InFlightPersist { origin: origin.clone(), sent: snapshot.clone(), generation, committed_once: spec.committed_once });
    }
    let in_call = Arc::new(AtomicBool::new(true));
    let (in_call_cb, flight_cb) = (Arc::clone(&in_call), Arc::clone(&in_flight));
    let (server_cb, id_cb) = (origin.server.clone(), snapshot.id.clone());
    let deliver = Mutex::new(s.deliverer());
    let handle = persist_outbox_row(spec.base, spec.seq, snapshot, spec.op, spec.clear_documents, move |ok| {
        if ok {
            committed_cb.store(true, Ordering::Release);
            finish_in_flight_ok(&flight_cb, &server_cb, &id_cb, generation);
            return;
        }
        if in_call_cb.load(Ordering::Acquire) {
            finish_in_flight_ok(&flight_cb, &server_cb, &id_cb, generation);
            return;
        }
        let job: Apply = Box::new(move |app: &mut App, _tx: &mut Tx| {
            let _ = on_persist_failed_inner(app, &server_cb, &id_cb, Some(generation));
        });
        match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
    });
    in_call.store(false, Ordering::Release);
    handle
}

/// Recovers an unjournaled first-write failure once (preserving across `open_outbox` until init).
fn recover_unjournaled_failure(app: &mut App, origin: ServerOrigin, sent: Sent) {
    if !origin.token_alive() { return; }
    let id = sent.id.clone();
    let _ = take_pending_send_entry(app, &origin.server, &id);
    let _ = take_stale_journaled(app, &origin.server, &id);
    let mut saved_entry = None;
    let unloaded = ready_module(app).is_none();
    with_server_or_active(app, &origin.server, |s| {
        if !origin.matches_checkout(s) { return; }
        if s.unsent.get(&id).is_some_and(|e| e.phase == Phase::Accepted || matches!(e.phase, Phase::Sending { .. })) { return; }
        if sent.inbox {
            if let Some(ib) = s.inboxes.get_mut(&sent.session) { ib.remove(&id); }
            show_failed_bubble(s, &sent.session, &id, &sent.draft.text);
        }
        let mut entry = s.unsent.take(&id).unwrap_or_else(|| sent.clone());
        let session = entry.session.clone();
        let restored = restore_draft_if_empty(s, &session, sent);
        entry.journaled = false;
        entry.phase = Phase::Failed { why: reason::COULD_NOT_SAVE.to_owned(), restored };
        if unloaded { saved_entry = Some(entry.clone()); }
        s.unsent.note(entry);
        crate::status_toast::fail(s, t!("prompt.toast.promptSendFailed.title").to_owned(), t!("rune.sendFailed.reason.couldNotSave").to_owned());
    });
    if let Some(entry) = saved_entry {
        record_failed_unjournaled(app, FailedUnjournaled { origin, entry });
    }
    app.kernel.slots.touch(&INBOX_SPLIT);
}

/// Atomically recovers an async persistence failure exactly once (even after `init_loaded`).
/// When an earlier row already committed (`committed_once`), keeps the pending entry durable so a
/// failed queue-first rewrite never drops or duplicates the committed prompt into the composer.
pub(crate) fn on_persist_failed(app: &mut App, server: &ServerKey, id: &str) -> bool {
    on_persist_failed_inner(app, server, id, None)
}

fn on_persist_failed_inner(app: &mut App, server: &ServerKey, id: &str, generation: Option<u64>) -> bool {
    let Some(in_flight) = app.kernel.slots.try_untracked(&INBOX_SPLIT).map(|st| Arc::clone(&st.lazy.in_flight)) else { return false };
    let Some(failed) = take_in_flight(&in_flight, server, id, generation) else { return false };
    if failed.committed_once.load(Ordering::Acquire) {
        opencode_kernel::diag_eprintln!("opencode-rune: outbox rewrite for {id} failed; keeping earlier committed row");
        return false;
    }
    recover_unjournaled_failure(app, failed.origin, failed.sent);
    true
}

fn session_meta(s: &App, sid: &str) -> (bool, Option<String>) {
    match s.session_untracked(sid) {
        Some(info) => (true, (!info.directory.is_empty()).then(|| info.directory.as_str().to_owned())),
        None => (false, None),
    }
}

pub(crate) fn with_server_or_active(s: &mut App, key: &ServerKey, f: impl FnOnce(&mut App)) {
    if same_peer_key(s.checkout.active_untracked(), key) { f(s); } else { let _ = crate::servers::runtime::with_server(s, key, f); }
}

fn record_cancelled(s: &mut App, sid: &str, id: &str) {
    if id.is_empty() { return; }
    let live_send = matches!(Tracked::untracked(&s.source), Source::Live { allow_send: true, .. });
    let Some(base) = (if s.persists() && live_send { SendFailedHost::outbox_server(s) } else { None }) else { return };
    delete_outbox_row(base, id.to_owned());
    let server = s.checkout.active_untracked().clone();
    let need_load = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        if !st.lazy.cancelled_outbox.iter().any(|c| same_peer_key(&c.server, &server) && c.id == id) {
            st.lazy.cancelled_outbox.push(CancelledEntry { server, session: sid.to_owned(), id: id.to_owned() });
        }
        st.lazy.cancelled_outbox.len() >= 256
    };
    if need_load { request_load(s, false, false, None); }
}

fn place_pending_send(s: &mut App, server: &ServerKey, session: &str, new_id: &str, first: bool) -> (i64, Vec<ReputRow>) {
    if !first { return (next_seq(), Vec::new()); }
    let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
    let mut sorted: Vec<(i64, usize)> = st.lazy.pending.iter().enumerate().filter_map(|(idx, a)| match a {
        PendingAction::Send(x) if same_peer_key(&x.origin.server, server) && (x.committed_once.load(Ordering::Acquire) || !x.persist_failed.load(Ordering::Acquire)) => Some((x.seq, idx)),
        _ => None,
    }).collect();
    sorted.sort_unstable();
    let at = sorted.iter().position(|&(_, idx)| matches!(&st.lazy.pending[idx], PendingAction::Send(x)
        if x.sent.session == session && x.admitted && x.sent.prompt.as_ref().and_then(|p| p.delivery) == Some(Delivery::Queue)));
    let Some(at) = at else { return (next_seq(), Vec::new()) };
    let prev = at.checked_sub(1).map(|i| sorted[i].0);
    let (seq, bump) = allocate_seq_between(prev, sorted[at].0);
    let mut dirty = Vec::new();
    if bump {
        for &(_, idx) in &sorted[at..] {
            if let PendingAction::Send(x) = &mut st.lazy.pending[idx] { x.seq = x.seq.saturating_add(1024); dirty.push(idx); }
        }
    }
    for &(_, idx) in &sorted {
        if let PendingAction::Send(x) = &mut st.lazy.pending[idx]
            && x.sent.session == session
            && record_first_after(&mut x.operation, x.seq, seq, new_id)
            && !dirty.contains(&idx)
        {
            dirty.push(idx);
        }
    }
    let reput = dirty.into_iter().filter_map(|idx| match &st.lazy.pending[idx] {
        PendingAction::Send(x) => x.durable_base.clone().map(|base| ReputRow {
            origin: x.origin.clone(), base, seq: x.seq, sent: x.sent.clone(), op: x.operation.clone(), why: x.why.clone(), committed_once: Arc::clone(&x.committed_once),
        }),
        _ => None,
    }).collect();
    (seq, reput)
}

pub(crate) fn open_outbox(s: &mut App) {
    let key = s.checkout.active_untracked().clone();
    let live_send = matches!(Tracked::untracked(&s.source), Source::Live { allow_send: true, .. });
    let base = if live_send && s.persists() { SendFailedHost::outbox_server(s) } else { None };
    let probe = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        if live_send && !st.lazy.opened_outbox.iter().any(|k| same_peer_key(k, &key)) { st.lazy.opened_outbox.push(key.clone()); }
        base.and_then(|base| {
            if st.lazy.probed_outbox.iter().any(|(k, b)| same_peer_key(k, &key) && b == &base) { None } else {
                st.lazy.probed_outbox.push((key, base.clone()));
                Some((base, Arc::clone(&st.lazy.probe_hit), st.lazy.schedule_poll.clone()))
            }
        })
    };
    if let Some((base, hit, schedule)) = probe {
        let deliver = Mutex::new(s.deliverer());
        probe_outbox_non_empty(base, move || {
            hit.store(true, Ordering::Release);
            if let Some(sched) = schedule { sched(); } else {
                let job: Apply = Box::new(|app: &mut App, tx: &mut Tx| {
                    if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
                });
                match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
            }
        });
    }
}

pub(crate) fn enqueue_start(s: &mut App, sent: Sent, write: &Write) -> bool {
    if write_to_operation(write, false).is_none() { return false; }
    if is_stale(s) { toast_load_failure(s, "Outbox", true); return false; }
    if matches!(Tracked::untracked(&s.route), Route::Draft(_)) && sent.draft == Entry::of(Tracked::untracked(&s.composer)) {
        s.sync_history();
        let req = PendingReplayStart { origin: ActionOrigin::capture(s), guard: None };
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        st.lazy.pending.retain(|a| !matches!(a, PendingAction::ReplayStart(_)));
        push_non_send(&mut st.lazy.pending, PendingAction::ReplayStart(Box::new(req)));
    }
    request_load(s, true, true, None);
    false
}

pub(crate) fn enqueue_prompt(s: &mut App, sent: Sent, write: Write) -> bool {
    if matches!(write, Write::StartAs { .. } | Write::StartInNewWorktree { .. }) { return enqueue_start(s, sent, &write); }
    queue_send(s, sent, write, false, false)
}

fn queue_send(s: &mut App, sent: Sent, write: Write, admitted: bool, first: bool) -> bool {
    let Some(operation) = write_to_operation(&write, admitted && first) else { return false };
    if is_stale(s) { toast_load_failure(s, "Outbox", true); return false; }
    if s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some_and(|st| st.lazy.pending.len() >= MAX_PENDING_ACTIONS) {
        toast_load_failure(s, "Outbox", false);
        return false;
    }
    let origin = ServerOrigin::capture(s);
    let offline = crate::reconnect::down(s) || !matches!(Tracked::untracked(&s.source), Source::Live { writes: Some(_), .. });
    let why = if offline { reason::WAITING_FOR_CONNECTION.to_owned() } else { String::new() };
    let (seq, reput) = place_pending_send(s, &origin.server, &sent.session, &sent.id, admitted && first);
    for row in reput {
        let ReputRow { origin: row_origin, base, seq: rseq, sent: rsent, op, why: rwhy, committed_once } = row;
        let row_id = rsent.id.clone();
        let mut snap = rsent.clone();
        snap.phase = Phase::Waiting { why: rwhy };
        let handle = start_persist(s, &row_origin, snap, PersistSpec { base, seq: rseq, op, clear_documents: Vec::new(), committed_once: Arc::clone(&committed_once) });
        if handle.persist_failed.load(Ordering::Acquire) && !committed_once.load(Ordering::Acquire) {
            recover_unjournaled_failure(s, row_origin, rsent);
        } else if let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)
            && let Some(PendingAction::Send(x)) = st.lazy.pending.iter_mut().find(|a| matches!(a, PendingAction::Send(x) if same_peer_key(&x.origin.server, &row_origin.server) && x.sent.id == row_id))
        {
            x.persist_failed = handle.persist_failed;
        }
    }
    let committed_once = Arc::new(AtomicBool::new(false));
    let mut placeholder = sent.clone();
    placeholder.phase = Phase::Waiting { why: why.clone() };
    let base = if s.persists() { SendFailedHost::outbox_server(s) } else { None };
    let (durable_base, persist_failed) = if let Some(base) = base {
        let here = matches!(Tracked::untracked(&s.route), Route::Session { server, id } if id.as_str() == sent.session.as_str() && same_peer_key(server, &origin.server));
        let clear_documents = if here
            && !Tracked::untracked(&s.composer).text.is_empty()
            && Entry::of(Tracked::untracked(&s.composer)) == sent.draft
            && let Some(key) = SendFailedHost::active_draft_document(s)
        {
            vec![(key.clone(), opencode_platform::storage::hand_off_doc(&key))]
        } else {
            Vec::new()
        };
        let handle = start_persist(s, &origin, placeholder.clone(), PersistSpec { base, seq, op: operation.clone(), clear_documents, committed_once: Arc::clone(&committed_once) });
        if handle.persist_failed.load(Ordering::Acquire) {
            request_load(s, true, true, None);
            crate::status_toast::fail(s, t!("prompt.toast.promptSendFailed.title").to_owned(), t!("rune.sendFailed.reason.couldNotSave").to_owned());
            return false;
        }
        placeholder.journaled = true;
        (Some(handle.base), handle.persist_failed)
    } else {
        placeholder.journaled = false;
        (None, Arc::new(AtomicBool::new(false)))
    };
    let (id, session_key) = (sent.id.clone(), sent.session.clone());
    let server_key = origin.server.clone();
    s.unsent.note(placeholder);
    let entry = PendingSend { origin, sent, write, operation, why, admitted, first, durable_base, seq, persist_failed, committed_once };
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        if !st.lazy.opened_outbox.iter().any(|k| same_peer_key(k, &server_key)) { st.lazy.opened_outbox.push(server_key.clone()); }
        st.lazy.last_sent_id = Some((server_key, session_key, id));
        st.lazy.pending.push_back(PendingAction::Send(Box::new(entry)));
    }
    request_load(s, true, true, None);
    true
}

pub(crate) fn admit_with(s: &mut App, sid: &str, mut prompt: Prompt, delivery: Delivery, first: bool) -> bool {
    prompt.delivery = Some(delivery);
    let id = prompt.id.clone().unwrap_or_default();
    let files = s.composer_ext.attach.files.clone();
    let item = InboxItem { id: id.clone(), text: prompt.display_text.clone().unwrap_or_else(|| prompt.text.clone()), delivery, files: files.clone() };
    let sent = Sent::new(sid, &id, Entry::of(&s.composer), files, prompt.attachments.clone(), true).with_prompt(&prompt);
    let write = s.send_write(sid, prompt);
    let journaled = s.can_write();
    if journaled {
        let paths = sent.paths.clone();
        if !queue_send(s, sent, write, true, first) { s.composer_ext.attach.paths.extend(paths); return false; }
    } else {
        let is_fixture = matches!(*s.source, Source::Fixture);
        if !is_fixture && !s.write(write) { s.composer_ext.attach.paths.extend(sent.paths); return false; }
        let server_key = s.checkout.active_untracked().clone();
        s.unsent.note(sent);
        s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.last_sent_id = Some((server_key, sid.to_owned(), id.clone()));
    }
    model::set_user_files(&id, std::mem::take(&mut s.composer_ext.attach.files));
    model::set_user_comments(&id, s.kernel.slots.get_mut(&crate::quote::QUOTE).take());
    s.clear_line_comments(sid);
    s.inboxes.entry(sid.to_owned()).or_default().upsert(item);
    s.composer.clear();
    if delivery == Delivery::Steer { s.steered(sid, &id); }
    else if first && !journaled { first_queued(s, sid, &id, Vec::new(), false); }
    else if delivery == Delivery::Queue { request_load(s, false, false, None); }
    true
}

pub(crate) fn apply_inbox(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
    let settled = if ty == "session.inbox.enqueued"
        && data["item"]["type"] == "user"
        && let Some(id) = data["inboxID"].as_str()
        && (s.unsent.state(id).is_some() || matches!(*s.source, Source::Fixture))
    {
        s.prompt_accepted(sid, id)
    } else if ty == "session.inbox.cancelled" && let Some(id) = data["inboxID"].as_str() {
        let server = s.checkout.active_untracked().clone();
        let dropped_p = take_pending_send(s, &server, id).is_some();
        let dropped_s = take_stale_journaled(s, &server, id).is_some();
        let dropped_f = take_failed_unjournaled(s, &server, id).is_some();
        if dropped_p || dropped_s || dropped_f { let _ = s.unsent.take(id); }
        record_cancelled(s, sid, id);
        dropped_p || dropped_s || dropped_f
    } else {
        false
    };
    if ty != "session.inbox.enqueued" {
        let id = data["inboxID"].as_str().unwrap_or("");
        if ty == "session.inbox.delivered" { model::forget_inbox_payload(id); }
        let relevant = s.inboxes.get(sid).is_some_and(|ib| {
            ib.items.iter().any(|i| i.id == id) || ib.waiting_notices().any(|n| n.id == id)
                || ib.compaction.as_deref() == Some(id)
                || (!id.is_empty() && ib.has_pending_list_read() && matches!(ty, "session.inbox.cancelled" | "session.inbox.delivered"))
        });
        if !relevant { return settled; }
    }
    let change = s.inboxes.entry(sid.to_owned()).or_default().apply(ty, data);
    let finished = finish_inbox_lite(s, sid, change);
    let queued = (ty == "session.inbox.enqueued" && data["item"]["type"] == "user" && Delivery::parse(&data["item"]["delivery"]) == Some(Delivery::Queue))
        || (ty == "session.inbox.delivery.changed" && Delivery::parse(&data["delivery"]) == Some(Delivery::Queue));
    if queued { request_load(s, false, false, None); }
    finished || settled
}

pub(crate) fn inbox_landed(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
    let id = data["inboxID"].as_str().unwrap_or("");
    let settled = match ty {
        "session.inbox.enqueued" => send_id_op(s, id, SendOp::Admitted),
        "session.inbox.delivered" => send_id_op(s, id, SendOp::Accept),
        _ => false,
    };
    let queued_now = !id.is_empty()
        && ((ty == "session.inbox.delivery.changed" && Delivery::parse(&data["delivery"]) == Some(Delivery::Queue))
            || (ty == "session.inbox.enqueued" && data["item"]["type"] == "user" && Delivery::parse(&data["item"]["delivery"]) == Some(Delivery::Queue)));
    if queued_now { request_load(s, false, false, None); }
    crate::rewind::inbox_changed(s, sid);
    settled || queued_now
}

pub(crate) fn inbox_listed(s: &mut App, sid: &str, rows: &[serde_json::Value], since: u64) {
    if !s.inboxes.get(sid).map_or(since == 0, |ib| ib.accepts_listing(since)) { return; }
    let (dropped, ids) = {
        let ib = s.inboxes.entry(sid.to_owned()).or_default();
        let dropped = ib.merge_listed(rows, since);
        let ids: Vec<String> = ib.items.iter().filter(|i| ib.item_revision(&i.id) == Some(since)).map(|i| i.id.clone()).collect();
        (dropped, ids)
    };
    let kept = s.unsent.keep_in_inbox(sid, dropped);
    if !kept.is_empty() {
        let ib = s.inboxes.entry(sid.to_owned()).or_default();
        for item in kept { if !ib.items.iter().any(|i| i.id == item.id) { ib.upsert(item); } }
    }
    let _ = finish_inbox_lite(s, sid, InboxChange::Changed);
    crate::windows::peer::touch(s);
    let _ = judge_sends_by_inbox(s, sid, &ids);
    let has_queued = Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.queued().next().is_some());
    if has_queued || Tracked::untracked(&s.unsent).session_ids().next().is_some() { request_load(s, false, false, None); }
    crate::rewind::inbox_changed(s, sid);
}

pub(crate) fn prompt_delivered(s: &mut App, sid: &str, id: &str) -> Option<InboxItem> {
    let removed = s.inboxes.get_mut(sid).and_then(|i| i.remove(id));
    if let Some(item) = &removed {
        if !item.files.is_empty() { model::set_user_files(id, item.files.clone()); }
        model::forget_inbox_payload(id);
    }
    removed
}

pub(crate) fn prompt_delivered_landed(s: &mut App, sid: &str, id: &str, had: bool) {
    if !id.is_empty() { let _ = send_id_op(s, id, SendOp::Accept); }
    if had || QueueHost::queue_ops(s).contains_key(sid) { crate::rewind::inbox_changed(s, sid); }
}

pub(crate) fn settle_inbox(s: &mut App, sid: &str, fetched: &[String]) {
    let mut removed = false;
    if let Some(ib) = s.inboxes.get_mut(sid) {
        removed = ib.retain_items(|i| !fetched.contains(&i.id));
        ib.settle_notices(|id| fetched.iter().any(|f| f == id));
        ib.take_notice_effects();
    }
    if removed && QueueHost::queue_ops(s).contains_key(sid) { crate::rewind::inbox_changed(s, sid); }
}

pub(crate) fn first_queued(s: &mut App, sid: &str, id: &str, after: Vec<String>, force: bool) {
    if is_stale(s) { return; }
    let (session_known, session_dir) = session_meta(s, sid);
    let entry = PendingFirst { origin: ServerOrigin::capture(s), session: sid.to_owned(), session_known, session_dir, id: id.to_owned(), after, force };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::First(Box::new(entry)));
    request_load(s, false, false, None);
}

pub(crate) fn steer_first(s: &mut App, sid: &str) {
    let Some(first_id) = Tracked::untracked(&s.inboxes).get(sid).and_then(|ib| ib.queued().next()).map(|i| i.id.clone()) else { return };
    queue_item_op(s, sid, &first_id, ItemOp::SteerFirst, None);
}

pub(crate) fn queue_item_op(s: &mut App, sid: &str, id: &str, op: ItemOp, tx: Option<&mut Tx>) {
    if is_stale(s) { toast_load_failure(s, t!("rune.queue.label"), true); return; }
    s.sync_history();
    let entry = PendingItem { origin: ActionOrigin::capture_for_session(s, Some(sid)), session: sid.to_owned(), id: id.to_owned(), op };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Item(Box::new(entry)));
    request_load(s, true, true, tx);
}

pub(crate) fn queue_draft_op(s: &mut App, sid: &str, id: &str, edit: bool, tx: Option<&mut Tx>) {
    if is_stale(s) { toast_load_failure(s, t!("rune.queue.label"), true); return; }
    s.sync_history();
    let entry = PendingDraft { origin: ActionOrigin::capture(s), session: sid.to_owned(), id: id.to_owned(), draft_fp: composer_fingerprint(s), edit };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Draft(Box::new(entry)));
    request_load(s, true, true, tx);
}

pub(crate) fn edit_queued(s: &mut App, sid: &str, id: &str) -> bool { queue_draft_op(s, sid, id, true, None); false }

pub(crate) fn reorder_queued(s: &mut App, sid: &str, ids: Vec<String>) {
    if is_stale(s) { toast_load_failure(s, t!("rune.queue.label"), true); return; }
    let Some((revision, expected_order)) = Tracked::untracked(&s.inboxes).get(sid).map(|ib| {
        (ib.revision(), ib.queued().map(|i| i.id.clone()).collect::<Vec<_>>())
    }) else { return };
    s.sync_history();
    let entry = PendingReorder { origin: ActionOrigin::capture_for_session(s, Some(sid)), session: sid.to_owned(), revision, expected_order, ids };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Reorder(Box::new(entry)));
    request_load(s, true, true, None);
}

pub(crate) fn unwithdraw(s: &mut App, sid: &str, removed: Removed) {
    if is_stale(s) { toast_load_failure(s, t!("rune.queue.label"), true); return; }
    let (session_known, session_dir) = session_meta(s, sid);
    let entry = PendingUnwithdraw { origin: ServerOrigin::capture(s), session: sid.to_owned(), session_known, session_dir, removed, draft_fp: composer_fingerprint(s) };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Unwithdraw(Box::new(entry)));
    request_load(s, true, true, None);
}

pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = !ev.mods.shift && !ev.mods.alt;
    if ev.key != Key::Up || !plain || !(ev.mods.cmd || ev.mods.ctrl) { return false; }
    let Route::Session { id: sid, .. } = Tracked::untracked(&s.route).clone() else { return false };
    let Some(first_id) = Tracked::untracked(&s.inboxes).get(&sid).and_then(|ib| ib.queued().next()).map(|i| i.id.clone()) else { return false };
    tx.instant();
    queue_draft_op(s, &sid, &first_id, true, Some(tx));
    true
}

pub(crate) fn send_failed(s: &mut App, id: &str, err: &WireError) -> bool {
    let Some(sent) = s.unsent.get(id) else { return false };
    if sent.phase == Phase::Accepted { return true; }
    if is_stale(s) { toast_load_failure(s, "Outbox", true); return true; }
    let entry = PendingSendFailed { origin: ServerOrigin::capture(s), id: id.to_owned(), error: err.clone() };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::SendFailed(Box::new(entry)));
    request_load(s, true, true, None);
    true
}

pub(crate) fn send_id_op(s: &mut App, id: &str, op: SendOp) -> bool {
    if id.is_empty() { return false; }
    let server = s.checkout.active_untracked().clone();
    if let Some(pending) = take_pending_send_entry(s, &server, id) {
        if let Some(base) = pending.durable_base { delete_outbox_row(base, id.to_owned()); }
        if let Some(mut sent) = s.unsent.take(id) { sent.phase = Phase::Accepted; s.unsent.note(sent); }
        return true;
    }
    if let Some(stale) = take_stale_journaled(s, &server, id) {
        delete_outbox_row(stale.base, id.to_owned());
        if let Some(mut sent) = s.unsent.take(id) { sent.phase = Phase::Accepted; s.unsent.note(sent); }
        return true;
    }
    let _ = take_failed_unjournaled(s, &server, id);
    if s.unsent.get(id).is_none() || is_stale(s) { return false; }
    let entry = PendingSendId { origin: ServerOrigin::capture(s), id: id.to_owned(), op };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::SendId(Box::new(entry)));
    request_load(s, false, false, None);
    true
}

pub(crate) fn judge_sends_by_page(s: &mut App, msgs: &[Message]) -> bool {
    if Tracked::untracked(&s.unsent).session_ids().next().is_none() { return false; }
    let mut changed = false;
    for m in msgs { let hit = send_id_op(s, m.id(), SendOp::Accept); changed = changed || hit; }
    changed
}

pub(crate) fn judge_sends_by_inbox(s: &mut App, sid: &str, ids: &[String]) -> bool {
    if Tracked::untracked(&s.unsent).session_ids().next().is_none() { return false; }
    let mut changed = false;
    for id in ids {
        if Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.item_revision(id).is_some()) {
            let hit = send_id_op(s, id, SendOp::Admitted);
            changed = changed || hit;
        }
    }
    changed
}

pub(crate) fn outbox_action(s: &mut App, id: &str, action: &str) {
    let server = s.checkout.active_untracked().clone();
    if action == "outbox-delete" {
        if let Some(session) = take_pending_send(s, &server, id) {
            let _ = s.unsent.take(id);
            if let Some(ib) = s.inboxes.get_mut(&session) { ib.remove(id); }
            SendFailedHost::remove_transcript_echo(s, &session, id);
            record_cancelled(s, &session, id);
            return;
        }
        if let Some(stale) = take_stale_journaled(s, &server, id) {
            let _ = s.unsent.take(id);
            if let Some(ib) = s.inboxes.get_mut(&stale.session) { ib.remove(id); }
            SendFailedHost::remove_transcript_echo(s, &stale.session, id);
            delete_outbox_row(stale.base, id.to_owned());
            record_cancelled(s, &stale.session, id);
            return;
        }
        if let Some(failed) = take_failed_unjournaled(s, &server, id) {
            let _ = s.unsent.take(id);
            SendFailedHost::remove_transcript_echo(s, &failed.entry.session, id);
            return;
        }
    }
    if action == "outbox-retry" {
        if is_stale(s) { if !reload_browser_page() { toast_load_failure(s, "Outbox", true); } return; }
        request_load(s, true, true, None);
        return;
    }
    if is_stale(s) { toast_load_failure(s, "Outbox", true); return; }
    if s.unsent.durable(id).is_some() {
        let entry = PendingOutboxAction { origin: ServerOrigin::capture(s), id: id.to_owned(), action: action.to_owned() };
        push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::OutboxAction(Box::new(entry)));
        request_load(s, true, true, None);
    }
}

pub(crate) fn tick_outbox(s: &mut App, tx: &mut Tx) -> bool {
    let unsent = Tracked::untracked(&s.unsent);
    if unsent.session_ids().next().is_none() { return false; }
    if unsent.waiting_for_link() || unsent.slow_writes(*s.clock) { request_load(s, false, false, Some(tx)); }
    false
}

pub(crate) fn pump_outbox(s: &mut App) -> bool {
    if Tracked::untracked(&s.unsent).waiting_for_link() { request_load(s, false, false, None); }
    false
}

pub(crate) fn check_sends(s: &mut App) {
    if Tracked::untracked(&s.unsent).waiting_for_link() { request_load(s, false, false, None); }
}

pub(crate) fn show_outbox(s: &mut App) {
    if Tracked::untracked(&s.unsent).session_ids().next().is_some() { request_load(s, false, false, None); }
}

pub(crate) fn rows(s: &App, sid: &str) -> Vec<machine::Row> {
    let has_queued = s.inboxes.get(sid).is_some_and(|i| i.queued().next().is_some());
    if has_queued || s.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|ops| ops.has(s, sid)) {
        let _ = s.kernel.slots.try_get(&INBOX_SPLIT);
    }
    Vec::new()
}

pub(crate) fn panel(s: &App, p: &Pal, sid: &str) -> El {
    let has_queued = s.inboxes.get(sid).is_some_and(|i| i.queued().next().is_some());
    if !has_queued { return panel_el(p, LoadPhase::Idle, false, retry_load, reload_or_toast); }
    let (phase, kick) = match s.kernel.slots.try_get(&INBOX_SPLIT) {
        Some(st) => (st.phase, st.phase == LoadPhase::Idle && !st.lazy.view_requested.replace(true)),
        None => (LoadPhase::Idle, true),
    };
    if kick {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
        }));
    }
    panel_el(p, phase, true, retry_load, reload_or_toast)
}

pub(crate) fn footer_version(s: &App, id: &str) -> u64 {
    if s.unsent.get(id).is_none() { return 0; }
    let tag = s.kernel.slots.try_get(&INBOX_SPLIT).map_or(0u64, |st| match st.phase {
        LoadPhase::Idle => 0, LoadPhase::Requested { .. } => 1, LoadPhase::Initialized => 2,
        LoadPhase::Failed { stale: false } => 3, LoadPhase::Failed { stale: true } => 4,
    });
    tag | 8
}

pub(crate) fn footer(s: &App, p: &Pal, id: &str) -> Option<El> {
    let sent = s.unsent.get(id)?;
    if matches!(sent.phase, Phase::Accepted | Phase::Preparing) { return None; }
    let phase = s.kernel.slots.try_get(&INBOX_SPLIT).map_or(LoadPhase::Idle, |st| st.phase);
    let sending_ok = sent.journaled && !sent.inbox && !sent.creates();
    footer_el(p, id, phase, sending_ok, retry_load, reload_or_toast)
}

pub(crate) fn newest_send(s: &App, before: Option<&str>) -> Option<String> {
    let active = s.checkout.active_untracked();
    s.kernel.slots.try_untracked(&INBOX_SPLIT)?.lazy.last_sent_id.as_ref()
        .filter(|(k, _, id)| same_peer_key(k, active) && Some(id.as_str()) != before)
        .map(|(_, _, id)| id.clone())
}

pub(crate) fn fail_pending_stale(s: &mut App, pending: VecDeque<PendingAction>) {
    let mut restored_any = false;
    // Walk newest-first so persisted rows stay intact for reload recovery, failed/un-persisted
    // entries get a tracked last-chance persist, and at most the newest un-journaled prompt is
    // restored into an empty composer.
    for action in pending.into_iter().rev() {
        let PendingAction::Send(send) = action else { continue };
        let PendingSend { origin, sent, operation, why, mut durable_base, seq, persist_failed, committed_once, .. } = *send;
        if !origin.token_alive() { continue; }
        let mut did_restore = false;
        let mut keep_stale = None;
        with_server_or_active(s, &origin.server, |s| {
            if !origin.matches_checkout(s) { return; }
            let needs_put = durable_base.is_none() || persist_failed.load(Ordering::Acquire);
            let mut is_durable = durable_base.is_some() && (committed_once.load(Ordering::Acquire) || !needs_put);
            if needs_put && s.persists() && let Some(base) = SendFailedHost::outbox_server(s) {
                let mut snap = sent.clone();
                snap.phase = Phase::Waiting { why };
                let handle = start_persist(s, &origin, snap, PersistSpec { base, seq, op: operation, clear_documents: Vec::new(), committed_once: Arc::clone(&committed_once) });
                if !handle.persist_failed.load(Ordering::Acquire) {
                    is_durable = true;
                    durable_base = Some(handle.base);
                }
            }
            let session = sent.session.clone();
            if sent.inbox && let Some(ib) = s.inboxes.get_mut(&session) { ib.remove(&sent.id); }
            let mut entry = s.unsent.take(&sent.id).unwrap_or_else(|| sent.clone());
            entry.journaled = is_durable;
            if is_durable && let Some(base) = durable_base {
                keep_stale = Some(StaleJournaled { origin: origin.clone(), base, session, id: entry.id.clone() });
                entry.phase = Phase::Failed { why: t!("plugin.browser.failed.generic.description").to_owned(), restored: false };
            } else {
                if let Some(st) = s.kernel.slots.try_untracked(&INBOX_SPLIT) { remove_in_flight(&st.lazy.in_flight, &origin.server, &entry.id); }
                if !restored_any { did_restore = restore_draft_if_empty(s, &session, sent); }
                entry.phase = Phase::Failed { why: reason::COULD_NOT_SAVE.to_owned(), restored: did_restore };
            }
            s.unsent.note(entry);
        });
        if let Some(item) = keep_stale {
            let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
            if !st.lazy.stale_journaled.iter().any(|x| same_peer_key(&x.origin.server, &item.origin.server) && x.id == item.id) {
                st.lazy.stale_journaled.push(item);
            }
        }
        restored_any = restored_any || did_restore;
    }
}
