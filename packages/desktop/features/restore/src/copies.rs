//! Each session's transcript as it last settled on screen, kept in the app's database: a
//! discardable cache row per session (`rune.copy`), the [`KEEP`] most recently shown. A tab opened
//! without its transcript in memory asks for its copy; it arrives from the storage thread, decoded
//! there, a millisecond or two later, so a session read before stays readable while its server
//! can't be reached (a restart offline included), and one opened online paints before its page.
//! The server's page then merges into it as it would into a preview (`restore::preview`).
//!
//! Desktop keeps no copy: a tab whose session its server can't give shows the unavailable panel.
//! Written when the shown session settles (its stamp changed, nothing streaming), never per token;
//! only its last [`MESSAGES`] messages, at most [`BYTES`] uncompressed (`zstd -1` packed by
//! `opencode_kit::model::preview`). During the [`COPY_COOLDOWN_SECS`] per-session cooldown, the
//! already-encoded `v7` compressed bytes are buffered in memory and only the SQLite write is
//! deferred, so tab close (after transcript eviction), cross-server tab switches, window
//! hide/close, and app quit (even mid-stream) flush them immediately without reading live state.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::model::{Message, Transcript, preview};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{RestoreHost, RestoreRoute};
#[cfg(not(target_arch = "wasm32"))] use opencode_kit::model::preview::decode as decode_preview;
#[cfg(not(target_arch = "wasm32"))] use crate::preview::{payload_sig, stamp};
#[cfg(target_arch = "wasm32")] use crate::copies_bridge::{decode_preview, payload_sig, stamp};

/// How many sessions keep a copy (open tabs and the recently shown).
#[cfg(not(target_arch = "wasm32"))]
const KEEP: usize = 30;
#[cfg(target_arch = "wasm32")]
const KEEP: usize = 8;
/// How much of a session a copy keeps: what a reader scrolls back through offline.
pub(crate) const MESSAGES: usize = 200;
#[cfg(not(target_arch = "wasm32"))]
const BYTES: usize = 2 << 20;
#[cfg(target_arch = "wasm32")]
const BYTES: usize = 512 << 10;
/// Minimum interval between background `rune.copy` SQLite writes for the same session.
/// Urgent flushes (tab switch away, tab close, cross-server switch, hide/close, quit) bypass this.
const COPY_COOLDOWN_SECS: f64 = 120.0;
/// Sub-millisecond tolerance so early timer wakeups flush immediately instead of re-arming.
const COOLDOWN_EPS: f64 = 1e-3;
/// Upper bound on buffered sessions in [`Copies::deferred`] before flushing the oldest entry.
const MAX_DEFERRED_SESSIONS: usize = 8;
/// Upper bound on total compressed bytes buffered in [`Copies::deferred`] (`1 MiB` native / `512 KiB` wasm32).
#[cfg(not(target_arch = "wasm32"))]
const MAX_DEFERRED_BYTES: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
const MAX_DEFERRED_BYTES: usize = 512 << 10;
/// The copies, most recently written first (`[server, session]` pairs).
const INDEX: (&str, &str) = ("rune.copies", "index");
/// Replaceable keyed wake for deferred copy cooldowns and preview route settle (`"rst_cpy0"`).
pub(crate) const COPIES_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7273_745f_6370_7930);

type CopyKey = (ServerKey, String);
type PayloadSig = (usize, u64);
#[cfg(not(target_arch = "wasm32"))]
type ArrivedCopy = (ServerKey, String, Vec<Message>, Option<PayloadSig>);
#[cfg(target_arch = "wasm32")]
type ArrivedCopy = (ServerKey, String, Option<Vec<u8>>);
type EncodedCopy = (ServerKey, String, u64, Weak<()>, Vec<u8>, PayloadSig);

fn copy_key(host: &dyn RestoreHost, server: &ServerKey, id: &str) -> CopyKey {
    (host.normalize_peer_key(server), id.to_owned())
}

fn copy_map_bytes<V>(map: &HashMap<CopyKey, V>) -> usize {
    let base = map.capacity().saturating_mul(size_of::<CopyKey>() + size_of::<V>() + 1);
    map.keys().fold(base, |acc, (_, id)| acc.saturating_add(id.capacity()))
}

fn copy_set_bytes(set: &HashSet<CopyKey>) -> usize {
    let base = set.capacity().saturating_mul(size_of::<CopyKey>() + 1);
    set.iter().fold(base, |acc, (_, id)| acc.saturating_add(id.capacity()))
}

/// Pre-encoded `v7` compressed copy waiting out [`COPY_COOLDOWN_SECS`] before hitting SQLite.
struct DeferredCopy {
    stamp: u64,
    bytes: Vec<u8>,
    sig: PayloadSig,
    /// Monotonic `host.clock()` deadline; preserved across in-cooldown replacements so continuous
    /// rapid turns still flush every 120 s without starvation.
    until: f64,
}

/// Active background copy encode; dropping `token` invalidates the worker's `Weak<()>`.
struct PendingEncode {
    stamp: u64,
    token: Arc<()>,
}

/// Explicit per-`(server, session)` write-behind lifecycle (`Idle` entries are removed from
/// `Copies::slots` so the map stays empty at rest).
#[derive(Default)]
enum CopyState {
    #[default]
    Idle,
    Encoding(PendingEncode),
    Deferred(DeferredCopy),
    DeferredEncoding { deferred: DeferredCopy, pending: PendingEncode },
}

enum CopyEvent {
    Start(PendingEncode),
    Defer { stamp: u64, bytes: Vec<u8>, sig: PayloadSig, deadline: f64 },
    Clear,
    TakeDeferred,
}

impl CopyState {
    fn deferred(&self) -> Option<&DeferredCopy> {
        match self { Self::Deferred(d) | Self::DeferredEncoding { deferred: d, .. } => Some(d), _ => None }
    }
    fn pending(&self) -> Option<&PendingEncode> {
        match self { Self::Encoding(p) | Self::DeferredEncoding { pending: p, .. } => Some(p), _ => None }
    }
    fn has_deferred(&self) -> bool { self.deferred().is_some() }
    fn has_pending(&self) -> bool { self.pending().is_some() }
    fn has_stamp(&self, stamp: u64) -> bool {
        self.deferred().is_some_and(|d| d.stamp == stamp) || self.pending().is_some_and(|p| p.stamp == stamp)
    }
    fn matches_token(&self, token: &Arc<()>) -> bool {
        self.pending().is_some_and(|p| Arc::ptr_eq(&p.token, token))
    }
    fn rekey(self, canonical: &ServerKey) -> Self {
        let fix = |mut d: DeferredCopy| { d.sig = payload_sig(canonical.as_str(), &d.bytes); d };
        match self {
            Self::Idle | Self::Encoding(_) => self,
            Self::Deferred(d) => Self::Deferred(fix(d)),
            Self::DeferredEncoding { deferred, pending } => Self::DeferredEncoding { deferred: fix(deferred), pending },
        }
    }
}

fn step_copy(state: &mut CopyState, event: CopyEvent) -> Option<DeferredCopy> {
    match (std::mem::take(state), event) {
        (CopyState::Idle | CopyState::Encoding(_), CopyEvent::Start(pending)) => { *state = CopyState::Encoding(pending); None }
        (CopyState::Deferred(deferred) | CopyState::DeferredEncoding { deferred, .. }, CopyEvent::Start(pending)) => {
            *state = CopyState::DeferredEncoding { deferred, pending };
            None
        }
        (CopyState::Deferred(prev) | CopyState::DeferredEncoding { deferred: prev, .. }, CopyEvent::Defer { stamp, bytes, sig, deadline }) => {
            *state = CopyState::Deferred(DeferredCopy { stamp, bytes, sig, until: prev.until.min(deadline) });
            None
        }
        (CopyState::Idle | CopyState::Encoding(_), CopyEvent::Defer { stamp, bytes, sig, deadline }) => {
            *state = CopyState::Deferred(DeferredCopy { stamp, bytes, sig, until: deadline });
            None
        }
        (_, CopyEvent::Clear) => None,
        (CopyState::Deferred(d), CopyEvent::TakeDeferred) => Some(d),
        (CopyState::DeferredEncoding { deferred, pending }, CopyEvent::TakeDeferred) => { *state = CopyState::Encoding(pending); Some(deferred) }
        (other, CopyEvent::TakeDeferred) => { *state = other; None }
    }
}

#[derive(Default)]
pub struct Copies {
    /// What each `(server, session)`'s copy was last written to (or read from) storage from.
    written: HashMap<CopyKey, u64>,
    /// `(len, hash)` of the last v7 payload persisted to or read from storage per `(server,
    /// session)`, used to skip rewriting byte-identical copies. Never updated for deferred-only
    /// buffered payloads.
    written_sig: HashMap<CopyKey, PayloadSig>,
    /// Monotonic `host.clock()` timestamp when each `(server, session)`'s copy was last written.
    last_write: HashMap<CopyKey, f64>,
    /// Active per-`(server, session_id)` encode and cooldown-deferred buffer state (empty at rest).
    slots: HashMap<CopyKey, CopyState>,
    /// Previously shown `(server, session_id)` route (`RefCell` so route tracking avoids
    /// bumping the `RESTORE` slot), used to flush buffered copies on tab/server switches.
    last_shown: RefCell<Option<CopyKey>>,
    /// Transiently visited sessions whose live transcript settled while rapid tab switching was
    /// debouncing, drained for copy encoding once the route settles or on urgent close/quit.
    dirty_departed: RefCell<VecDeque<CopyKey>>,
    /// Last cooldown/preview wake timestamp armed via `tx.wake_at_key`.
    pub(crate) armed_wake: Cell<Option<f64>>,
    /// Reads the storage thread answered: the server, the session, its decoded messages (none
    /// when it had no copy), and the raw v7 payload signature, for the window's next poll.
    arrived: Arc<Mutex<Vec<ArrivedCopy>>>,
    /// Lock-free flag set after pushing into `arrived`.
    has_arrived: Arc<AtomicBool>,
    /// Copies finished encoding on a background worker, waiting to be stored or buffered.
    encoded: Arc<Mutex<Vec<EncodedCopy>>>,
    /// Lock-free flag set after pushing into `encoded`.
    has_encoded: Arc<AtomicBool>,
    /// `(server, session)` pairs asked for: answered or not, each is asked once a run (one with no
    /// copy gets one only by being shown, which fills its transcript anyway).
    asked: HashSet<CopyKey>,
    /// `(server, session)` pairs with an outstanding storage-thread copy read, protected from
    /// `asked` pruning until `poll_copies` drains the response.
    in_flight_reads: RefCell<HashSet<CopyKey>>,
}

impl Copies {
    fn step_slot(&mut self, key: CopyKey, event: CopyEvent) -> Option<DeferredCopy> {
        if self.slots.is_empty() && matches!(event, CopyEvent::Clear | CopyEvent::TakeDeferred) { return None; }
        let mut state = self.slots.remove(&key).unwrap_or_default();
        let taken = step_copy(&mut state, event);
        if !matches!(state, CopyState::Idle) { self.slots.insert(key, state); }
        taken
    }

    pub(crate) fn has_pending(&self) -> bool { self.slots.values().any(CopyState::has_pending) }
    pub(crate) fn has_deferred(&self) -> bool { self.slots.values().any(CopyState::has_deferred) }

    /// Untracked pre-check whether any deferred copy is off-route, expired, or due under
    /// `force_all`, or an empty `slots` map still retains bucket capacity.
    pub(crate) fn has_trimmable_deferred(
        &self,
        current_route: Option<(&ServerKey, &str)>,
        clock: f64,
        force_all: bool,
        same_server: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        if self.slots.is_empty() { return self.slots.capacity() > 0; }
        self.slots.iter().any(|((srv, id), st)| {
            let Some(d) = st.deferred() else { return false };
            if force_all { return true; }
            let is_active = current_route.is_some_and(|(s, i)| same_server(s, srv) && i == id.as_str());
            let expired = !d.until.is_finite() || !clock.is_finite() || clock + COOLDOWN_EPS >= d.until;
            !is_active || expired
        })
    }

    /// Approximate heap bytes retained by [`Copies`] (primarily deferred pre-encoded buffers and
    /// small per-session tracking maps; shared `ServerKey` `Arc<str>` payloads are excluded).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = copy_map_bytes(&self.slots)
            .saturating_add(self.slots.values().filter_map(CopyState::deferred).fold(0usize, |acc, d| acc.saturating_add(d.bytes.capacity())))
            .saturating_add(copy_map_bytes(&self.written))
            .saturating_add(copy_map_bytes(&self.written_sig))
            .saturating_add(copy_map_bytes(&self.last_write))
            .saturating_add(copy_set_bytes(&self.asked));
        if let Ok(reading) = self.in_flight_reads.try_borrow() {
            total = total.saturating_add(copy_set_bytes(&reading));
        }
        if let Ok(departed) = self.dirty_departed.try_borrow() {
            total = total.saturating_add(departed.capacity().saturating_mul(size_of::<CopyKey>()));
            for (_, id) in departed.iter() { total = total.saturating_add(id.capacity()); }
        }
        total
    }

    pub(crate) fn pending_iter(&self) -> impl Iterator<Item = (&str, &ServerKey)> {
        self.slots.iter().filter(|(_, st)| st.has_pending()).map(|((srv, id), _)| (id.as_str(), srv))
    }

    pub(crate) fn deferred_stamp(&self, host: &dyn RestoreHost, server: &ServerKey, id: &str) -> Option<u64> {
        if self.slots.is_empty() { return None; }
        let key = copy_key(host, server, id);
        if let Some(st) = self.slots.get(&key) { return st.deferred().map(|d| d.stamp); }
        if self.written.contains_key(&key) { return None; }
        self.slots.iter()
            .find(|((s, i), _)| i.as_str() == id && s != &key.0 && (host.same_peer_key(s, &key.0) || host.normalize_peer_key(s) == key.0))
            .and_then(|(_, st)| st.deferred().map(|d| d.stamp))
    }

    pub(crate) fn note_dirty_departed(&self, host: &dyn RestoreHost, server: ServerKey, id: String) {
        let server = host.normalize_peer_key(&server);
        let mut list = self.dirty_departed.borrow_mut();
        if list.iter().any(|(s, i)| *s == server && *i == id) {
            return;
        }
        if list.len() >= MAX_DEFERRED_SESSIONS {
            list.pop_front();
        }
        list.push_back((server, id));
    }

    pub(crate) fn take_dirty_departed(&self) -> Vec<(ServerKey, String)> {
        let mut list = self.dirty_departed.borrow_mut();
        if list.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut *list).into()
    }
}

fn key(server: &str, session: &str) -> String {
    format!("rune.copy\n{server}\n{session}")
}

/// A copy's bytes: the last [`MESSAGES`] messages, fewer while they're over [`BYTES`].
pub fn encode(messages: &[Message]) -> Vec<u8> {
    // Keep the byte budget while encoding, as the boot preview does. Serializing all 200
    // messages and retrying progressively shorter suffixes made the first visit to each
    // heavy tab do several full copies on the UI thread.
    // On `wasm32`, emit uncompressed `v7` `CODEC_RAW` bytes directly when `<= BYTES` so
    // background JSPI fibers avoid `flate2` deflate stalls on the single main thread, falling back
    // to compression (or an empty `v7` marker if still oversized) when a single final message
    // exceeds `BYTES` (existing `CODEC_DEFLATE` rows still decode transparently).
    let slice = &messages[messages.len().saturating_sub(MESSAGES)..];
    #[cfg(target_arch = "wasm32")] { crate::copies_bridge::encode_copy_bytes(slice, BYTES) }
    #[cfg(not(target_arch = "wasm32"))]
    {
        preview::encode_suffix_within(slice, BYTES)
    }
}

fn decode_copy(server: &ServerKey, bytes: Option<Vec<u8>>) -> (Vec<Message>, Option<PayloadSig>) {
    let Some(b) = bytes else { return (Vec::new(), None) };
    // Only seed `written_sig` for current-version rows so legacy v2..=v6
    // copies upgrade to compressed v7 on their first settled rewrite.
    let sig = (b.first() == Some(&preview::VERSION)).then(|| payload_sig(server.as_str(), &b));
    (decode_preview(&b).unwrap_or_default(), sig)
}

/// The tab of `id` on `server` opens without its transcript in memory: its copy is asked for.
pub fn ask_copy(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if !host.persists() || host.has_transcript(id) {
        return;
    }
    let entry = copy_key(host, server, id);
    if host.restore().copies.asked.contains(&entry) {
        return;
    }
    let (arrived, has_arrived, should_prune) = {
        let copies = &mut host.restore_mut().copies;
        if !copies.asked.insert(entry.clone()) {
            return;
        }
        copies.in_flight_reads.get_mut().insert(entry.clone());
        (copies.arrived.clone(), copies.has_arrived.clone(), copies.asked.len() > 64)
    };
    if should_prune {
        prune_maps(host, &entry.0, id);
    }
    let wake = host.waker();
    let (server, id) = entry;
    host.with_storage(Box::new(move |s| {
        s.caches().get_range(
            &key(server.as_str(), &id),
            i64::from(preview::MIN_VERSION)..=i64::from(preview::VERSION),
            Box::new(move |bytes| {
                #[cfg(not(target_arch = "wasm32"))]
                let item = { let (m, sig) = decode_copy(&server, bytes); (server, id, m, sig) };
                // On `wasm32`, the IndexedDB callback already runs on the UI thread; defer
                // decoding to `poll_copies` so stale copies arriving after the server are skipped.
                #[cfg(target_arch = "wasm32")]
                let item = (server, id, bytes);
                arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(item);
                has_arrived.store(true, Ordering::Release);
                if let Some(w) = wake { w(); }
            }),
        );
    }));
}

/// Arms at most one future wake for the earliest buffered cooldown deadline (`until > now`).
/// Keeps idle wakeup count at zero once all deferred copies have flushed.
fn arm_cooldown_wake(host: &dyn RestoreHost, tx: &mut Tx) {
    let r = host.restore();
    let copies = &r.copies;
    let preview_due = r.preview_debounce.get().due();
    if !copies.has_deferred() && preview_due.is_none() {
        if copies.armed_wake.replace(None).is_some() {
            tx.cancel_wake(COPIES_WAKE_KEY);
        }
        return;
    }
    let now = host.clock();
    let next = copies
        .slots
        .values()
        .filter_map(|st| st.deferred().map(|d| d.until))
        .chain(preview_due)
        .filter(|&until| until.is_finite() && until > now + 1e-9)
        .reduce(f64::min);
    let Some(at) = next else {
        if copies.armed_wake.replace(None).is_some() {
            tx.cancel_wake(COPIES_WAKE_KEY);
        }
        return;
    };
    if let Some(prev) = copies.armed_wake.get()
        && prev > now + COOLDOWN_EPS
        && (prev - at).abs() <= 1e-9
    {
        return;
    }
    copies.armed_wake.set(Some(at));
    tx.wake_at_key(COPIES_WAKE_KEY, at);
}

/// The shown session without its transcript asks for its copy; copies that arrived go into
/// transcripts nothing filled meanwhile, and an opening tab waiting on its page lands on its
/// copy. True when the screen changed.
pub fn poll_copies(host: &mut dyn RestoreHost, tx: &mut Tx) -> bool {
    flush_encoded(host, false);
    arm_cooldown_wake(host, tx);
    if let Some(id) = host.active_session_id()
        && !host.has_transcript(id)
        && let RestoreRoute::Session { server, id } = host.route()
        && host.same_peer_key(&server, &host.active_server())
    {
        ask_copy(host, &server, &id);
    }
    let has_arrived = &host.restore().copies.has_arrived;
    if !has_arrived.load(Ordering::Acquire) || !has_arrived.swap(false, Ordering::AcqRel) {
        return false;
    }
    let arrived = std::mem::take(
        &mut *host.restore().copies.arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut changed = false;
    for item in arrived {
        #[cfg(not(target_arch = "wasm32"))]
        let (server, id, messages, sig) = item;
        #[cfg(target_arch = "wasm32")]
        let (server, id, raw) = item;
        let entry = copy_key(host, &server, &id);
        {
            let mut reading = host.restore().copies.in_flight_reads.borrow_mut();
            reading.remove(&entry);
            if entry.0 != server {
                reading.remove(&(server.clone(), id.clone()));
            }
        }
        if !host.same_peer_key(&server, &host.active_server()) || host.has_transcript(&id) {
            continue;
        }
        #[cfg(target_arch = "wasm32")]
        let (messages, sig) = decode_copy(&server, raw);
        if messages.is_empty() {
            continue;
        }
        rune::marks::mark("state.copy");
        host.insert_transcript(id.clone(), Transcript::new(id.clone(), messages));
        let stamp = host
            .transcript(&id)
            .map(|t| stamp(&t.messages, host.transcript_version(&id)))
            .unwrap_or_default();
        let copies = &mut host.restore_mut().copies;
        if entry.0 == server && let Some(sig) = sig {
            copies.written_sig.insert(entry.clone(), sig);
        }
        copies.written.insert(entry, stamp);
        host.on_copy_received(&id);
        host.settle_timeline_jump(tx);
        changed = true;
    }
    changed
}

/// Updates the last-shown `(server, session)` route and returns the previous one when the window
/// just switched away from a session (tab switch, tab close, cross-server switch, or Home/Draft).
/// Uses `RefCell` so route tracking never bumps the `RESTORE` tracked slot.
pub(crate) fn track_shown(
    host: &dyn RestoreHost,
    current: Option<&(ServerKey, String)>,
) -> Option<(ServerKey, String)> {
    let norm = current.map(|(s, i)| (host.normalize_peer_key(s), i.as_str()));
    let mut slot = host.restore().copies.last_shown.borrow_mut();
    if slot.as_ref().map(|(s, i)| (s, i.as_str())) == norm.as_ref().map(|(s, i)| (s, *i)) {
        return None;
    }
    std::mem::replace(&mut *slot, norm.map(|(s, i)| (s, i.to_owned())))
}

/// Whether session `id` on `server` needs encoding for `stamp`.
///
/// When `sync` is false, already-persisted (`written`), already-buffered (`deferred`), and
/// in-flight (`pending`) encodes of the same `stamp` suppress duplicate worker spawns. When `sync`
/// is true (window hide/close/quit), unlanded background encodes flush synchronously unless
/// already written to storage.
pub(crate) fn copy_due(host: &dyn RestoreHost, server: &ServerKey, id: &str, stamp: u64, sync: bool) -> bool {
    let entry = copy_key(host, server, id);
    let copies = &host.restore().copies;
    if copies.written.get(&entry) == Some(&stamp) {
        return false;
    }
    if !sync && copies.slots.get(&entry).is_some_and(|st| st.has_stamp(stamp)) {
        return false;
    }
    true
}

/// Returns the suffix slice of `messages` that [`encode`] serializes.
pub(crate) fn encode_slice(messages: &[Message]) -> &[Message] {
    &messages[messages.len().saturating_sub(MESSAGES)..]
}

/// Re-keys any `wasm32` alias slots onto their canonical key (recomputing deferred `sig`). If
/// the canonical key already owns an active slot or a `written` entry, drops the alias slot (which
/// invalidates any in-flight `Weak<()>` token) so stale alias work cannot overwrite canonical work.
fn consolidate_aliases(host: &mut dyn RestoreHost, only_id: Option<&str>) {
    let moves: Vec<(CopyKey, CopyKey)> = {
        let slots = &host.restore().copies.slots;
        if slots.is_empty() { return; }
        slots.keys()
            .filter(|(_, i)| only_id.is_none_or(|id| i.as_str() == id))
            .filter_map(|k| {
                let norm = host.normalize_peer_key(&k.0);
                (norm != k.0).then(|| (k.clone(), (norm, k.1.clone())))
            })
            .collect()
    };
    if moves.is_empty() { return; }
    let r = host.restore_mut();
    let mut dropped = false;
    for (raw, canonical) in moves {
        let Some(state) = r.copies.slots.remove(&raw) else { continue };
        if r.copies.slots.contains_key(&canonical) || r.copies.written.contains_key(&canonical) {
            dropped = true;
        } else {
            let rekeyed = state.rekey(&canonical.0);
            r.copies.slots.insert(canonical, rekeyed);
        }
    }
    if dropped { r.preview_poll_stamp.set(None); }
}

/// Encodes `messages` and its payload signature on a background worker thread, queuing them for
/// [`flush_encoded`].
pub(crate) fn queue_encode(host: &mut dyn RestoreHost, server: ServerKey, id: String, stamp: u64, messages: Arc<[Message]>) {
    consolidate_aliases(host, Some(&id));
    let server = host.normalize_peer_key(&server);
    let wake = host.waker();
    let token = Arc::new(());
    let weak = Arc::downgrade(&token);
    let (encoded, has_encoded) = {
        let copies = &mut host.restore_mut().copies;
        copies.step_slot((server.clone(), id.clone()), CopyEvent::Start(PendingEncode { stamp, token }));
        (copies.encoded.clone(), copies.has_encoded.clone())
    };
    host.run_background(Box::new(move || {
        rune::marks::mark("state.copy.encode");
        let bytes = encode(&messages);
        let sig = payload_sig(server.as_str(), &bytes);
        rune::marks::mark("state.copy.encoded");
        encoded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((server, id, stamp, weak, bytes, sig));
        has_encoded.store(true, Ordering::Release);
        if let Some(w) = wake { w(); }
    }));
}

/// Drains finished background-encoded copies whose token still owns the canonical slot, either
/// writing immediately (`force`, off-route, first write, or expired cooldown) or deferring.
pub(crate) fn flush_encoded(host: &mut dyn RestoreHost, force: bool) {
    let has_encoded = &host.restore().copies.has_encoded;
    if !has_encoded.load(Ordering::Acquire) || !has_encoded.swap(false, Ordering::AcqRel) { return; }
    let ready = std::mem::take(
        &mut *host.restore().copies.encoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for (server, id, stamp, weak, bytes, sig) in ready {
        let Some(tok) = weak.upgrade() else { continue };
        consolidate_aliases(host, Some(&id));
        let entry = copy_key(host, &server, &id);
        if host.restore().copies.slots.get(&entry).is_some_and(|st| st.matches_token(&tok)) {
            let sig = (entry.0 == server).then_some(sig);
            store_or_defer_with_sig(host, &entry.0, &id, stamp, bytes, sig, force);
        }
    }
}

/// Flushes a single session's buffered `v7` copy straight to SQLite (no live transcript needed).
pub(crate) fn flush_deferred_session(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if host.restore().copies.slots.is_empty() { return; }
    consolidate_aliases(host, Some(id));
    let entry_key = copy_key(host, server, id);
    if !host.restore().copies.slots.get(&entry_key).is_some_and(CopyState::has_deferred) { return; }
    if let Some(entry) = host.restore_mut().copies.step_slot(entry_key.clone(), CopyEvent::TakeDeferred) {
        let clock = host.clock();
        write_to_storage(host, &entry_key.0, id, entry.stamp, entry.bytes, entry.sig, clock);
    }
}

/// Flushes buffered `v7` copies whose cooldown expired or that are no longer on screen — or, when
/// `force_all` is true (window hide/close/quit), every buffered copy except `skip` (when the
/// active session is about to synchronously encode a newer stamp on this same tick).
/// Zero heap allocation when nothing is ready to flush.
pub(crate) fn flush_due_deferred(
    host: &mut dyn RestoreHost,
    current_route: Option<&(ServerKey, String)>,
    force_all: bool,
    skip: Option<(&ServerKey, &str)>,
) {
    if host.restore().copies.slots.is_empty() {
        if host.restore().copies.slots.capacity() > 0 { host.restore_mut().copies.slots.shrink_to_fit(); }
        return;
    }
    consolidate_aliases(host, None);
    let clock = host.clock();
    let skip = skip.map(|(s, i)| (host.normalize_peer_key(s), i));
    let mut due: Vec<CopyKey> = Vec::new();
    for ((srv, id), st) in &host.restore().copies.slots {
        let Some(d) = st.deferred() else { continue };
        if skip.as_ref().is_some_and(|(s, i)| *i == id.as_str() && host.same_peer_key(s, srv)) { continue; }
        let is_active = current_route.is_some_and(|(s, i)| host.same_peer_key(s, srv) && i == id);
        let expired = !d.until.is_finite() || !clock.is_finite() || clock + COOLDOWN_EPS >= d.until;
        if force_all || !is_active || expired { due.push((srv.clone(), id.clone())); }
    }
    for k in due {
        let (srv, id) = (k.0.clone(), k.1.clone());
        if let Some(entry) = host.restore_mut().copies.step_slot(k, CopyEvent::TakeDeferred) {
            write_to_storage(host, &srv, &id, entry.stamp, entry.bytes, entry.sig, clock);
        }
    }
    if host.restore().copies.slots.is_empty() && host.restore().copies.slots.capacity() > 0 {
        host.restore_mut().copies.slots.shrink_to_fit();
    }
}

/// Stores session `id`'s encoded `v7` copy to SQLite immediately when `force` is true, the session
/// is no longer shown (e.g. tab closed or switched mid-encode), it has not been written yet, or
/// its [`COPY_COOLDOWN_SECS`] cooldown has elapsed. Otherwise buffers the compressed bytes in
/// `slots`, preserving the existing cooldown deadline and enforcing memory caps.
pub(crate) fn store_or_defer(host: &mut dyn RestoreHost, server: &ServerKey, id: &str, stamp: u64, bytes: Vec<u8>, force: bool) {
    store_or_defer_with_sig(host, server, id, stamp, bytes, None, force);
}

fn store_or_defer_with_sig(host: &mut dyn RestoreHost, server: &ServerKey, id: &str, stamp: u64, bytes: Vec<u8>, sig: Option<PayloadSig>, force: bool) {
    consolidate_aliases(host, Some(id));
    let entry = copy_key(host, server, id);
    let norm = entry.0.clone();
    let sig = sig.filter(|_| *server == norm).unwrap_or_else(|| payload_sig(norm.as_str(), &bytes));
    let clock = host.clock();
    let is_shown = host
        .restore()
        .copies
        .last_shown
        .borrow()
        .as_ref()
        .is_some_and(|(s, i)| host.same_peer_key(s, &norm) && i.as_str() == id);
    let cooldown_deadline = if !force && is_shown && clock.is_finite() {
        host.restore().copies.last_write.get(&entry).and_then(|&last| {
            let elapsed = clock - last;
            (elapsed.is_finite() && elapsed >= 0.0 && elapsed + COOLDOWN_EPS < COPY_COOLDOWN_SECS)
                .then_some(last + COPY_COOLDOWN_SECS)
        })
    } else {
        None
    };

    if host.restore().copies.written_sig.get(&entry) == Some(&sig) {
        let copies = &mut host.restore_mut().copies;
        copies.step_slot(entry.clone(), CopyEvent::Clear);
        copies.written.insert(entry, stamp);
        prune_maps(host, &norm, id);
        // Intentionally skip bumping `rune.copies/index` on byte-identical payloads to avoid an
        // extra 16 KiB SQLite page write on unchanged revisits (matching the `written` fast path).
        return;
    }

    if let Some(deadline) = cooldown_deadline {
        host.restore_mut().copies.step_slot(entry, CopyEvent::Defer { stamp, bytes, sig, deadline });
        enforce_deferred_budget(host, &norm, id);
        return;
    }

    host.restore_mut().copies.step_slot(entry, CopyEvent::Clear);
    write_to_storage(host, &norm, id, stamp, bytes, sig, clock);
}

fn enforce_deferred_budget(host: &mut dyn RestoreHost, prefer_server: &ServerKey, prefer_id: &str) {
    let prefer_server = host.normalize_peer_key(prefer_server);
    consolidate_aliases(host, None);
    loop {
        let evict_key = {
            let slots = &host.restore().copies.slots;
            let (mut count, mut total_bytes) = (0usize, 0usize);
            for d in slots.values().filter_map(CopyState::deferred) {
                count += 1;
                total_bytes += d.bytes.len();
            }
            if count <= MAX_DEFERRED_SESSIONS && total_bytes <= MAX_DEFERRED_BYTES { break; }
            // Never evict the active `(prefer_server, prefer_id)` session: a single >1 MiB active
            // session keeps its 120 s cooldown instead of rewriting to SQLite on every settle.
            slots.iter()
                .filter_map(|(k, st)| st.deferred().map(|d| (k, d)))
                .filter(|((srv, id), _)| id.as_str() != prefer_id || !host.same_peer_key(srv, &prefer_server))
                .min_by(|(_, a), (_, b)| a.until.total_cmp(&b.until))
                .map(|(k, _)| k.clone())
        };
        let Some(k) = evict_key else { break };
        let (srv, id) = (k.0.clone(), k.1.clone());
        if let Some(entry) = host.restore_mut().copies.step_slot(k, CopyEvent::TakeDeferred) {
            let clock = host.clock();
            write_to_storage(host, &srv, &id, entry.stamp, entry.bytes, entry.sig, clock);
        }
    }
}

fn prune_maps(host: &mut dyn RestoreHost, keep_server: &ServerKey, keep_id: &str) {
    let copies = &host.restore().copies;
    if copies.written.len() <= 64 && copies.asked.len() <= 64 {
        return;
    }
    let routed = match host.route() {
        RestoreRoute::Session { server, id } => Some((server, id)),
        _ => None,
    };
    let tabs: Vec<CopyKey> = host
        .tabs()
        .into_iter()
        .filter(|t| !t.is_draft)
        .map(|t| (t.server, t.id))
        .collect();
    let keep_keys: HashSet<CopyKey> = {
        let c = &host.restore().copies;
        let is_live = |k: &CopyKey| {
            (k.1.as_str() == keep_id && host.same_peer_key(&k.0, keep_server))
                || routed.as_ref().is_some_and(|(s, i)| *i == k.1 && host.same_peer_key(&k.0, s))
                || tabs.iter().any(|(s, i)| *i == k.1 && host.same_peer_key(&k.0, s))
        };
        c.written
            .keys()
            .chain(c.written_sig.keys())
            .chain(c.last_write.keys())
            .chain(c.asked.iter())
            .filter(|k| is_live(*k))
            .cloned()
            .collect()
    };
    let Copies { written, written_sig, last_write, slots, asked, in_flight_reads, .. } =
        &mut host.restore_mut().copies;
    let reading = in_flight_reads.get_mut();
    let keep = |k: &CopyKey| keep_keys.contains(k) || slots.contains_key(k) || reading.contains(k);
    written.retain(|k, _| keep(k));
    written_sig.retain(|k, _| keep(k));
    last_write.retain(|k, _| keep(k));
    asked.retain(keep);
    crate::state::shrink_map_2x(written);
    crate::state::shrink_map_2x(written_sig);
    crate::state::shrink_map_2x(last_write);
    crate::state::shrink_set_2x(asked);
    crate::state::shrink_set_2x(reading);
}

/// Persists `bytes` (already encoded as `v7`) to `cache` and updates `rune.copies/index` unless
/// `(server, id)` is already at position 0 with no duplicates and within [`KEEP`].
fn write_to_storage(
    host: &mut dyn RestoreHost,
    server: &ServerKey,
    id: &str,
    stamp: u64,
    bytes: Vec<u8>,
    sig: PayloadSig,
    clock: f64,
) {
    let entry = copy_key(host, server, id);
    let sig = if *server == entry.0 { sig } else { payload_sig(entry.0.as_str(), &bytes) };
    let server = entry.0.clone();
    let unchanged = {
        let copies = &mut host.restore_mut().copies;
        let same = copies.written_sig.get(&entry) == Some(&sig);
        if !same {
            copies.written_sig.insert(entry.clone(), sig);
            if clock.is_finite() {
                copies.last_write.insert(entry.clone(), clock);
            }
        }
        copies.written.insert(entry, stamp);
        same
    };
    prune_maps(host, &server, id);
    if unchanged {
        // See comment in `store_or_defer`: skip LRU index bump to avoid an extra SQLite write.
        return;
    }
    let (server, id) = (server.as_str().to_owned(), id.to_owned());
    let data: Arc<[u8]> = bytes.into();
    // The index's namespace is read lazily: it's updated on the storage thread once it's in.
    host.with_storage(Box::new(move |s| {
        s.caches().put(&key(&server, &id), i64::from(preview::VERSION), data);
        let store = s.clone();
        s.state().load(
            &[INDEX.0],
            Some(Box::new(move || {
                let mut index: VecDeque<(String, String)> = store.state().json(INDEX.0, INDEX.1).unwrap_or_default();
                if index.front().is_some_and(|(s, i)| *s == server && *i == id)
                    && index.len() <= KEEP
                    && !index.iter().skip(1).any(|(s, i)| *s == server && *i == id)
                {
                    return;
                }
                index.retain(|(s, i)| !(*s == server && *i == id));
                index.push_front((server, id));
                let evicted = index.split_off(index.len().min(KEEP));
                store.state().set_json(INDEX.0, INDEX.1, &index);
                for (s, i) in evicted {
                    store.caches().discard(&key(&s, &i));
                }
            })),
        );
    }));
}
