//! The shown session's first screen, kept in the app's database so the next launch paints it
//! from the boot packet before any server answers (`opencode_kit::model::preview`, a compact
//! binary form decoded without parsing JSON). It's the session's last two turns (what a window
//! opened at the bottom shows, and one scroll step up), at most [`BYTES`]; read up from its end,
//! it's the turn of the place the window keeps ([`crate::places`]) and what follows it, up to
//! [`PLACE_BYTES`], so the next launch draws the place in its first frame. When that stops short
//! of the end, the latest page lands under it with a gap between, which history fills first
//! (`session_pages`: `State::gap`).
//!
//! It's written when it would change what a launch shows: when the shown session settles (its
//! reply finished, a message came or went), when the window's place moves to another turn and
//! holds still ([`preview_place`], as the place is written), and, streaming or not, as the
//! window hides, closes or quits. A streamed token or a scroll step never writes it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::model::{CompactionStatus, Message, Part, ToolStatus, Transcript, preview};
use opencode_kit::servers::ServerKey;

use crate::state::{PreviewDebounceEffect, PreviewDebounceEvent};
use crate::{RestoreHost, RestoreRoute};

/// A preview stays inside the boot record's first read (64 KiB pages).
const BYTES: usize = 48 * 1024;
/// A place's preview: its turn and a few screens under it, not the whole way to the end.
const PLACE_BYTES: usize = 12 * 1024;
/// Maximum open session tabs stashed from the boot packet for synchronous Frame-0 tab switches.
const MAX_BOOT_PREVIEWS: usize = 16;
/// Post-launch window (seconds) after which unconsumed boot-packet previews are dropped so tabs
/// opened later fall back to on-demand SQLite copies instead of pinning boot buffers indefinitely.
pub const BOOT_PREVIEW_TTL_SECS: f64 = 30.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeptOlder {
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
struct KeptPreview {
    stamp: u64,
    turn: Option<usize>,
    /// `(len, hash)` of the last v7 `session_preview` payload read from or written to storage,
    /// avoiding disk rewrites when volatile `updated_at` / earlier-turn edits leave bytes identical.
    bytes_sig: Option<(usize, u64)>,
    older: KeptOlder,
}

impl KeptPreview {
    fn matches(self, stamp: u64, turn: Option<usize>) -> bool {
        self.stamp == stamp && self.turn == turn && self.older != KeptOlder::Pruned
    }
}

struct EncodedPreview {
    seq: u64,
    server: String,
    id: String,
    stamp: u64,
    turn: Option<usize>,
    updated: i64,
    bytes: Vec<u8>,
    sig: (usize, u64),
    older: bool,
}

enum WorkerOutcome {
    Finished(EncodedPreview),
    Aborted { id: String, seq: u64 },
}

/// RAII guard moved into off-UI preview jobs so dropped, stranded, or panicking workers clear
/// [`PreviewEncodeState::Encoding`] instead of stranding the session forever.
struct EncodeGuard {
    id: String,
    seq: u64,
    completed: bool,
    outcomes: Arc<Mutex<Vec<WorkerOutcome>>>,
    has_outcomes: Arc<AtomicBool>,
    wake: Option<rune::Waker>,
}

impl EncodeGuard {
    fn push(&mut self, outcome: WorkerOutcome) {
        self.outcomes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(outcome);
        self.has_outcomes.store(true, Ordering::Release);
        if let Some(w) = self.wake.take() { w(); }
    }

    fn finish(mut self, ep: EncodedPreview) {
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
enum PreviewEncodeState {
    #[default]
    Idle,
    Encoding { seq: u64, server: String, stamp: u64, turn: Option<usize> },
}

enum PreviewEncodeEvent {
    Start { seq: u64, server: String, stamp: u64, turn: Option<usize> },
    Cancel,
    Finished { seq: u64 },
    Aborted { seq: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewEncodeEffect { None, Accept }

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
    outcomes: Arc<Mutex<Vec<WorkerOutcome>>>,
    has_outcomes: Arc<AtomicBool>,
}

impl Previews {
    fn get(&self, id: &str) -> Option<KeptPreview> { self.inner.borrow().kept.get(id).copied() }
    fn len(&self) -> usize { self.inner.borrow().kept.len() }
    fn retain_kept(&self, keep: impl FnMut(&String, &mut KeptPreview) -> bool) { self.inner.borrow_mut().kept.retain(keep); }
    fn cancel_pending(&self, id: &str) { self.inner.borrow_mut().step_encode(id, PreviewEncodeEvent::Cancel); }
    fn step_outcome(&self, id: &str, event: PreviewEncodeEvent) -> PreviewEncodeEffect { self.inner.borrow_mut().step_encode(id, event) }

    fn is_encoding(&self, id: &str, server: &str, stamp: u64, turn: Option<usize>) -> bool {
        self.inner.borrow().encoding.get(id).is_some_and(|st| st.is_encoding(server, stamp, turn))
    }

    fn insert_kept(&self, id: String, kept: KeptPreview) {
        let mut inner = self.inner.borrow_mut();
        inner.step_encode(&id, PreviewEncodeEvent::Cancel);
        inner.kept.insert(id, kept);
    }

    fn start_encode(&self, id: &str, server: String, stamp: u64, turn: Option<usize>) -> (u64, Arc<Mutex<Vec<WorkerOutcome>>>, Arc<AtomicBool>) {
        let mut inner = self.inner.borrow_mut();
        inner.next_seq = inner.next_seq.wrapping_add(1).max(1);
        let seq = inner.next_seq;
        inner.step_encode(id, PreviewEncodeEvent::Start { seq, server, stamp, turn });
        (seq, self.outcomes.clone(), self.has_outcomes.clone())
    }

    fn mark_closed_pruned(&self, keep_id: &str, tabs: &[String]) {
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

/// Content signature `(byte_len, hash)` scoped by `server` for skipping byte-identical writes.
pub(crate) fn payload_sig(server: &str, bytes: &[u8]) -> (usize, u64) {
    let mut h = DefaultHasher::new();
    server.hash(&mut h);
    bytes.hash(&mut h);
    (bytes.len(), h.finish())
}

/// What a session's preview depends on, cheap to take every poll: its transcript's version,
/// which moves on any edit (a message that isn't the last one included), and its messages' stamp.
pub fn stamp(messages: &[Message], version: Option<u64>) -> u64 {
    let mut h = DefaultHasher::new();
    version.hash(&mut h);
    messages.len().hash(&mut h);
    if let Some(last) = messages.last() {
        last.id().hash(&mut h);
        match last {
            Message::Assistant(a) => (a.completed, a.parts.len(), a.has_error()).hash(&mut h),
            Message::Note { failed, step, .. } => (failed, step.completed).hash(&mut h),
            _ => {}
        }
    }
    h.finish()
}

/// The first message of the turn message `at` is in.
fn turn_of(messages: &[Message], at: usize) -> usize {
    if messages.is_empty() {
        return 0;
    }
    messages[..=at.min(messages.len() - 1)].iter().rposition(|m| matches!(m, Message::User { .. })).unwrap_or(0)
}

/// Minimal suffix start index and relative `turn` needed for [`encode`] to produce identical bytes.
fn preview_slice_start(messages: &[Message], turn: Option<usize>) -> (usize, Option<usize>) {
    let users: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| matches!(m, Message::User { .. })).map(|(i, _)| i).collect();
    let start = users.len().checked_sub(2).map_or(0, |i| users[i]);
    if let Some(place) = turn.filter(|&t| t < start) {
        let base = users.iter().copied().rev().find(|&u| u < place).unwrap_or(place);
        return (base, Some(place - base));
    }
    (start, None)
}

/// The preview's bytes: from the start of the turn before the last, trimmed from the front to fit.
/// From `turn`, the place's, instead when that's further up: its turn and the messages after it
/// up to [`PLACE_BYTES`] (the place's turn whole if it alone is more, up to [`BYTES`]).
pub fn encode(messages: &[Message], turn: Option<usize>) -> Vec<u8> {
    let users: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| matches!(m, Message::User { .. })).map(|(i, _)| i).collect();
    let start = users.len().checked_sub(2).map_or(0, |i| users[i]);
    if let Some(place) = turn.filter(|&t| t < start) {
        // From the turn before the place's, so the place isn't the transcript's first row, which
        // the history's loading look above it would move. The place's turn ends at the next
        // prompt.
        let turn = users.iter().copied().rev().find(|&u| u < place).unwrap_or(place);
        let own = users.iter().copied().find(|&u| u > place).unwrap_or(messages.len());
        if let Some(bytes) = preview::encode_prefix_within(&messages[turn..], own - turn, PLACE_BYTES, BYTES) {
            return bytes;
        }
    }
    preview::encode_suffix_within(&messages[start..], BYTES)
}

/// Retains `id`'s boot-packet preview bytes in memory before stage B drops the boot packet.
pub(crate) fn stash_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if id.is_empty() || host.has_transcript(id) || host.restore().boot_previews.len() >= MAX_BOOT_PREVIEWS {
        return;
    }
    let key = (server.clone(), id.to_owned());
    if host.restore().boot_previews.contains_key(&key) {
        return;
    }
    if let Some((_, bytes)) = host.storage_boot_preview(server.as_str(), id) {
        host.restore_mut().boot_previews.insert(key, bytes);
    }
}

/// The boot packet's preview of `id`, decoded into its transcript so Frame 0 draws immediately.
pub(crate) fn take_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) -> bool {
    let key = (server.clone(), id.to_owned());
    let stashed = if host.restore().boot_previews.contains_key(&key) {
        let bp = &mut host.restore_mut().boot_previews;
        let removed = bp.remove(&key);
        if bp.is_empty() && bp.capacity() > 0 {
            bp.shrink_to_fit();
        }
        removed
    } else {
        None
    };
    let Some(bytes) = stashed.or_else(|| host.storage_boot_preview(server.as_str(), id).map(|(_, b)| b)) else {
        return false;
    };
    let Some(messages) = preview::decode(&bytes) else { return false };
    if messages.is_empty() {
        return false;
    }
    // Only seed `bytes_sig` for current-version rows so legacy v2..=v6 previews upgrade to
    // compressed v7 on their first settled rewrite.
    let bytes_sig = (bytes.first() == Some(&preview::VERSION)).then(|| payload_sig(server.as_str(), &bytes));
    rune::marks::mark("state.preview");
    host.insert_transcript(id.to_owned(), Transcript::new(id.to_owned(), messages));
    let msg_stamp = host.transcript(id).map(|t| stamp(&t.messages, host.transcript_version(id))).unwrap_or_default();
    host.restore().previews.insert_kept(
        id.to_owned(),
        KeptPreview { stamp: msg_stamp, turn: None, bytes_sig, older: KeptOlder::Unknown },
    );
    true
}

/// Synchronously decodes any stashed boot preview for `id` on the active server so clicking an
/// open tab paints Frame 0 without waiting on storage or HTTP.
pub fn hydrate_boot_preview(host: &mut dyn RestoreHost, id: &str) -> bool {
    if host.has_transcript(id) {
        return false;
    }
    let server = host.active_server();
    if !take_boot_preview(host, &server, id) {
        return false;
    }
    let older = older(host, id);
    host.set_cold_transcript(crate::ColdTranscript { id: id.to_owned(), older });
    true
}

/// Drops any unconsumed boot preview for `(server, id)` once live server messages land.
pub fn clear_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    let key = (server.clone(), id.to_owned());
    if host.restore().boot_previews.contains_key(&key) {
        let bp = &mut host.restore_mut().boot_previews;
        bp.remove(&key);
        if bp.is_empty() && bp.capacity() > 0 {
            bp.shrink_to_fit();
        }
    }
}

/// Drops unconsumed boot previews whose owning server is live/online (`can_drop(server)`) and
/// frees map capacity when empty, preserving offline tabs' sole Frame-0 previews.
pub fn clear_stale_boot_previews(
    host: &mut dyn RestoreHost,
    can_drop: &dyn Fn(&ServerKey) -> bool,
) -> bool {
    let bp = &host.restore().boot_previews;
    let has_any = bp.keys().any(|(srv, _)| can_drop(srv)) || (bp.is_empty() && bp.capacity() > 0);
    if !has_any {
        return false;
    }
    let bp = &mut host.restore_mut().boot_previews;
    let before = bp.len();
    bp.retain(|(srv, _), _| !can_drop(srv));
    if bp.is_empty() && bp.capacity() > 0 {
        bp.shrink_to_fit();
    }
    bp.len() != before
}

/// The turn the shown session's place stands in, when it's read up from its end.
fn place_turn(host: &dyn RestoreHost, id: &str, messages: &[Message]) -> Option<usize> {
    let (row, _) = host.timeline_place(id)?;
    host.timeline_row_message(id, &row).map(|at| turn_of(messages, at))
}

/// The sessions whose preview starts after their first message (`{ <session>: true }`), in the
/// boot record with the previews: [`older`].
const OLDER: &str = "rune.preview.older";

/// Whether session `id` has messages before its preview's first, as the run that wrote the
/// preview saw it. A profile from before this was kept says yes: a session someone comes back to
/// is seldom two turns long.
pub(crate) fn older(host: &dyn RestoreHost, id: &str) -> bool {
    host.storage_json(crate::GLOBAL, OLDER).is_none_or(|v| v[id].as_bool() == Some(true))
}

/// Commits an encoded preview to storage and updates `Previews` via `RefCell` (zero `RESTORE`
/// slot bumps), skipping storage writes when the encoded bytes are identical while still restoring
/// `rune.preview.older` if pruned while closed.
fn commit_preview(host: &mut dyn RestoreHost, ep: EncodedPreview) {
    let EncodedPreview { seq: _, server, id, stamp: msg_stamp, turn, updated, bytes, sig, older } = ep;
    let prev = host.restore().previews.get(&id);
    let bytes_changed = prev.and_then(|p| p.bytes_sig) != Some(sig);
    let older_changed = match prev.map(|p| p.older) {
        // Re-add if another window or an earlier prune removed `id` from the global `OLDER` map.
        Some(KeptOlder::Persisted(kept)) if kept == older => {
            older && !bytes_changed && host.storage_json(crate::GLOBAL, OLDER).is_none_or(|v| v[id.as_str()].as_bool() != Some(true))
        }
        _ => true,
    };
    if bytes_changed { host.storage_set_preview(&server, &id, Some((updated, Arc::from(bytes)))); }
    host.restore().previews.insert_kept(
        id.clone(),
        KeptPreview { stamp: msg_stamp, turn, bytes_sig: Some(sig), older: KeptOlder::Persisted(older) },
    );
    // Kept for the sessions that have a tab: a closed one's preview goes with it.
    if bytes_changed || older_changed || host.restore().previews.len() > 64 {
        let tabs = host.session_tab_ids();
        if host.restore().previews.len() > 64 {
            host.restore().previews.retain_kept(|session, _| *session == id || tabs.contains(session));
        }
        if bytes_changed || older_changed {
            host.restore().previews.mark_closed_pruned(&id, &tabs);
            host.storage_update_json(crate::GLOBAL, OLDER, &mut |map| {
                map.retain(|session, _| *session == id || tabs.contains(session));
                if older { map.insert(id.clone(), true.into()); } else { map.remove(&id); }
            });
        }
    }
}

/// Drains finished or aborted off-UI preview worker outcomes through [`PreviewEncodeState`].
fn flush_encoded_previews(host: &mut dyn RestoreHost) {
    let has_outcomes = &host.restore().previews.has_outcomes;
    if !has_outcomes.load(Ordering::Acquire) || !has_outcomes.swap(false, Ordering::AcqRel) { return; }
    let ready = std::mem::take(
        &mut *host.restore().previews.outcomes.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for outcome in ready {
        match outcome {
            WorkerOutcome::Finished(ep) => {
                if host.restore().previews.step_outcome(&ep.id, PreviewEncodeEvent::Finished { seq: ep.seq }) == PreviewEncodeEffect::Accept {
                    commit_preview(host, ep);
                }
            }
            WorkerOutcome::Aborted { id, seq } => {
                host.restore().previews.step_outcome(&id, PreviewEncodeEvent::Aborted { seq });
            }
        }
    }
}

/// Synchronously encodes and writes the session's preview (used on window close and app quit,
/// when `now == true`, so shutdown never drops pending previews; window hide uses the async path).
fn write_preview_sync(host: &mut dyn RestoreHost, server: &str, id: &str, msg_stamp: u64, turn: Option<usize>) {
    if host.restore().previews.get(id).is_some_and(|p| p.matches(msg_stamp, turn)) {
        host.restore().previews.cancel_pending(id);
        return;
    }
    let (bytes, older) = {
        let Some(t) = host.transcript(id) else { return };
        let bytes = encode(&t.messages, turn);
        // Before the preview's first message: what the transcript holds, or what its server still does.
        let older = preview::count(&bytes).is_none_or(|n| n < t.messages.len()) || host.more_above(id);
        (bytes, older)
    };
    let sig = payload_sig(server, &bytes);
    let updated = host.session_updated(id).unwrap_or(0);
    commit_preview(host, EncodedPreview { seq: 0, server: server.to_owned(), id: id.to_owned(), stamp: msg_stamp, turn, updated, bytes, sig, older });
}

/// Encodes and zstd-compresses the session's preview off the UI thread on `host.run_background`
/// (used on settled turns, scroll-place dwell, and window hide when `now == false`), releasing
/// thread-local libzstd contexts before returning to the pool.
fn write_preview_async(host: &mut dyn RestoreHost, server: &str, id: &str, msg_stamp: u64, turn: Option<usize>) {
    if host.restore().previews.get(id).is_some_and(|p| p.matches(msg_stamp, turn)) {
        host.restore().previews.cancel_pending(id);
        return;
    }
    if host.restore().previews.is_encoding(id, server, msg_stamp, turn) {
        return;
    }
    let (messages, rel_turn, total_messages, more_above, updated) = {
        let Some(t) = host.transcript(id) else { return };
        let (start, rel_turn) = preview_slice_start(&t.messages, turn);
        (t.messages[start..].to_vec(), rel_turn, t.messages.len(), host.more_above(id), host.session_updated(id).unwrap_or(0))
    };
    let wake = host.waker();
    let (server_owned, id_owned) = (server.to_owned(), id.to_owned());
    let (seq, outcomes, has_outcomes) = host.restore().previews.start_encode(&id_owned, server_owned.clone(), msg_stamp, turn);
    let guard = EncodeGuard { id: id_owned.clone(), seq, completed: false, outcomes, has_outcomes, wake };
    host.run_background(Box::new(move || {
        let bytes = encode(&messages, rel_turn);
        let older = preview::count(&bytes).is_none_or(|n| n < total_messages) || more_above;
        let sig = payload_sig(&server_owned, &bytes);
        opencode_kit::model::release_tls_zstd_contexts();
        guard.finish(EncodedPreview { seq, server: server_owned, id: id_owned, stamp: msg_stamp, turn, updated, bytes, sig, older });
    }));
}

/// Whether session `id` is still actively running (between agent steps, running tools,
/// streaming, or compacting): skips intermediate preview/copy rewrites until the turn settles.
fn is_busy(host: &dyn RestoreHost, id: &str, messages: &[Message]) -> bool {
    if host.is_session_busy(id) {
        return true;
    }
    match messages.last() {
        Some(Message::Assistant(a)) => {
            (a.completed.is_none() && !a.has_error())
                || a.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)))
        }
        Some(Message::Note { step, .. }) => {
            step.completed.is_none()
                || step.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)))
        }
        Some(Message::Compaction(c)) => c.status == CompactionStatus::Running,
        _ => false,
    }
}

/// The shown session's place moved and held still (`places`): its preview runs from the
/// place's turn now. Not while busy/streaming, and not while the transcript is still the boot
/// record's.
pub fn preview_place(host: &mut dyn RestoreHost) {
    let (msg_stamp, turn) = {
        let Some(id) = host.active_session_id() else { return };
        let Some(t) = host.transcript(id) else { return };
        // Nor while history fills the gap under a place's preview: the transcript has a hole.
        if is_busy(host, id, &t.messages) || t.messages.is_empty() || host.is_cold_transcript(id) || host.has_pages_gap(id) {
            return;
        }
        let msg_stamp = stamp(&t.messages, host.transcript_version(id));
        let turn = place_turn(host, id, &t.messages);
        if host.restore().previews.get(id).is_some_and(|p| p.matches(msg_stamp, turn)) {
            host.restore().previews.cancel_pending(id);
            return;
        }
        (msg_stamp, turn)
    };
    let RestoreRoute::Session { server, id } = host.route() else { return };
    write_preview_async(host, server.as_str(), &id, msg_stamp, turn);
}

enum CopyWork {
    Sync(Vec<u8>),
    Async(Vec<Message>),
}

fn flush_open_tab_previews(host: &mut dyn RestoreHost, skip_id: Option<&str>) {
    let active_server = host.active_server();
    for tab in host.tabs().into_iter().filter(|t| !t.is_draft && t.server == active_server && skip_id != Some(t.id.as_str())) {
        let next = {
            let Some(t) = host.transcript(&tab.id) else { continue };
            if t.messages.is_empty() || host.is_cold_transcript(&tab.id) || host.has_pages_gap(&tab.id) {
                continue;
            }
            let msg_stamp = stamp(&t.messages, host.transcript_version(&tab.id));
            let turn = place_turn(host, &tab.id, &t.messages);
            if host.restore().previews.get(&tab.id).is_some_and(|p| p.matches(msg_stamp, turn)) {
                host.restore().previews.cancel_pending(&tab.id);
                None
            } else {
                Some((msg_stamp, turn))
            }
        };
        if let Some((msg_stamp, turn)) = next {
            write_preview_sync(host, tab.server.as_str(), &tab.id, msg_stamp, turn);
        }
    }
}

/// Cheap O(1) check whether a live settled session has an unpersisted copy waiting to encode.
fn live_copy_due(host: &dyn RestoreHost, server: &ServerKey, id: &str) -> bool {
    if *server != host.active_server() {
        return false;
    }
    let Some(t) = host.transcript(id) else { return false };
    if t.messages.is_empty() || host.has_pages_gap(id) || is_busy(host, id, &t.messages) {
        return false;
    }
    let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies::MESSAGES);
    if cold {
        return false;
    }
    let msg_stamp = stamp(&t.messages, host.transcript_version(id));
    crate::copies::copy_due(host, server, id, msg_stamp, false)
}

/// Encodes and stores/queues a live settled session when leaving it on the exact tick it settled
/// (before a worker populated `deferred`) or when flushing an unlanded worker on close/quit.
fn flush_live_session_copy(host: &mut dyn RestoreHost, server: &ServerKey, id: &str, sync: bool) {
    if *server != host.active_server() {
        return;
    }
    let work = {
        let Some(t) = host.transcript(id) else { return };
        if t.messages.is_empty() || host.has_pages_gap(id) || is_busy(host, id, &t.messages) {
            return;
        }
        let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies::MESSAGES);
        if cold {
            return;
        }
        let msg_stamp = stamp(&t.messages, host.transcript_version(id));
        if !crate::copies::copy_due(host, server, id, msg_stamp, sync) {
            return;
        }
        if sync {
            rune::marks::mark("state.copy.encode");
            let bytes = crate::copies::encode(&t.messages);
            rune::marks::mark("state.copy.encoded");
            (msg_stamp, CopyWork::Sync(bytes))
        } else {
            (msg_stamp, CopyWork::Async(crate::copies::encode_slice(&t.messages).to_vec()))
        }
    };
    match work.1 {
        CopyWork::Sync(bytes) => crate::copies::store_or_defer(host, server, id, work.0, bytes, true),
        CopyWork::Async(messages) => crate::copies::queue_encode(host, server.clone(), id.to_owned(), work.0, messages),
    }
}

/// Returns the active session ID when `poll_preview(..., true)` is about to synchronously encode a
/// strictly newer stamp than its buffered `deferred` copy (avoiding a double write on quit/close).
fn active_superseding_deferred<'a>(
    host: &dyn RestoreHost,
    current_route: Option<&'a (ServerKey, String)>,
) -> Option<&'a str> {
    let (server, id) = current_route?;
    if host.active_session_id() != Some(id.as_str()) {
        return None;
    }
    let deferred_stamp = host.restore().copies.deferred_stamp(server, id)?;
    let t = host.transcript(id)?;
    if t.messages.is_empty() || host.has_pages_gap(id) || is_busy(host, id, &t.messages) {
        return None;
    }
    let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies::MESSAGES);
    if cold {
        return None;
    }
    let msg_stamp = stamp(&t.messages, host.transcript_version(id));
    (msg_stamp != deferred_stamp && crate::copies::copy_due(host, server, id, msg_stamp, true)).then_some(id.as_str())
}

/// Keeps the shown session's preview current: when it settles, or (`now`) whatever it's doing,
/// as the window hides, closes or quits. Also manages offline `rune.copy` writes: encodes `v7`
/// compressed bytes on settle, defers repeat SQLite writes for 120 s per session, and flushes
/// buffered bytes directly on tab switch/close, cross-server switch, or `now`.
pub fn poll_preview(host: &mut dyn RestoreHost, now: bool) {
    flush_encoded_previews(host);
    crate::copies::flush_encoded(host, now);
    let route_ver = host.restore_versions().map(|v| v.route);
    let clock = host.clock();
    let mut pd = host.restore().preview_debounce.get();
    let effect = pd.step(PreviewDebounceEvent::Poll { route_ver, now: clock, force: now });
    host.restore().preview_debounce.set(pd);
    let current_route = match host.route() {
        RestoreRoute::Session { server, id } => Some((server, id)),
        _ => None,
    };
    let (defer_incoming, flush_departed_live) = match effect {
        PreviewDebounceEffect::Run { flush_departed_live } => (false, flush_departed_live),
        PreviewDebounceEffect::DeferIncoming { flush_departed_live } => (true, flush_departed_live),
    };
    if let Some((prev_server, prev_id)) = crate::copies::track_shown(host, current_route.as_ref()) {
        // Flush any pre-encoded `v7` copy directly (survives tab-close eviction & server swap).
        if host.restore().copies.has_deferred() {
            crate::copies::flush_deferred_session(host, &prev_server, &prev_id);
        }
        // Catch a turn that settled on the exact tick of switching away (if transcript is live).
        // During rapid tab switching (`!flush_departed_live`), record dirty departed sessions
        // without cloning messages so they encode once the route settles or on urgent close/quit.
        if flush_departed_live {
            flush_live_session_copy(host, &prev_server, &prev_id, now);
        } else if live_copy_due(host, &prev_server, &prev_id) {
            host.restore().copies.note_dirty_departed(prev_server, prev_id);
        }
    }
    let skip_id = if now { active_superseding_deferred(host, current_route.as_ref()) } else { None };
    crate::copies::flush_due_deferred(host, current_route.as_ref(), now, skip_id);
    if defer_incoming {
        return;
    }
    for (srv, id) in host.restore().copies.take_dirty_departed() {
        if current_route.as_ref().is_none_or(|(cs, ci)| *cs != srv || *ci != id) {
            flush_live_session_copy(host, &srv, &id, now);
        }
    }
    if now {
        let active = host.active_session_id().map(str::to_owned);
        if host.restore().copies.has_pending() {
            let pending: Vec<(ServerKey, String)> = host
                .restore()
                .copies
                .pending_iter()
                .filter(|(id, _)| active.as_deref() != Some(*id))
                .map(|(id, srv)| (srv.clone(), id.to_owned()))
                .collect();
            for (srv, id) in pending {
                flush_live_session_copy(host, &srv, &id, true);
            }
        }
        flush_open_tab_previews(host, active.as_deref());
    }

    let (msg_stamp, turn, needs_preview, copy) = {
        let Some(id) = host.active_session_id() else { return };
        let Some(t) = host.transcript(id) else { return };
        let busy = is_busy(host, id, &t.messages);
        // A transcript with a gap under a place's preview keeps the preview and copy it came from.
        if (busy && !now) || t.messages.is_empty() || host.has_pages_gap(id) {
            return;
        }
        let msg_stamp = stamp(&t.messages, host.transcript_version(id));
        // The session's copy for reading it later (`copies`), once it has settled.
        // A transcript that's still the boot record's two turns would overwrite a fuller copy.
        let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies::MESSAGES);
        let route_server = current_route.as_ref().filter(|(_, rid)| rid == id).map(|(s, _)| s);
        let copy = (!busy
            && !cold
            && route_server.is_some_and(|srv| crate::copies::copy_due(host, srv, id, msg_stamp, now)))
        .then(|| {
            if now {
                rune::marks::mark("state.copy.encode");
                let bytes = crate::copies::encode(&t.messages);
                rune::marks::mark("state.copy.encoded");
                CopyWork::Sync(bytes)
            } else {
                CopyWork::Async(crate::copies::encode_slice(&t.messages).to_vec())
            }
        });
        // The place is read as the messages change and as the window hides, closes or quits; as
        // it moves, `preview_place` keeps up.
        let kept = host.restore().previews.get(id);
        let turn = if now || kept.is_none_or(|k| k.stamp != msg_stamp) {
            place_turn(host, id, &t.messages)
        } else {
            kept.and_then(|k| k.turn)
        };
        let matches_kept = kept.is_some_and(|k| k.matches(msg_stamp, turn));
        if matches_kept {
            host.restore().previews.cancel_pending(id);
        }
        let pending = !now
            && !matches_kept
            && route_server.is_some_and(|srv| host.restore().previews.is_encoding(id, srv.as_str(), msg_stamp, turn));
        let needs_preview = !matches_kept && !pending;
        if !needs_preview && copy.is_none() {
            return;
        }
        (msg_stamp, turn, needs_preview, copy)
    };
    let RestoreRoute::Session { server, id } = host.route() else { return };
    if needs_preview {
        if now {
            write_preview_sync(host, server.as_str(), &id, msg_stamp, turn);
        } else {
            write_preview_async(host, server.as_str(), &id, msg_stamp, turn);
        }
    }
    match copy {
        Some(CopyWork::Sync(bytes)) => crate::copies::store_or_defer(host, &server, &id, msg_stamp, bytes, true),
        Some(CopyWork::Async(messages)) => crate::copies::queue_encode(host, server, id, msg_stamp, messages),
        None => {}
    }
}
