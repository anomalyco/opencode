//! Per-window split-web persistence ledger (`PersistLedger`), server-checkout origin, and
//! server/session cleanup helpers for `opencode-feature-inbox`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Holding `pending`,
//! `committed`, and `any_failed` under one `Mutex` eliminates races between concurrent
//! queue-first rewrites, async settlement callbacks, and cancellation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_feature_inbox::send_failed::split_bridge::{
    self, BridgeOp, MAX_PENDING_DROPS, StagedOp,
};
use opencode_feature_inbox::send_failed::{Phase, SendFailedHost, Sent};
use opencode_kit::model::Delivery;
use opencode_kit::servers::ServerKey;
use opencode_runtime::ContextFile;
use rune::Tracked;

use super::driver;
use super::fallback::{delete_outbox_row, persist_outbox_row, write_to_operation};
use crate::queue::split::lazy::{PendingAction, PendingSend, SendOp};
use crate::queue::split::{INBOX_SPLIT, InboxSplit};
use crate::send_failed::split::{fail_pending_stale, with_server_or_active};
use crate::servers::runtime::same_peer_key;
use crate::surfaces::split::toast_load_failure;
use crate::{App, Source};

/// Server-checkout identity and connection generation, independent of foreground `App::route`,
/// so temporary `with_server` checkouts while viewing another server's tab still replay cleanly.
#[derive(Clone)]
pub(crate) struct ServerOrigin {
    pub(crate) server: ServerKey,
    base: Option<String>,
    token: Weak<()>,
}

impl ServerOrigin {
    pub(crate) fn capture(s: &App) -> Self {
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

/// Ownership and outstanding-write counter for an in-flight outbox `put`, preserved across
/// `init_loaded` and `open_outbox` under [`PersistLedger`]'s mutex until every write settles.
pub(crate) struct InFlightPersist {
    pub(crate) origin: ServerOrigin,
    pub(crate) sent: Sent,
    pub(crate) context: Vec<ContextFile>,
    durable_base: String,
    pending: u32,
    committed: bool,
    any_failed: bool,
}

#[derive(Default)]
pub(crate) struct PersistLedger {
    entries: Vec<InFlightPersist>,
    committed: Vec<(ServerKey, String, String)>,
}

/// Persisted outbox row retained after `Failed { stale: true }` so `outbox-delete` still works.
pub(crate) struct StaleJournaled { pub(crate) origin: ServerOrigin, pub(crate) base: String, pub(crate) session: String, pub(crate) id: String }

/// Unjournaled failed prompt preserved across `open_outbox`'s `Log::default()` reset during init.
pub(crate) struct FailedUnjournaled { pub(crate) origin: ServerOrigin, pub(crate) entry: Sent }

/// Selection context chips restored into the composer alongside an unjournaled failed prompt so
/// pressing Enter validates exact parity and clears the stale failed placeholder + echo.
pub(crate) struct RestoredContext { pub(crate) server: ServerKey, pub(crate) session: String, pub(crate) id: String, pub(crate) context: Vec<ContextFile> }

fn lock(ledger: &Mutex<PersistLedger>) -> std::sync::MutexGuard<'_, PersistLedger> {
    ledger.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn begin_persist(ledger: &Mutex<PersistLedger>, origin: &ServerOrigin, sent: Sent, context: Vec<ContextFile>, durable_base: String) {
    let mut g = lock(ledger);
    if let Some(e) = g.entries.iter_mut().find(|e| same_peer_key(&e.origin.server, &origin.server) && e.sent.id == sent.id) {
        e.sent = sent;
        e.context = context;
        e.durable_base = durable_base;
        e.pending = e.pending.saturating_add(1);
    } else {
        let committed = g.committed.iter().any(|(k, _, id)| same_peer_key(k, &origin.server) && id == &sent.id);
        g.entries.push(InFlightPersist { origin: origin.clone(), sent, context, durable_base, pending: 1, committed, any_failed: false });
    }
}

pub(crate) fn settle_persist_ok(ledger: &Mutex<PersistLedger>, server: &ServerKey, id: &str) {
    let mut g = lock(ledger);
    let Some(pos) = g.entries.iter().position(|e| same_peer_key(&e.origin.server, server) && e.sent.id == id) else { return };
    let session = g.entries[pos].sent.session.clone();
    let e = &mut g.entries[pos];
    e.committed = true;
    e.pending = e.pending.saturating_sub(1);
    let done = e.pending == 0;
    if !g.committed.iter().any(|(k, _, cid)| same_peer_key(k, server) && cid == id) {
        g.committed.push((server.clone(), session, id.to_owned()));
    }
    if done { g.entries.swap_remove(pos); }
}

/// Returns `true` only when the last outstanding write failed with zero prior `Ok` commits.
pub(crate) fn settle_persist_err(ledger: &Mutex<PersistLedger>, server: &ServerKey, id: &str) -> bool {
    let mut g = lock(ledger);
    let Some(pos) = g.entries.iter().position(|e| same_peer_key(&e.origin.server, server) && e.sent.id == id) else { return false };
    let e = &mut g.entries[pos];
    e.pending = e.pending.saturating_sub(1);
    e.any_failed = true;
    if e.pending > 0 { return false; }
    if e.committed { g.entries.swap_remove(pos); return false; }
    true
}

pub(crate) fn take_failed_in_flight(ledger: &Mutex<PersistLedger>, server: &ServerKey, id: &str) -> Option<InFlightPersist> {
    let mut g = lock(ledger);
    let pos = g.entries.iter().position(|e| same_peer_key(&e.origin.server, server) && e.sent.id == id && e.pending == 0 && !e.committed && e.any_failed)?;
    Some(g.entries.swap_remove(pos))
}

/// Returns `(pending, committed, any_failed)` for `(server, id)`.
pub(crate) fn persist_state(ledger: &Mutex<PersistLedger>, server: &ServerKey, id: &str) -> (u32, bool, bool) {
    let g = lock(ledger);
    if let Some(e) = g.entries.iter().find(|e| same_peer_key(&e.origin.server, server) && e.sent.id == id) {
        return (e.pending, e.committed, e.any_failed);
    }
    (0, g.committed.iter().any(|(k, _, cid)| same_peer_key(k, server) && cid == id), false)
}

pub(crate) fn attach_in_flight_context(ledger: &Mutex<PersistLedger>, server: &ServerKey, id: &str, context: Vec<ContextFile>) {
    let mut g = lock(ledger);
    if let Some(e) = g.entries.iter_mut().find(|e| same_peer_key(&e.origin.server, server) && e.sent.id == id) { e.context = context; }
}

pub(crate) fn clear_committed_ledger(ledger: &Mutex<PersistLedger>) { lock(ledger).committed.clear(); }

pub(crate) fn remove_in_flight(ledger: &Mutex<PersistLedger>, server: &ServerKey, id: &str) {
    let mut g = lock(ledger);
    g.entries.retain(|e| !(same_peer_key(&e.origin.server, server) && e.sent.id == id));
    g.committed.retain(|(k, _, cid)| !(same_peer_key(k, server) && cid == id));
}

const INDEX_THRESHOLD: usize = 16;

fn contains_id(ids: &[String], id_set: Option<&HashSet<&str>>, sid: &str) -> bool {
    match id_set {
        Some(set) => set.contains(sid),
        None => ids.iter().any(|id| id.as_str() == sid),
    }
}

fn insert_delete_seen(seen: &mut Option<HashMap<String, HashSet<String>>>, base: &str, id: &str) {
    let Some(map) = seen else { return };
    if let Some(ids) = map.get_mut(base) {
        ids.insert(id.to_owned());
    } else {
        map.insert(base.to_owned(), HashSet::from([id.to_owned()]));
    }
}

fn has_delete(
    del: &[(String, String, String)],
    seen: &mut Option<HashMap<String, HashSet<String>>>,
    base: &str,
    id: &str,
) -> bool {
    if seen.is_none() && del.len() > INDEX_THRESHOLD {
        *seen = Some(HashMap::new());
        for (db, _, did) in del {
            insert_delete_seen(seen, db, did);
        }
    }
    match seen {
        Some(map) => map.get(base).is_some_and(|ids| ids.contains(id)),
        None => del.iter().any(|(db, _, did)| db == base && did == id),
    }
}

fn prune_sessions(
    ledger: &Mutex<PersistLedger>,
    server: &ServerKey,
    ids: &[String],
    id_set: Option<&HashSet<&str>>,
) -> Vec<(String, String, String)> {
    let mut g = lock(ledger);
    let mut removed = Vec::new();
    g.entries.retain(|e| {
        if !e.origin.token_alive() { return false; }
        if same_peer_key(&e.origin.server, server) && contains_id(ids, id_set, &e.sent.session) {
            removed.push((e.durable_base.clone(), e.sent.session.clone(), e.sent.id.clone()));
            return false;
        }
        true
    });
    g.committed.retain(|(k, ses, _)| !(same_peer_key(k, server) && contains_id(ids, id_set, ses)));
    removed
}

fn bridge_base(op: &BridgeOp) -> Option<&str> {
    match op {
        BridgeOp::SendId { base, .. } | BridgeOp::Steer { base, .. } | BridgeOp::Remap { base, .. } | BridgeOp::Enqueue { base, .. } => base.as_deref(),
    }
}

fn host_outbox_base(s: &App) -> Option<String> {
    (s.persists() && SendFailedHost::live_allow_send(s)).then(|| SendFailedHost::outbox_server(s)).flatten()
}

fn matches_base(base: Option<&str>, other: Option<&str>) -> bool {
    base == other
}

fn checkout_outbox_base(s: &mut App, server: &ServerKey) -> Option<Option<String>> {
    let mut base = None;
    with_server_or_active(s, server, |s| { base = Some(host_outbox_base(s)); });
    base
}

fn server_for_outbox_base(s: &mut App, base: Option<&str>) -> Option<ServerKey> {
    if host_outbox_base(s).as_deref() == base {
        return Some(s.checkout.active_untracked().clone());
    }
    let opened = s.kernel.slots.try_untracked(&INBOX_SPLIT)
        .map_or_else(Vec::new, |st| st.lazy.opened_outbox.clone());
    let mut found = None;
    for key in opened {
        with_server_or_active(s, &key, |s| {
            if found.is_none() && host_outbox_base(s).as_deref() == base { found = Some(key.clone()); }
        });
        if found.is_some() { return found; }
    }
    None
}

pub(crate) fn for_outbox_base(s: &mut App, opened: &[ServerKey], base: Option<&str>, mut f: impl FnMut(&mut App)) {
    let active = s.checkout.active_untracked().clone();
    let mut applied = false;
    for key in std::iter::once(&active).chain(opened) {
        with_server_or_active(s, key, |s| {
            if !applied && host_outbox_base(s).as_deref() == base { f(s); applied = true; }
        });
        if applied { return; }
    }
}

fn push_cancelled_session_in(st: &mut InboxSplit, server: &ServerKey, sid: &str) -> bool {
    st.lazy.cancelled_outbox.retain(|c| !(same_peer_key(&c.server, server) && c.session == sid));
    if !st.lazy.cancelled_sessions.iter().any(|(k, s)| same_peer_key(k, server) && s == sid) {
        if st.lazy.cancelled_sessions.len() >= MAX_PENDING_DROPS && split_bridge::is_failed() {
            let _evicted = st.lazy.cancelled_sessions.pop_front();
        }
        st.lazy.cancelled_sessions.push_back((server.clone(), sid.to_owned()));
    }
    st.lazy.cancelled_sessions.len() >= MAX_PENDING_DROPS
}

fn push_cancelled_entry_in(st: &mut InboxSplit, server: &ServerKey, sid: &str, id: &str) -> bool {
    if st.lazy.cancelled_sessions.iter().any(|(k, s)| same_peer_key(k, server) && s == sid) { return false; }
    if !st.lazy.cancelled_outbox.iter().any(|c| same_peer_key(&c.server, server) && c.id == id) {
        if st.lazy.cancelled_outbox.len() >= MAX_PENDING_DROPS && split_bridge::is_failed() {
            let _evicted = st.lazy.cancelled_outbox.pop_front();
        }
        st.lazy.cancelled_outbox.push_back(CancelledEntry { server: server.clone(), session: sid.to_owned(), id: id.to_owned() });
    }
    st.lazy.cancelled_outbox.len() >= MAX_PENDING_DROPS
}

pub(crate) fn record_cancelled_entry(s: &mut App, server: &ServerKey, sid: &str, id: &str) {
    let need_load = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        push_cancelled_entry_in(st, server, sid, id)
    };
    if need_load { driver::request_load(s, false, None); }
}

fn push_bridge_op_coalesced(pending: &mut VecDeque<PendingAction>, key: Option<&ServerKey>, op: BridgeOp) {
    match &op {
        BridgeOp::SendId { base, id, admitted } => {
            for existing in pending.iter_mut() {
                if let PendingAction::Bridge(b) = existing
                    && let BridgeOp::SendId { base: eb, id: ei, admitted: ea } = b.as_mut()
                    && eb == base
                    && ei == id
                {
                    *ea = *ea && *admitted;
                    return;
                }
                if let PendingAction::SendId(x) = existing
                    && x.id == *id
                    && key.is_some_and(|k| same_peer_key(k, &x.origin.server))
                {
                    if !*admitted { x.op = SendOp::Accept; }
                    return;
                }
            }
        }
        BridgeOp::Steer { base, session, id } => {
            if pending.iter().any(|e| matches!(e, PendingAction::Bridge(b) if matches!(b.as_ref(), BridgeOp::Steer { base: eb, session: es, id: ei } if eb == base && es == session && ei == id))) {
                return;
            }
        }
        BridgeOp::Remap { base, session, moved } => {
            if let Some(PendingAction::Bridge(b)) = pending.back_mut()
                && let BridgeOp::Remap { base: eb, session: es, moved: acc } = b.as_mut()
                && eb == base
                && es == session
            {
                split_bridge::compose_remaps(acc, moved);
                return;
            }
        }
        BridgeOp::Enqueue { .. } => {}
    }
    pending.push_back(PendingAction::Bridge(Box::new(op)));
}

/// Drains `split_bridge`'s transient `STAGED` buffer into `INBOX_SPLIT` in strict FIFO order.
/// Returns `true` when at least one pending action was cancelled/removed (potentially unblocking FIFO).
pub(crate) fn sync_staged(s: &mut App) -> bool {
    if !split_bridge::has_staged() { return false; }
    let staged = split_bridge::take_staged();
    let mut changed = false;
    let mut unblocked = false;
    let mut need_load = false;
    for item in staged {
        match item {
            StagedOp::DropSession { base, session } => {
                let key = base.as_deref().and_then(|b| server_for_outbox_base(s, Some(b)));
                let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
                let before = st.lazy.pending.len();
                if let Some(ref srv) = key { need_load |= push_cancelled_session_in(st, srv, &session); }
                st.lazy.pending.retain(|a| match a {
                    PendingAction::Send(x) if x.sent.session == session && matches_base(base.as_deref(), x.durable_base.as_deref()) => {
                        remove_in_flight(&st.lazy.in_flight, &x.origin.server, &x.sent.id);
                        false
                    }
                    PendingAction::Bridge(op) if matches_base(base.as_deref(), bridge_base(op)) && a.session() == Some(session.as_str()) => false,
                    _ => true,
                });
                st.lazy.failed_unjournaled.retain(|f| f.entry.session != session);
                unblocked |= st.lazy.pending.len() < before;
                changed = true;
            }
            StagedOp::Drop { base, session, id } => {
                let key = base.as_deref().and_then(|b| server_for_outbox_base(s, Some(b)));
                let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
                let before = st.lazy.pending.len();
                let (mut matched, mut had_durable, mut send_server) = (false, false, None);
                st.lazy.pending.retain(|a| match a {
                    PendingAction::Send(x) if x.sent.id == id && matches_base(base.as_deref(), x.durable_base.as_deref()) => {
                        matched = true;
                        had_durable |= x.durable_base.is_some();
                        send_server = Some(x.origin.server.clone());
                        remove_in_flight(&st.lazy.in_flight, &x.origin.server, &x.sent.id);
                        false
                    }
                    PendingAction::SendId(x) if x.id == id && key.as_ref().is_none_or(|k| same_peer_key(k, &x.origin.server)) => false,
                    PendingAction::SendFailed(x) if x.id == id && key.as_ref().is_none_or(|k| same_peer_key(k, &x.origin.server)) => false,
                    PendingAction::OutboxAction(x) if x.id == id && key.as_ref().is_none_or(|k| same_peer_key(k, &x.origin.server)) => false,
                    PendingAction::Bridge(op) if matches_base(base.as_deref(), bridge_base(op)) => match op.as_ref() {
                        BridgeOp::Enqueue { sent, .. } if sent.id == id => { matched = true; had_durable |= base.is_some(); false }
                        BridgeOp::SendId { id: i, .. } | BridgeOp::Steer { id: i, .. } if i == &id => false,
                        _ => true,
                    },
                    _ => true,
                });
                if st.lazy.last_sent_id.as_ref().is_some_and(|(_, _, lid)| lid == &id) { st.lazy.last_sent_id = None; }
                st.lazy.failed_unjournaled.retain(|f| f.entry.id != id);
                st.lazy.stale_journaled.retain(|x| x.id != id);
                if (!matched || had_durable) && base.is_some() && let Some(srv) = send_server.or(key) {
                    need_load |= push_cancelled_entry_in(st, &srv, &session, &id);
                }
                unblocked |= st.lazy.pending.len() < before;
                changed = true;
            }
            StagedOp::Op(BridgeOp::Enqueue { base, sent, write, first, prepared: false }) => {
                let target = server_for_outbox_base(s, base.as_deref());
                let mut why = String::new();
                let origin = target.as_ref().and_then(|key| {
                    let mut cap = None;
                    with_server_or_active(s, key, |s| {
                        why = s.unsent.get(&sent.id).map(|e| e.why().to_owned()).unwrap_or_default();
                        cap = Some(ServerOrigin::capture(s));
                    });
                    cap
                });
                let op = write_to_operation(&write, sent.inbox && first);
                let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
                if let (Some(origin), Some(operation)) = (origin, op) {
                    if !st.lazy.opened_outbox.iter().any(|k| same_peer_key(k, &origin.server)) {
                        st.lazy.opened_outbox.push(origin.server.clone());
                    }
                    let admitted = sent.inbox;
                    let seq = sent.seq;
                    st.lazy.last_sent_id = Some((origin.server.clone(), sent.session.clone(), sent.id.clone()));
                    st.lazy.pending.push_back(PendingAction::Send(Box::new(PendingSend {
                        origin, sent, context: Vec::new(), write, operation, why, admitted, first,
                        durable_base: base, seq, persist_failed: Arc::new(AtomicBool::new(false)),
                    })));
                } else {
                    st.lazy.pending.push_back(PendingAction::Bridge(Box::new(BridgeOp::Enqueue { base, sent, write, first, prepared: false })));
                }
                changed = true;
            }
            StagedOp::Op(op) => {
                let key = bridge_base(&op).and_then(|b| server_for_outbox_base(s, Some(b)));
                let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
                push_bridge_op_coalesced(&mut st.lazy.pending, key.as_ref(), op);
                changed = true;
            }
        }
    }
    if changed { s.kernel.slots.touch(&INBOX_SPLIT); }
    if need_load { driver::request_load(s, false, None); }
    unblocked
}

pub(crate) fn apply_stale_send_ops(s: &mut App) {
    let taken = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT).map(|st| {
        st.lazy.probe_hit.store(false, Ordering::Release);
        let (mut send_ops, mut keep) = (VecDeque::new(), VecDeque::new());
        for action in std::mem::take(&mut st.lazy.pending) {
            if action.is_send() { send_ops.push_back(action); } else { keep.push_back(action); }
        }
        st.lazy.pending = keep;
        (send_ops, Arc::clone(&st.lazy.in_flight))
    });
    let mut unapplied = false;
    if let Some((send_ops, ledger)) = taken {
        s.kernel.slots.touch(&INBOX_SPLIT);
        let mut sends: Vec<(Box<PendingSend>, bool)> = Vec::new();
        let mut accepted: Vec<(ServerKey, Option<String>, String)> = Vec::new();
        let mut steered: Vec<(ServerKey, String, String)> = Vec::new();
        for action in send_ops {
            match action {
                PendingAction::Send(x) => sends.push((x, false)),
                PendingAction::Bridge(op) => match *op {
                    BridgeOp::SendId { base, id, .. } => {
                        let mut hit = false;
                        sends.retain(|(x, _)| {
                            if x.sent.id == id && matches_base(base.as_deref(), x.durable_base.as_deref()) {
                                hit = true;
                                remove_in_flight(&ledger, &x.origin.server, &x.sent.id);
                                accepted.push((x.origin.server.clone(), x.durable_base.clone(), x.sent.id.clone()));
                                return false;
                            }
                            true
                        });
                        if !hit { unapplied = true; }
                    }
                    BridgeOp::Remap { base, session, moved } => {
                        let mut hit = false;
                        for (x, dirty) in &mut sends {
                            if x.sent.session != session || !matches_base(base.as_deref(), x.durable_base.as_deref()) { continue; }
                            if let Some(after) = x.operation.first_after_mut() {
                                for anchor in after.iter_mut() {
                                    if let Some((_, next)) = moved.iter().find(|(old, _)| old == anchor) {
                                        anchor.clone_from(next);
                                        *dirty = true;
                                        hit = true;
                                    }
                                }
                            }
                        }
                        if !hit { unapplied = true; }
                    }
                    BridgeOp::Steer { base, session, id } => {
                        let mut hit = false;
                        for (x, dirty) in &mut sends {
                            if x.sent.id == id && x.sent.session == session && matches_base(base.as_deref(), x.durable_base.as_deref()) {
                                if let Some(p) = &mut x.sent.prompt { p.delivery = Some(Delivery::Steer); }
                                x.operation = std::mem::take(&mut x.operation).into_plain();
                                steered.push((x.origin.server.clone(), session.clone(), id.clone()));
                                *dirty = true;
                                hit = true;
                            }
                        }
                        if !hit { unapplied = true; }
                    }
                    BridgeOp::Enqueue { .. } => { unapplied = true; }
                },
                _ => {}
            }
        }
        for (server, session, id) in steered {
            with_server_or_active(s, &server, |s| {
                if let Some(ib) = s.inboxes.get_mut(&session) { ib.set_delivery(&id, Delivery::Steer); }
            });
        }
        for (server, durable_base, id) in accepted {
            if let Some(base) = durable_base { delete_outbox_row(base, id.clone()); }
            with_server_or_active(s, &server, |s| {
                if let Some(mut sent) = s.unsent.take(&id) { sent.phase = Phase::Accepted; s.unsent.note(sent); }
            });
        }
        let mut remaining = VecDeque::with_capacity(sends.len());
        for (x, dirty) in sends {
            if dirty && let Some(ref base) = x.durable_base {
                let mut snap = x.sent.clone();
                snap.phase = Phase::Waiting { why: x.why.clone() };
                let _handle = persist_outbox_row(base.clone(), x.seq, snap, x.operation.clone(), Vec::new(), |_| {});
            }
            remaining.push_back(PendingAction::Send(x));
        }
        if !remaining.is_empty() { fail_pending_stale(s, remaining); }
    }
    if unapplied { toast_load_failure(s, "Outbox", true); }
}

pub(crate) fn cancel_for_server(s: &mut App, server: &ServerKey) {
    driver::sync_bridge(s);
    let found_base = checkout_outbox_base(s, server);
    let (touched, shrank) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        st.lazy.opened_outbox.retain(|k| !same_peer_key(k, server));
        st.lazy.probed_outbox.retain(|(k, _)| !same_peer_key(k, server));
        st.lazy.cancelled_outbox.retain(|c| !same_peer_key(&c.server, server));
        st.lazy.cancelled_sessions.retain(|(k, _)| !same_peer_key(k, server));
        st.lazy.restored_context.retain(|x| !same_peer_key(&x.server, server));
        let p_before = st.lazy.pending.len();
        let before = p_before + st.lazy.stale_journaled.len() + st.lazy.failed_unjournaled.len();
        st.lazy.stale_journaled.retain(|x| !x.origin.belongs_to_server(server));
        st.lazy.failed_unjournaled.retain(|x| !x.origin.belongs_to_server(server));
        {
            let mut g = lock(&st.lazy.in_flight);
            g.entries.retain(|e| !e.origin.belongs_to_server(server));
            g.committed.retain(|(k, _, _)| !same_peer_key(k, server));
        }
        if st.lazy.last_sent_id.as_ref().is_some_and(|(k, _, _)| same_peer_key(k, server)) { st.lazy.last_sent_id = None; }
        st.lazy.pending.retain(|a| match a {
            PendingAction::Bridge(op) => found_base.as_ref().is_none_or(|b| bridge_base(op) != b.as_deref()),
            _ => !a.belongs_to_server(server),
        });
        let p_after = st.lazy.pending.len();
        (p_after + st.lazy.stale_journaled.len() + st.lazy.failed_unjournaled.len() != before, p_after < p_before)
    };
    if touched { s.kernel.slots.touch(&INBOX_SPLIT); }
    if shrank { driver::schedule_drain_if_ready(s); }
}

pub(crate) fn cancel_for_sessions(s: &mut App, server: &ServerKey, ids: &[String]) {
    driver::sync_bridge(s);
    let found_base = checkout_outbox_base(s, server);
    let ready = driver::is_ready();
    let (touched, shrank, need_load, to_delete) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        let id_set: Option<HashSet<&str>> =
            (ids.len() > INDEX_THRESHOLD).then(|| ids.iter().map(String::as_str).collect());
        let mut del: Vec<(String, String, String)> = Vec::new();
        let mut del_seen: Option<HashMap<String, HashSet<String>>> = None;
        // Destructive collection strictly requires a live token AND matching peer server so
        // expired entries from another server can never trigger cross-server durable deletion.
        for a in &st.lazy.pending {
            if let PendingAction::Send(x) = a
                && x.origin.token_alive()
                && same_peer_key(&x.origin.server, server)
                && contains_id(ids, id_set.as_ref(), &x.sent.session)
                && let Some(ref b) = x.durable_base
                && !has_delete(&del, &mut del_seen, b, &x.sent.id)
            {
                insert_delete_seen(&mut del_seen, b, &x.sent.id);
                del.push((b.clone(), x.sent.session.clone(), x.sent.id.clone()));
            }
        }
        for x in &st.lazy.stale_journaled {
            if x.origin.token_alive()
                && same_peer_key(&x.origin.server, server)
                && contains_id(ids, id_set.as_ref(), &x.session)
                && !has_delete(&del, &mut del_seen, &x.base, &x.id)
            {
                insert_delete_seen(&mut del_seen, &x.base, &x.id);
                del.push((x.base.clone(), x.session.clone(), x.id.clone()));
            }
        }
        for (b, ses, id) in prune_sessions(&st.lazy.in_flight, server, ids, id_set.as_ref()) {
            if !has_delete(&del, &mut del_seen, &b, &id) {
                insert_delete_seen(&mut del_seen, &b, &id);
                del.push((b, ses, id));
            }
        }
        let p_before = st.lazy.pending.len();
        let before = p_before + st.lazy.stale_journaled.len() + st.lazy.failed_unjournaled.len();
        st.lazy.stale_journaled.retain(|x| x.origin.token_alive() && !(same_peer_key(&x.origin.server, server) && contains_id(ids, id_set.as_ref(), &x.session)));
        st.lazy.failed_unjournaled.retain(|x| x.origin.token_alive() && !(same_peer_key(&x.origin.server, server) && contains_id(ids, id_set.as_ref(), &x.entry.session)));
        st.lazy.restored_context.retain(|x| !(same_peer_key(&x.server, server) && contains_id(ids, id_set.as_ref(), &x.session)));
        if st.lazy.last_sent_id.as_ref().is_some_and(|(k, ses, _)| same_peer_key(k, server) && contains_id(ids, id_set.as_ref(), ses)) {
            st.lazy.last_sent_id = None;
        }
        st.lazy.pending.retain(|a| match a {
            PendingAction::Bridge(op) => !(found_base.as_ref().is_some_and(|b| bridge_base(op) == b.as_deref()) && a.session().is_some_and(|sid| contains_id(ids, id_set.as_ref(), sid))),
            _ => a.token_alive() && !(a.belongs_to_server(server) && a.session().is_some_and(|sid| contains_id(ids, id_set.as_ref(), sid))),
        });
        let mut need_load = false;
        if !ready && st.lazy.opened_outbox.iter().any(|k| same_peer_key(k, server)) {
            for sid in ids {
                if !sid.is_empty() { need_load |= push_cancelled_session_in(st, server, sid); }
            }
        }
        let p_after = st.lazy.pending.len();
        (p_after + st.lazy.stale_journaled.len() + st.lazy.failed_unjournaled.len() != before, p_after < p_before, need_load, del)
    };
    if touched { s.kernel.slots.touch(&INBOX_SPLIT); }
    for (base, _session, id) in to_delete { delete_outbox_row(base, id); }
    if need_load { driver::request_load(s, false, None); }
    if ready {
        with_server_or_active(s, server, |s| { for sid in ids { let _dropped = driver::drop_session(s, sid); } });
    }
    if shrank { driver::schedule_drain_if_ready(s); }
}
