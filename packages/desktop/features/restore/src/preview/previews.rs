//! The kept-preview store ([`Previews`]) and the off-UI encode worker's explicit per-session
//! state machine ([`PreviewEncodeState`]), with the RAII [`EncodeGuard`] that reports every
//! finished, dropped or panicking job back to the UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::servers::ServerKey;

use crate::RestoreHost;

type PreviewKey = (String, String);

pub(super) fn normalize_server(host: &dyn RestoreHost, server: &str) -> ServerKey {
    host.normalize_peer_key(&ServerKey::new(server))
}

fn preview_key(host: &dyn RestoreHost, server: &str, id: &str) -> PreviewKey {
    (normalize_server(host, server).as_str().to_owned(), id.to_owned())
}

/// Persisted `rune.preview.older` key: `<normalized_server>\n<id>` for every server (including
/// `sidecar`) so new writes never emit bare-`id` rows that could collide with pre-upgrade rows.
pub(super) fn older_entry_key(server: &ServerKey, id: &str) -> String {
    format!("{}\n{id}", server.as_str())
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
    /// Was `Persisted(_)` when pruned from `rune.preview.older` while closed; triggers
    /// re-inserting the scoped flag (without rewriting identical preview bytes) once reopened.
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
    Finished(EncodedPreview, Weak<()>),
    Aborted { server: String, id: String, token: Weak<()> },
}

/// RAII guard moved into off-UI preview jobs so dropped, stranded, or panicking workers clear
/// [`PreviewEncodeState::Encoding`] instead of stranding the session forever.
pub(super) struct EncodeGuard {
    pub(super) server: String,
    pub(super) id: String,
    pub(super) token: Weak<()>,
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
        let token = std::mem::take(&mut self.token);
        self.push(WorkerOutcome::Finished(ep, token));
    }
}

impl Drop for EncodeGuard {
    fn drop(&mut self) {
        if !self.completed {
            let server = std::mem::take(&mut self.server);
            let id = std::mem::take(&mut self.id);
            let token = std::mem::take(&mut self.token);
            self.push(WorkerOutcome::Aborted { server, id, token });
        }
    }
}

fn is_live_token(current: &Arc<()>, candidate: &Weak<()>) -> bool {
    candidate.upgrade().is_some_and(|tok| Arc::ptr_eq(current, &tok))
}

/// Explicit per-session state machine for off-UI preview encoding (`Idle` entries are removed
/// from `PreviewsInner::encoding` so the map stays empty at rest). Each active encode owns a sole
/// `Arc<()>` token; workers hold `Weak<()>` so superseded completions reject without global counters.
#[derive(Debug, Default)]
pub(super) enum PreviewEncodeState {
    #[default]
    Idle,
    Encoding { token: Arc<()>, stamp: u64, turn: Option<usize> },
}

pub(super) enum PreviewEncodeEvent {
    Start { token: Arc<()>, stamp: u64, turn: Option<usize> },
    Cancel,
    Finished { token: Weak<()> },
    Aborted { token: Weak<()> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewEncodeEffect { None, Accept }

impl PreviewEncodeState {
    fn is_encoding(&self, stamp: u64, turn: Option<usize>) -> bool {
        matches!(self, Self::Encoding { stamp: st, turn: tu, .. } if *st == stamp && *tu == turn)
    }

    fn step(&mut self, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        match (&*self, event) {
            (_, PreviewEncodeEvent::Start { token, stamp, turn }) => { *self = Self::Encoding { token, stamp, turn }; PreviewEncodeEffect::None }
            (_, PreviewEncodeEvent::Cancel) => { *self = Self::Idle; PreviewEncodeEffect::None }
            (Self::Encoding { token, .. }, PreviewEncodeEvent::Finished { token: cand }) if is_live_token(token, &cand) => { *self = Self::Idle; PreviewEncodeEffect::Accept }
            (Self::Encoding { token, .. }, PreviewEncodeEvent::Aborted { token: cand }) if is_live_token(token, &cand) => { *self = Self::Idle; PreviewEncodeEffect::None }
            _ => PreviewEncodeEffect::None,
        }
    }
}

#[derive(Default)]
struct PreviewsInner {
    kept: HashMap<PreviewKey, KeptPreview>,
    encoding: HashMap<PreviewKey, PreviewEncodeState>,
}

impl PreviewsInner {
    fn step_encode(&mut self, key: PreviewKey, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        match event {
            PreviewEncodeEvent::Start { .. } => self.encoding.entry(key).or_default().step(event),
            other => {
                if self.encoding.is_empty() { return PreviewEncodeEffect::None; }
                let Some(state) = self.encoding.get_mut(&key) else { return PreviewEncodeEffect::None };
                let effect = state.step(other);
                if matches!(*state, PreviewEncodeState::Idle) { self.encoding.remove(&key); }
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
    /// Re-keys any `wasm32` alias encode entries for `id` onto their canonical key; if the
    /// canonical key already has an active encode or kept preview, drops the alias (invalidating
    /// its `Weak<()>` token) so stale alias work cannot overwrite or cancel newer canonical work.
    fn consolidate_encoding(&self, host: &dyn RestoreHost, id: &str) {
        let moves: Vec<(PreviewKey, PreviewKey)> = {
            let inner = self.inner.borrow();
            if inner.encoding.is_empty() { return; }
            inner.encoding.keys()
                .filter(|(_, i)| i.as_str() == id)
                .filter_map(|k| {
                    let norm = normalize_server(host, &k.0);
                    (norm.as_str() != k.0.as_str()).then(|| (k.clone(), (norm.as_str().to_owned(), k.1.clone())))
                })
                .collect()
        };
        if moves.is_empty() { return; }
        let mut inner = self.inner.borrow_mut();
        for (raw, canonical) in moves {
            let Some(state) = inner.encoding.remove(&raw) else { continue };
            if !inner.encoding.contains_key(&canonical) && !inner.kept.contains_key(&canonical) {
                inner.encoding.insert(canonical, state);
            }
        }
    }

    pub(super) fn get(&self, host: &dyn RestoreHost, server: &str, id: &str) -> Option<KeptPreview> {
        if self.inner.borrow().kept.is_empty() { return None; }
        let key = preview_key(host, server, id);
        self.inner.borrow().kept.get(&key).copied()
    }
    pub(super) fn len(&self) -> usize { self.inner.borrow().kept.len() }
    pub(super) fn cancel_pending(&self, host: &dyn RestoreHost, server: &str, id: &str) {
        if self.inner.borrow().encoding.is_empty() { return; }
        self.consolidate_encoding(host, id);
        let key = preview_key(host, server, id);
        self.inner.borrow_mut().step_encode(key, PreviewEncodeEvent::Cancel);
    }
    pub(super) fn step_outcome(&self, host: &dyn RestoreHost, server: &str, id: &str, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        if self.inner.borrow().encoding.is_empty() { return PreviewEncodeEffect::None; }
        if matches!(&event, PreviewEncodeEvent::Finished { token } | PreviewEncodeEvent::Aborted { token } if token.strong_count() == 0) {
            return PreviewEncodeEffect::None;
        }
        self.consolidate_encoding(host, id);
        let key = preview_key(host, server, id);
        self.inner.borrow_mut().step_encode(key, event)
    }

    pub(super) fn is_encoding(&self, host: &dyn RestoreHost, server: &str, id: &str, stamp: u64, turn: Option<usize>) -> bool {
        if self.inner.borrow().encoding.is_empty() { return false; }
        let key = preview_key(host, server, id);
        self.inner.borrow().encoding.get(&key).is_some_and(|st| st.is_encoding(stamp, turn))
    }

    pub(super) fn insert_kept(&self, host: &dyn RestoreHost, server: &str, id: String, kept: KeptPreview) {
        self.consolidate_encoding(host, &id);
        let key = (normalize_server(host, server).as_str().to_owned(), id);
        let mut inner = self.inner.borrow_mut();
        if !inner.encoding.is_empty() {
            inner.step_encode(key.clone(), PreviewEncodeEvent::Cancel);
        }
        inner.kept.insert(key, kept);
    }

    pub(super) fn start_encode(&self, host: &dyn RestoreHost, server: &str, id: &str, stamp: u64, turn: Option<usize>) -> (Weak<()>, Arc<Mutex<Vec<WorkerOutcome>>>, Arc<AtomicBool>) {
        self.consolidate_encoding(host, id);
        let key = preview_key(host, server, id);
        let token = Arc::new(());
        let weak = Arc::downgrade(&token);
        self.inner.borrow_mut().step_encode(key, PreviewEncodeEvent::Start { token, stamp, turn });
        (weak, self.outcomes.clone(), self.has_outcomes.clone())
    }

    pub(super) fn retain_open(&self, keep_server: &ServerKey, keep_id: &str, tabs: &[(ServerKey, String)], same: &dyn Fn(&str, &ServerKey) -> bool) {
        self.inner.borrow_mut().kept.retain(|(srv, id), _| is_open_tab(srv, id, keep_server, keep_id, tabs, same));
    }

    pub(super) fn mark_closed_pruned(&self, keep_server: &ServerKey, keep_id: &str, tabs: &[(ServerKey, String)], same: &dyn Fn(&str, &ServerKey) -> bool) {
        for ((srv, id), entry) in &mut self.inner.borrow_mut().kept {
            if matches!(entry.older, KeptOlder::Persisted(_)) && !is_open_tab(srv, id, keep_server, keep_id, tabs, same) {
                entry.older = KeptOlder::Pruned;
            }
        }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(inner) = self.inner.try_borrow() {
            total = total
                .saturating_add(inner.kept.capacity().saturating_mul(size_of::<PreviewKey>() + size_of::<KeptPreview>() + 1))
                .saturating_add(inner.encoding.capacity().saturating_mul(size_of::<PreviewKey>() + size_of::<PreviewEncodeState>() + 1));
            for (srv, id) in inner.kept.keys().chain(inner.encoding.keys()) {
                total = total.saturating_add(srv.capacity()).saturating_add(id.capacity());
            }
        }
        if let Ok(outcomes) = self.outcomes.try_lock() {
            total = total.saturating_add(outcomes.capacity().saturating_mul(size_of::<WorkerOutcome>()));
            for item in outcomes.iter() {
                match item {
                    WorkerOutcome::Finished(ep, _) => total = total.saturating_add(ep.server.capacity()).saturating_add(ep.id.capacity()).saturating_add(ep.bytes.capacity()),
                    WorkerOutcome::Aborted { server, id, .. } => total = total.saturating_add(server.capacity()).saturating_add(id.capacity()),
                }
            }
        }
        total
    }
}

/// Prunes closed-tab `Previews` entries (above 64) and refreshes the global `older_key` map,
/// preserving unambiguous pre-upgrade bare-`id` rows until migrated to a scoped key.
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
    let prune_global = update_older && !host.has_other_windows();
    let tabs: Vec<(ServerKey, String)> = if over || prune_global {
        host.tabs().into_iter().filter(|t| !t.is_draft).map(|t| (host.normalize_peer_key(&t.server), t.id)).collect()
    } else {
        Vec::new()
    };
    let keep_server = normalize_server(host, server);
    if over || prune_global {
        let h: &dyn RestoreHost = host;
        let same = |a: &str, b: &ServerKey| same_server_str(h, a, b);
        if over { h.restore().previews.retain_open(&keep_server, id, &tabs, &same); }
        if prune_global { h.restore().previews.mark_closed_pruned(&keep_server, id, &tabs, &same); }
    }
    if update_older {
        let entry_key = older_entry_key(&keep_server, id);
        let keep_srv = keep_server.as_str();
        host.storage_update_json(crate::GLOBAL, older_key, &mut |map| {
            if prune_global {
                let to_remove: Vec<String> = {
                    let keep_bare = |sid: &str| -> bool {
                        if sid == id { return false; }
                        let mut owner: Option<&ServerKey> = None;
                        for (ts, ti) in &tabs {
                            if ti.as_str() != sid { continue; }
                            match owner {
                                None => owner = Some(ts),
                                Some(prev) if prev.as_str() != ts.as_str() => return false,
                                Some(_) => {}
                            }
                        }
                        owner.is_some_and(|srv| !map.contains_key(&older_entry_key(srv, sid)))
                    };
                    map.keys()
                        .filter(|k| {
                            if let Some((srv, sid)) = k.split_once('\n') {
                                !(sid == id && srv == keep_srv)
                                    && !tabs.iter().any(|(ts, ti)| ti.as_str() == sid && ts.as_str() == srv)
                            } else {
                                !keep_bare(k.as_str())
                            }
                        })
                        .cloned()
                        .collect()
                };
                for k in to_remove { map.remove(&k); }
            }
            map.insert(entry_key.clone(), older.into());
        });
    }
}

/// Synchronously persists the settled offline copy and (when still open in a tab) boot preview for
/// a departed session on the checked-out `server`, keeping `Copies` and `Previews` caches in sync.
pub fn save_departed_session(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if !host.same_peer_key(server, &host.active_server()) { return; }
    let preview_target = {
        let h: &dyn RestoreHost = host;
        let Some(t) = h.transcript(id) else { return };
        if t.messages.is_empty()
            || h.has_pages_gap(id)
            || h.is_cold_transcript(id)
            || super::is_busy(h, id, &t.messages)
        {
            return;
        }
        let open_tab = h
            .tabs()
            .into_iter()
            .any(|tab| !tab.is_draft && tab.id.as_str() == id && h.same_peer_key(&tab.server, server));
        open_tab.then(|| (super::stamp(&t.messages, h.transcript_version(id)), super::place_turn(h, id, &t.messages)))
    };
    if let Some((msg_stamp, turn)) = preview_target {
        super::write_preview_sync(host, server.as_str(), id, msg_stamp, turn);
    }
    super::flush_live_session_copy(host, server, id, true);
}
