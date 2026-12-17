//! The kept-preview store ([`Previews`]) and the off-UI encode worker's explicit per-session
//! state machine ([`PreviewEncodeState`]), with the RAII [`EncodeGuard`] that reports every
//! finished, dropped or panicking job back to the UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::servers::ServerKey;

use crate::RestoreHost;

type PreviewKey = (String, String);

pub(super) fn normalize_server(host: &dyn RestoreHost, server: &str) -> ServerKey {
    host.normalize_peer_key(&ServerKey::new(server))
}

fn preview_key(host: &dyn RestoreHost, server: &str, id: &str) -> PreviewKey {
    (normalize_server(host, server).as_str().to_owned(), id.to_owned())
}

/// Persisted `rune.preview.older` key: bare `id` for `sidecar` (preserving existing rows),
/// and `<normalized_server>\n<id>` for every other server.
pub(super) fn older_entry_key(server: &ServerKey, id: &str) -> String {
    if server.is_sidecar() { id.to_owned() } else { format!("{}\n{id}", server.as_str()) }
}

fn parse_older_key(key: &str) -> (&str, &str) {
    key.split_once('\n').unwrap_or((ServerKey::SIDECAR, key))
}

fn same_server_str(host: &dyn RestoreHost, a: &str, b: &ServerKey) -> bool {
    a == b.as_str() || host.same_peer_key(&ServerKey::new(a), b)
}

fn is_open_tab(
    server: &str,
    id: &str,
    keep_server: &ServerKey,
    keep_id: &str,
    tabs: &[(ServerKey, String)],
    same: &dyn Fn(&str, &ServerKey) -> bool,
) -> bool {
    (id == keep_id && same(server, keep_server)) || tabs.iter().any(|(ts, ti)| ti.as_str() == id && same(server, ts))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeptOlder {
    /// Seeded from a boot preview; refreshed on the first live stamp change without forcing a
    /// rewrite while still displaying the cold boot preview.
    Unknown,
    /// Matches the last value written to `rune.preview.older`.
    Persisted(bool),
    /// Was `Persisted(true)` when pruned from `rune.preview.older` while closed; triggers
    /// re-inserting `true` (without rewriting identical preview bytes) once the tab reopens.
    Pruned,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct KeptPreview {
    pub(super) stamp: u64,
    pub(super) turn: Option<usize>,
    /// `(len, hash)` of the last v7 `session_preview` payload read from or written to storage,
    /// avoiding disk rewrites when volatile `updated_at` / earlier-turn edits leave bytes identical.
    pub(super) bytes_sig: Option<(usize, u64)>,
    pub(super) older: KeptOlder,
}

impl KeptPreview {
    pub(super) fn matches(self, stamp: u64, turn: Option<usize>) -> bool {
        self.stamp == stamp && self.turn == turn && self.older != KeptOlder::Pruned
    }
}

pub(super) struct EncodedPreview {
    pub(super) seq: u64,
    pub(super) server: String,
    pub(super) id: String,
    pub(super) stamp: u64,
    pub(super) turn: Option<usize>,
    pub(super) updated: i64,
    pub(super) bytes: Vec<u8>,
    pub(super) sig: (usize, u64),
    pub(super) older: bool,
}

pub(super) enum WorkerOutcome {
    Finished(EncodedPreview),
    Aborted { server: String, id: String, seq: u64 },
}

/// RAII guard moved into off-UI preview jobs so dropped, stranded, or panicking workers clear
/// [`PreviewEncodeState::Encoding`] instead of stranding the session forever.
pub(super) struct EncodeGuard {
    pub(super) server: String,
    pub(super) id: String,
    pub(super) seq: u64,
    pub(super) completed: bool,
    pub(super) outcomes: Arc<Mutex<Vec<WorkerOutcome>>>,
    pub(super) has_outcomes: Arc<AtomicBool>,
    pub(super) wake: Option<rune::Waker>,
}

impl EncodeGuard {
    fn push(&mut self, outcome: WorkerOutcome) {
        self.outcomes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(outcome);
        self.has_outcomes.store(true, Ordering::Release);
        if let Some(w) = self.wake.take() { w(); }
    }

    pub(super) fn finish(mut self, ep: EncodedPreview) {
        self.completed = true;
        self.push(WorkerOutcome::Finished(ep));
    }
}

impl Drop for EncodeGuard {
    fn drop(&mut self) {
        if !self.completed {
            let server = std::mem::take(&mut self.server);
            let id = std::mem::take(&mut self.id);
            self.push(WorkerOutcome::Aborted { server, id, seq: self.seq });
        }
    }
}

/// Explicit per-session state machine for off-UI preview encoding (`Idle` entries are removed
/// from `PreviewsInner::encoding` so the map stays empty at rest).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PreviewEncodeState {
    #[default]
    Idle,
    Encoding { seq: u64, stamp: u64, turn: Option<usize> },
}

#[derive(Clone, Copy)]
pub(super) enum PreviewEncodeEvent {
    Start { seq: u64, stamp: u64, turn: Option<usize> },
    Cancel,
    Finished { seq: u64 },
    Aborted { seq: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewEncodeEffect { None, Accept }

impl PreviewEncodeState {
    fn is_encoding(&self, stamp: u64, turn: Option<usize>) -> bool {
        matches!(self, Self::Encoding { stamp: st, turn: tu, .. } if *st == stamp && *tu == turn)
    }

    fn step(&mut self, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        match (&*self, event) {
            (_, PreviewEncodeEvent::Start { seq, stamp, turn }) => { *self = Self::Encoding { seq, stamp, turn }; PreviewEncodeEffect::None }
            (_, PreviewEncodeEvent::Cancel) => { *self = Self::Idle; PreviewEncodeEffect::None }
            (Self::Encoding { seq: cur, .. }, PreviewEncodeEvent::Finished { seq }) if *cur == seq => { *self = Self::Idle; PreviewEncodeEffect::Accept }
            (Self::Encoding { seq: cur, .. }, PreviewEncodeEvent::Aborted { seq }) if *cur == seq => { *self = Self::Idle; PreviewEncodeEffect::None }
            _ => PreviewEncodeEffect::None,
        }
    }
}

#[derive(Default)]
struct PreviewsInner {
    kept: HashMap<PreviewKey, (KeptPreview, u64)>,
    next_seq: u64,
    encoding: HashMap<PreviewKey, PreviewEncodeState>,
    last_boot_taken: Option<(ServerKey, String)>,
}

impl PreviewsInner {
    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.next_seq
    }

    fn step_encode(&mut self, key: PreviewKey, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        match event {
            PreviewEncodeEvent::Start { .. } => self.encoding.entry(key).or_default().step(event),
            other => {
                if self.encoding.is_empty() { return PreviewEncodeEffect::None; }
                let Some(state) = self.encoding.get_mut(&key) else { return PreviewEncodeEffect::None };
                let effect = state.step(other);
                if *state == PreviewEncodeState::Idle { self.encoding.remove(&key); }
                effect
            }
        }
    }
}

/// What each session's preview was last written (or read) from: its messages' stamp, the turn the
/// place it starts from stood in, and the payload signature for skipping byte-identical writes
/// (`RefCell` so write-behind updates never bump the `RESTORE` tracked slot).
#[derive(Default)]
pub struct Previews {
    inner: RefCell<PreviewsInner>,
    pub(super) outcomes: Arc<Mutex<Vec<WorkerOutcome>>>,
    pub(super) has_outcomes: Arc<AtomicBool>,
}

impl Previews {
    fn collect_alias_encoding(&self, host: &dyn RestoreHost, canonical: &ServerKey, id: &str) -> Vec<PreviewKey> {
        let inner = self.inner.borrow();
        if inner.encoding.is_empty() { return Vec::new(); }
        inner.encoding.keys()
            .filter(|(s, i)| i.as_str() == id && s.as_str() != canonical.as_str() && same_server_str(host, s, canonical))
            .cloned()
            .collect()
    }

    pub(super) fn get(&self, host: &dyn RestoreHost, server: &str, id: &str) -> Option<KeptPreview> {
        if self.inner.borrow().kept.is_empty() { return None; }
        let key = preview_key(host, server, id);
        self.inner.borrow().kept.get(&key).map(|entry| entry.0)
    }
    pub(super) fn len(&self) -> usize { self.inner.borrow().kept.len() }
    pub(super) fn cancel_pending(&self, host: &dyn RestoreHost, server: &str, id: &str) {
        if self.inner.borrow().encoding.is_empty() { return; }
        let norm = normalize_server(host, server);
        let stale = self.collect_alias_encoding(host, &norm, id);
        let key = (norm.as_str().to_owned(), id.to_owned());
        let mut inner = self.inner.borrow_mut();
        for k in stale { inner.encoding.remove(&k); }
        if key.0.as_str() != server {
            inner.encoding.remove(&(server.to_owned(), id.to_owned()));
        }
        inner.step_encode(key, PreviewEncodeEvent::Cancel);
    }
    pub(super) fn step_outcome(&self, host: &dyn RestoreHost, server: &str, id: &str, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        if self.inner.borrow().encoding.is_empty() { return PreviewEncodeEffect::None; }
        let norm = normalize_server(host, server);
        let is_alias = norm.as_str() != server;
        let key = (norm.as_str().to_owned(), id.to_owned());
        let mut inner = self.inner.borrow_mut();
        if inner.encoding.contains_key(&key) {
            let effect = inner.step_encode(key, event);
            if is_alias {
                inner.encoding.remove(&(server.to_owned(), id.to_owned()));
            }
            if effect == PreviewEncodeEffect::Accept && !inner.encoding.is_empty() {
                drop(inner);
                let stale = self.collect_alias_encoding(host, &norm, id);
                if !stale.is_empty() {
                    let mut inner = self.inner.borrow_mut();
                    for k in stale { inner.encoding.remove(&k); }
                }
            }
            return effect;
        }
        if !is_alias { return PreviewEncodeEffect::None; }
        let raw = (server.to_owned(), id.to_owned());
        let superseded = match (inner.kept.get(&key), inner.encoding.get(&raw)) {
            (Some(kept), Some(PreviewEncodeState::Encoding { seq, .. })) => kept.1 >= *seq,
            _ => false,
        };
        if superseded {
            inner.encoding.remove(&raw);
            return PreviewEncodeEffect::None;
        }
        inner.step_encode(raw, event)
    }

    pub(super) fn is_encoding(&self, host: &dyn RestoreHost, server: &str, id: &str, stamp: u64, turn: Option<usize>) -> bool {
        if self.inner.borrow().encoding.is_empty() { return false; }
        let key = preview_key(host, server, id);
        self.inner.borrow().encoding.get(&key).is_some_and(|st| st.is_encoding(stamp, turn))
    }

    pub(super) fn insert_kept(&self, host: &dyn RestoreHost, server: &str, id: String, kept: KeptPreview) {
        let norm = normalize_server(host, server);
        let stale = self.collect_alias_encoding(host, &norm, &id);
        let key = (norm.as_str().to_owned(), id);
        let mut inner = self.inner.borrow_mut();
        if !inner.encoding.is_empty() {
            for k in stale { inner.encoding.remove(&k); }
            if norm.as_str() != server {
                inner.encoding.remove(&(server.to_owned(), key.1.clone()));
            }
            inner.step_encode(key.clone(), PreviewEncodeEvent::Cancel);
        }
        let seq = inner.bump_seq();
        inner.kept.insert(key, (kept, seq));
    }

    pub(super) fn note_boot_taken(&self, server: ServerKey, id: String) {
        self.inner.borrow_mut().last_boot_taken = Some((server, id));
    }

    pub(super) fn take_last_boot_server(&self, id: &str) -> Option<ServerKey> {
        self.inner.borrow_mut().last_boot_taken.take().filter(|(_, taken)| taken == id).map(|(s, _)| s)
    }

    pub(super) fn start_encode(&self, host: &dyn RestoreHost, server: &str, id: &str, stamp: u64, turn: Option<usize>) -> (u64, Arc<Mutex<Vec<WorkerOutcome>>>, Arc<AtomicBool>) {
        let norm = normalize_server(host, server);
        let stale = self.collect_alias_encoding(host, &norm, id);
        let key = (norm.as_str().to_owned(), id.to_owned());
        let mut inner = self.inner.borrow_mut();
        for k in stale { inner.encoding.remove(&k); }
        if key.0.as_str() != server && !inner.encoding.is_empty() {
            inner.encoding.remove(&(server.to_owned(), id.to_owned()));
        }
        let seq = inner.bump_seq();
        inner.step_encode(key, PreviewEncodeEvent::Start { seq, stamp, turn });
        (seq, self.outcomes.clone(), self.has_outcomes.clone())
    }

    pub(super) fn retain_open(&self, keep_server: &ServerKey, keep_id: &str, tabs: &[(ServerKey, String)], same: &dyn Fn(&str, &ServerKey) -> bool) {
        self.inner.borrow_mut().kept.retain(|(srv, id), _| is_open_tab(srv, id, keep_server, keep_id, tabs, same));
    }

    pub(super) fn mark_closed_pruned(&self, keep_server: &ServerKey, keep_id: &str, tabs: &[(ServerKey, String)], same: &dyn Fn(&str, &ServerKey) -> bool) {
        for ((srv, id), (entry, _)) in &mut self.inner.borrow_mut().kept {
            if entry.older == KeptOlder::Persisted(true) && !is_open_tab(srv, id, keep_server, keep_id, tabs, same) {
                entry.older = KeptOlder::Pruned;
            }
        }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(inner) = self.inner.try_borrow() {
            total = total
                .saturating_add(inner.kept.capacity().saturating_mul(size_of::<PreviewKey>() + size_of::<(KeptPreview, u64)>() + 1))
                .saturating_add(inner.encoding.capacity().saturating_mul(size_of::<PreviewKey>() + size_of::<PreviewEncodeState>() + 1));
            for (srv, id) in inner.kept.keys().chain(inner.encoding.keys()) {
                total = total.saturating_add(srv.capacity()).saturating_add(id.capacity());
            }
            if let Some((_, id)) = &inner.last_boot_taken {
                total = total.saturating_add(id.capacity());
            }
        }
        if let Ok(outcomes) = self.outcomes.try_lock() {
            total = total.saturating_add(outcomes.capacity().saturating_mul(size_of::<WorkerOutcome>()));
            for item in outcomes.iter() {
                match item {
                    WorkerOutcome::Finished(ep) => total = total.saturating_add(ep.server.capacity()).saturating_add(ep.id.capacity()).saturating_add(ep.bytes.capacity()),
                    WorkerOutcome::Aborted { server, id, .. } => total = total.saturating_add(server.capacity()).saturating_add(id.capacity()),
                }
            }
        }
        total
    }
}

/// Prunes closed-tab `Previews` entries (above 64) and refreshes the global `older_key` map.
pub(super) fn prune_after_commit(
    host: &mut dyn RestoreHost,
    server: &str,
    id: &str,
    older: bool,
    update_older: bool,
    older_key: &str,
) {
    let over = host.restore().previews.len() > 64;
    if !update_older && !over { return; }
    let tabs: Vec<(ServerKey, String)> = host.tabs().into_iter().filter(|t| !t.is_draft).map(|t| (host.normalize_peer_key(&t.server), t.id)).collect();
    let keep_server = normalize_server(host, server);
    {
        let h: &dyn RestoreHost = host;
        let same = |a: &str, b: &ServerKey| same_server_str(h, a, b);
        if over { h.restore().previews.retain_open(&keep_server, id, &tabs, &same); }
        if update_older { h.restore().previews.mark_closed_pruned(&keep_server, id, &tabs, &same); }
    }
    if update_older {
        let entry_key = older_entry_key(&keep_server, id);
        let keep_srv = keep_server.as_str();
        host.storage_update_json(crate::GLOBAL, older_key, &mut |map| {
            map.retain(|k, _| {
                let (srv, sid) = parse_older_key(k);
                if sid == id && srv == keep_srv { return older && k == entry_key.as_str(); }
                tabs.iter().any(|(ts, ti)| ti.as_str() == sid && ts.as_str() == srv)
            });
            if older { map.insert(entry_key.clone(), true.into()); }
        });
    }
}
