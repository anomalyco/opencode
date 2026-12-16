//! The kept-preview store ([`Previews`]) and the off-UI encode worker's explicit per-session
//! state machine ([`PreviewEncodeState`]), with the RAII [`EncodeGuard`] that reports every
//! finished, dropped or panicking job back to the UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
    Aborted { id: String, seq: u64 },
}

/// RAII guard moved into off-UI preview jobs so dropped, stranded, or panicking workers clear
/// [`PreviewEncodeState::Encoding`] instead of stranding the session forever.
pub(super) struct EncodeGuard {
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
            let id = std::mem::take(&mut self.id);
            self.push(WorkerOutcome::Aborted { id, seq: self.seq });
        }
    }
}

/// Explicit per-session state machine for off-UI preview encoding (`Idle` entries are removed
/// from `PreviewsInner::encoding` so the map stays empty at rest).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum PreviewEncodeState {
    #[default]
    Idle,
    Encoding { seq: u64, server: String, stamp: u64, turn: Option<usize> },
}

pub(super) enum PreviewEncodeEvent {
    Start { seq: u64, server: String, stamp: u64, turn: Option<usize> },
    Cancel,
    Finished { seq: u64 },
    Aborted { seq: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewEncodeEffect { None, Accept }

impl PreviewEncodeState {
    fn is_encoding(&self, server: &str, stamp: u64, turn: Option<usize>) -> bool {
        matches!(self, Self::Encoding { server: s, stamp: st, turn: tu, .. } if s == server && *st == stamp && *tu == turn)
    }

    fn step(&mut self, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        match (&*self, event) {
            (_, PreviewEncodeEvent::Start { seq, server, stamp, turn }) => { *self = Self::Encoding { seq, server, stamp, turn }; PreviewEncodeEffect::None }
            (_, PreviewEncodeEvent::Cancel) => { *self = Self::Idle; PreviewEncodeEffect::None }
            (Self::Encoding { seq: cur, .. }, PreviewEncodeEvent::Finished { seq }) if *cur == seq => { *self = Self::Idle; PreviewEncodeEffect::Accept }
            (Self::Encoding { seq: cur, .. }, PreviewEncodeEvent::Aborted { seq }) if *cur == seq => { *self = Self::Idle; PreviewEncodeEffect::None }
            _ => PreviewEncodeEffect::None,
        }
    }
}

#[derive(Default)]
struct PreviewsInner {
    kept: HashMap<String, KeptPreview>,
    next_seq: u64,
    encoding: HashMap<String, PreviewEncodeState>,
}

impl PreviewsInner {
    fn step_encode(&mut self, id: &str, event: PreviewEncodeEvent) -> PreviewEncodeEffect {
        match event {
            PreviewEncodeEvent::Start { .. } => self.encoding.entry(id.to_owned()).or_default().step(event),
            other => {
                let Some(state) = self.encoding.get_mut(id) else { return PreviewEncodeEffect::None };
                let effect = state.step(other);
                if *state == PreviewEncodeState::Idle { self.encoding.remove(id); }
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
    pub(super) fn get(&self, id: &str) -> Option<KeptPreview> { self.inner.borrow().kept.get(id).copied() }
    pub(super) fn len(&self) -> usize { self.inner.borrow().kept.len() }
    pub(super) fn retain_kept(&self, keep: impl FnMut(&String, &mut KeptPreview) -> bool) { self.inner.borrow_mut().kept.retain(keep); }
    pub(super) fn cancel_pending(&self, id: &str) { self.inner.borrow_mut().step_encode(id, PreviewEncodeEvent::Cancel); }
    pub(super) fn step_outcome(&self, id: &str, event: PreviewEncodeEvent) -> PreviewEncodeEffect { self.inner.borrow_mut().step_encode(id, event) }

    pub(super) fn is_encoding(&self, id: &str, server: &str, stamp: u64, turn: Option<usize>) -> bool {
        self.inner.borrow().encoding.get(id).is_some_and(|st| st.is_encoding(server, stamp, turn))
    }

    pub(super) fn insert_kept(&self, id: String, kept: KeptPreview) {
        let mut inner = self.inner.borrow_mut();
        inner.step_encode(&id, PreviewEncodeEvent::Cancel);
        inner.kept.insert(id, kept);
    }

    pub(super) fn start_encode(&self, id: &str, server: String, stamp: u64, turn: Option<usize>) -> (u64, Arc<Mutex<Vec<WorkerOutcome>>>, Arc<AtomicBool>) {
        let mut inner = self.inner.borrow_mut();
        inner.next_seq = inner.next_seq.wrapping_add(1).max(1);
        let seq = inner.next_seq;
        inner.step_encode(id, PreviewEncodeEvent::Start { seq, server, stamp, turn });
        (seq, self.outcomes.clone(), self.has_outcomes.clone())
    }

    pub(super) fn mark_closed_pruned(&self, keep_id: &str, tabs: &[String]) {
        for (session, entry) in &mut self.inner.borrow_mut().kept {
            if session != keep_id && entry.older == KeptOlder::Persisted(true) && !tabs.contains(session) {
                entry.older = KeptOlder::Pruned;
            }
        }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(inner) = self.inner.try_borrow() {
            total = total
                .saturating_add(inner.kept.capacity().saturating_mul(size_of::<String>() + size_of::<KeptPreview>() + 1))
                .saturating_add(inner.encoding.capacity().saturating_mul(size_of::<String>() + size_of::<PreviewEncodeState>() + 1));
            for k in inner.kept.keys() { total = total.saturating_add(k.capacity()); }
            for (k, st) in &inner.encoding {
                total = total.saturating_add(k.capacity());
                if let PreviewEncodeState::Encoding { server, .. } = st { total = total.saturating_add(server.capacity()); }
            }
        }
        if let Ok(outcomes) = self.outcomes.try_lock() {
            total = total.saturating_add(outcomes.capacity().saturating_mul(size_of::<WorkerOutcome>()));
            for item in outcomes.iter() {
                match item {
                    WorkerOutcome::Finished(ep) => total = total.saturating_add(ep.server.capacity()).saturating_add(ep.id.capacity()).saturating_add(ep.bytes.capacity()),
                    WorkerOutcome::Aborted { id, .. } => total = total.saturating_add(id.capacity()),
                }
            }
        }
        total
    }
}
