//! Per-window split-web persistence ledger (`PersistLedger`), server-checkout origin, and
//! server/session cleanup helpers for `opencode-feature-inbox`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Holding `pending`,
//! `committed`, and `any_failed` under one `Mutex` eliminates races between concurrent
//! queue-first rewrites, async settlement callbacks, and cancellation.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, Weak};

use opencode_feature_inbox::send_failed::Sent;
use opencode_kit::servers::ServerKey;
use opencode_runtime::ContextFile;
use rune::Tracked;

use crate::queue::split::INBOX_SPLIT;
use crate::send_failed::outbox_split::{PendingOutbox, ready_module};
use crate::send_failed::split::{delete_and_fence_cancelled, with_server_or_active};
use crate::servers::runtime::same_peer_key;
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

pub(crate) fn cancel_for_server(s: &mut App, server: &ServerKey) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
    st.outbox.opened_outbox.retain(|k| !same_peer_key(k, server));
    st.outbox.probed_outbox.retain(|(k, _)| !same_peer_key(k, server));
    st.outbox.cancelled_outbox.retain(|c| !same_peer_key(&c.server, server));
    st.outbox.restored_context.retain(|x| !same_peer_key(&x.server, server));
    let before = st.lazy.pending.len() + st.outbox.pending.len() + st.outbox.stale_journaled.len() + st.outbox.failed_unjournaled.len();
    st.outbox.stale_journaled.retain(|x| !x.origin.belongs_to_server(server));
    st.outbox.failed_unjournaled.retain(|x| !x.origin.belongs_to_server(server));
    {
        let mut g = lock(&st.outbox.in_flight);
        g.entries.retain(|e| !e.origin.belongs_to_server(server));
        g.committed.retain(|(k, _, _)| !same_peer_key(k, server));
    }
    if st.outbox.last_sent_id.as_ref().is_some_and(|(k, _, _)| same_peer_key(k, server)) { st.outbox.last_sent_id = None; }
    st.lazy.pending.retain(|a| !a.belongs_to_server(server));
    st.outbox.pending.retain(|a| !a.belongs_to_server(server));
    if st.lazy.pending.len() + st.outbox.pending.len() + st.outbox.stale_journaled.len() + st.outbox.failed_unjournaled.len() != before {
        s.kernel.slots.touch(&INBOX_SPLIT);
    }
}

pub(crate) fn cancel_for_sessions(s: &mut App, server: &ServerKey, ids: &[String]) {
    let (touched, to_delete) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        let id_set: Option<HashSet<&str>> =
            (ids.len() > INDEX_THRESHOLD).then(|| ids.iter().map(String::as_str).collect());
        let mut del: Vec<(String, String, String)> = Vec::new();
        let mut del_seen: Option<HashMap<String, HashSet<String>>> = None;
        // Destructive collection strictly requires a live token AND matching peer server so
        // expired entries from another server can never trigger cross-server durable deletion.
        for a in &st.outbox.pending {
            if let PendingOutbox::Send(x) = a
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
        for x in &st.outbox.stale_journaled {
            if x.origin.token_alive()
                && same_peer_key(&x.origin.server, server)
                && contains_id(ids, id_set.as_ref(), &x.session)
                && !has_delete(&del, &mut del_seen, &x.base, &x.id)
            {
                insert_delete_seen(&mut del_seen, &x.base, &x.id);
                del.push((x.base.clone(), x.session.clone(), x.id.clone()));
            }
        }
        for (b, ses, id) in prune_sessions(&st.outbox.in_flight, server, ids, id_set.as_ref()) {
            if !has_delete(&del, &mut del_seen, &b, &id) {
                insert_delete_seen(&mut del_seen, &b, &id);
                del.push((b, ses, id));
            }
        }
        let before = st.lazy.pending.len() + st.outbox.pending.len() + st.outbox.stale_journaled.len() + st.outbox.failed_unjournaled.len();
        st.outbox.stale_journaled.retain(|x| x.origin.token_alive() && !(same_peer_key(&x.origin.server, server) && contains_id(ids, id_set.as_ref(), &x.session)));
        st.outbox.failed_unjournaled.retain(|x| x.origin.token_alive() && !(same_peer_key(&x.origin.server, server) && contains_id(ids, id_set.as_ref(), &x.entry.session)));
        st.outbox.restored_context.retain(|x| !(same_peer_key(&x.server, server) && contains_id(ids, id_set.as_ref(), &x.session)));
        if st.outbox.last_sent_id.as_ref().is_some_and(|(k, ses, _)| same_peer_key(k, server) && contains_id(ids, id_set.as_ref(), ses)) {
            st.outbox.last_sent_id = None;
        }
        st.lazy.pending.retain(|a| a.token_alive() && !(a.belongs_to_server(server) && a.session().is_some_and(|sid| contains_id(ids, id_set.as_ref(), sid))));
        st.outbox.pending.retain(|a| a.token_alive() && !(a.belongs_to_server(server) && a.session().is_some_and(|sid| contains_id(ids, id_set.as_ref(), sid))));
        (st.lazy.pending.len() + st.outbox.pending.len() + st.outbox.stale_journaled.len() + st.outbox.failed_unjournaled.len() != before, del)
    };
    if touched { s.kernel.slots.touch(&INBOX_SPLIT); }
    for (base, session, id) in to_delete { delete_and_fence_cancelled(s, server, base, &session, &id); }
    if let Some(m) = ready_module(s) {
        with_server_or_active(s, server, |s| { for sid in ids { let _ = (m.drop_session)(s, sid); } });
    }
}
