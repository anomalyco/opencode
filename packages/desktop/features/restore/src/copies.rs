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
use std::sync::{Arc, Mutex};

use opencode_kit::model::{Message, Transcript, preview};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{RestoreHost, RestoreRoute};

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
/// Replaceable keyed wake for deferred copy cooldowns and preview route settle (`"rst_copy"`).
const COPIES_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7273_745f_636f_7079);

type PayloadSig = (usize, u64);
type ArrivedCopy = (String, String, Vec<Message>, Option<PayloadSig>);
type EncodedCopy = (ServerKey, String, u64, Vec<u8>);

/// Pre-encoded `v7` compressed copy waiting out [`COPY_COOLDOWN_SECS`] before hitting SQLite.
struct DeferredCopy {
    server: ServerKey,
    stamp: u64,
    bytes: Vec<u8>,
    sig: PayloadSig,
    /// Monotonic `host.clock()` deadline; preserved across in-cooldown replacements so continuous
    /// rapid turns still flush every 120 s without starvation.
    until: f64,
}

#[derive(Default)]
pub struct Copies {
    /// What each session's copy was last written to storage (or read from storage) from.
    written: HashMap<String, u64>,
    /// `(len, hash)` of the last v7 payload persisted to or read from storage per session (scoped
    /// by `server`), used to skip rewriting byte-identical copies. Never updated for deferred-only
    /// buffered payloads.
    written_sig: HashMap<String, PayloadSig>,
    /// Monotonic `host.clock()` timestamp when each session's copy was last written to storage.
    last_write: HashMap<String, f64>,
    /// Pre-encoded `v7` payloads held back from SQLite by [`COPY_COOLDOWN_SECS`], keyed by session
    /// ID. Flushing requires no live transcript lookup.
    deferred: HashMap<String, DeferredCopy>,
    /// Previously shown `(server, session_id)` route (`RefCell` so route tracking avoids
    /// bumping the `RESTORE` slot), used to flush buffered copies on tab/server switches.
    last_shown: RefCell<Option<(ServerKey, String)>>,
    /// Transiently visited sessions whose live transcript settled while rapid tab switching was
    /// debouncing, drained for copy encoding once the route settles or on urgent close/quit.
    dirty_departed: RefCell<VecDeque<(ServerKey, String)>>,
    /// Last cooldown/preview wake timestamp armed via `tx.wake_at_key`.
    armed_wake: Cell<Option<f64>>,
    /// Newest `(server, stamp)` queued for background encoding per session (prevents duplicate
    /// spawns, drops stale worker output superseded by a newer stamp or sync write, and lets
    /// synchronous close/quit flush unlanded non-active workers).
    pending: HashMap<String, (ServerKey, u64)>,
    /// Reads the storage thread answered: the server, the session, its decoded messages (none
    /// when it had no copy), and the raw v7 payload signature, for the window's next poll.
    arrived: Arc<Mutex<Vec<ArrivedCopy>>>,
    /// Lock-free flag set after pushing into `arrived`.
    has_arrived: Arc<AtomicBool>,
    /// Copies finished encoding on a background worker, waiting to be stored or buffered.
    encoded: Arc<Mutex<Vec<EncodedCopy>>>,
    /// Lock-free flag set after pushing into `encoded`.
    has_encoded: Arc<AtomicBool>,
    /// Sessions asked for: answered or not, each is asked once a run (one with no copy gets one
    /// only by being shown, which fills its transcript anyway).
    asked: HashSet<String>,
    /// Sessions with an outstanding storage-thread copy read, protected from `asked` pruning
    /// until `poll_copies` drains the response.
    in_flight_reads: RefCell<HashSet<String>>,
}

impl Copies {
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn has_deferred(&self) -> bool {
        !self.deferred.is_empty()
    }

    /// Untracked pre-check whether any deferred copy is off-route, expired, or due under
    /// `force_all`, or an empty `deferred` map still retains bucket capacity.
    pub(crate) fn has_trimmable_deferred(
        &self,
        current_route: Option<(&ServerKey, &str)>,
        clock: f64,
        force_all: bool,
    ) -> bool {
        if self.deferred.is_empty() {
            return self.deferred.capacity() > 0;
        }
        self.deferred.iter().any(|(id, d)| {
            if force_all {
                return true;
            }
            let is_active = current_route.is_some_and(|(s, i)| *s == d.server && i == id.as_str());
            let expired = !d.until.is_finite() || !clock.is_finite() || clock + COOLDOWN_EPS >= d.until;
            !is_active || expired
        })
    }

    /// Approximate heap bytes retained by [`Copies`] (primarily `deferred` pre-encoded buffers and
    /// small per-session tracking maps).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .deferred
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<DeferredCopy>() + 1)
            .saturating_add(
                self.written
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<u64>() + 1),
            )
            .saturating_add(
                self.written_sig
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<PayloadSig>() + 1),
            )
            .saturating_add(
                self.last_write
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<f64>() + 1),
            )
            .saturating_add(
                self.pending
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<(ServerKey, u64)>() + 1),
            )
            .saturating_add(self.asked.capacity().saturating_mul(size_of::<String>() + 1));
        for (k, d) in &self.deferred {
            total = total.saturating_add(k.capacity()).saturating_add(d.bytes.capacity());
        }
        for k in self.written.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in self.written_sig.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in self.last_write.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in self.pending.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in &self.asked {
            total = total.saturating_add(k.capacity());
        }
        if let Ok(reading) = self.in_flight_reads.try_borrow() {
            total = total.saturating_add(reading.capacity().saturating_mul(size_of::<String>() + 1));
            for id in reading.iter() {
                total = total.saturating_add(id.capacity());
            }
        }
        let departed = self.dirty_departed.try_borrow();
        if let Ok(departed) = departed {
            total = total.saturating_add(departed.capacity().saturating_mul(size_of::<(ServerKey, String)>()));
            for (_, id) in departed.iter() {
                total = total.saturating_add(id.capacity());
            }
        }
        total
    }

    pub(crate) fn pending_iter(&self) -> impl Iterator<Item = (&str, &ServerKey)> {
        self.pending.iter().map(|(id, (srv, _))| (id.as_str(), srv))
    }

    pub(crate) fn deferred_stamp(&self, server: &ServerKey, id: &str) -> Option<u64> {
        self.deferred.get(id).filter(|d| d.server == *server).map(|d| d.stamp)
    }

    pub(crate) fn note_dirty_departed(&self, server: ServerKey, id: String) {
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
    #[cfg(target_arch = "wasm32")]
    {
        preview::encode_suffix_raw_within(slice, BYTES).finish_raw_or_compress_within(BYTES)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        preview::encode_suffix_within(slice, BYTES)
    }
}

/// The tab of `id` on `server` opens without its transcript in memory: its copy is asked for.
pub fn ask_copy(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if !host.persists() || host.has_transcript(id) || host.restore().copies.asked.contains(id) {
        return;
    }
    let (arrived, has_arrived, should_prune) = {
        let copies = &mut host.restore_mut().copies;
        if !copies.asked.insert(id.to_owned()) {
            return;
        }
        copies.in_flight_reads.get_mut().insert(id.to_owned());
        (copies.arrived.clone(), copies.has_arrived.clone(), copies.asked.len() > 64)
    };
    if should_prune {
        prune_maps(host, id);
    }
    let wake = host.waker();
    let (server, id) = (server.as_str().to_owned(), id.to_owned());
    host.with_storage(Box::new(move |s| {
        s.caches().get_range(
            &key(&server, &id),
            i64::from(preview::MIN_VERSION)..=i64::from(preview::VERSION),
            Box::new(move |bytes| {
                let (messages, sig) = match bytes {
                    Some(b) => {
                        // Only seed `written_sig` for current-version rows so legacy v2..=v6
                        // copies upgrade to compressed v7 on their first settled rewrite.
                        let sig = (b.first() == Some(&preview::VERSION))
                            .then(|| crate::preview::payload_sig(&server, &b));
                        let msgs = preview::decode(&b).unwrap_or_default();
                        (msgs, sig)
                    }
                    None => (Vec::new(), None),
                };
                arrived
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((server, id, messages, sig));
                has_arrived.store(true, Ordering::Release);
                if let Some(w) = wake {
                    w();
                }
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
        .deferred
        .values()
        .map(|d| d.until)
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
        && server == host.active_server()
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
    for (server, id, messages, sig) in arrived {
        host.restore().copies.in_flight_reads.borrow_mut().remove(&id);
        if messages.is_empty() || host.active_server().as_str() != server || host.has_transcript(&id) {
            continue;
        }
        rune::marks::mark("state.copy");
        host.insert_transcript(id.clone(), Transcript::new(id.clone(), messages));
        let stamp = host
            .transcript(&id)
            .map(|t| crate::preview::stamp(&t.messages, host.transcript_version(&id)))
            .unwrap_or_default();
        let copies = &mut host.restore_mut().copies;
        copies.written.insert(id.clone(), stamp);
        if let Some(sig) = sig {
            copies.written_sig.insert(id.clone(), sig);
        }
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
    let mut slot = host.restore().copies.last_shown.borrow_mut();
    if slot.as_ref() == current {
        return None;
    }
    std::mem::replace(&mut *slot, current.cloned())
}

/// Whether session `id` on `server` needs encoding for `stamp`.
///
/// When `sync` is false, already-persisted (`written`), already-buffered (`deferred`), and
/// in-flight (`pending`) encodes of the same `stamp` suppress duplicate worker spawns. When `sync`
/// is true (window hide/close/quit), unlanded background encodes flush synchronously unless
/// already written to storage.
pub(crate) fn copy_due(host: &dyn RestoreHost, server: &ServerKey, id: &str, stamp: u64, sync: bool) -> bool {
    let copies = &host.restore().copies;
    if copies.written.get(id) == Some(&stamp) {
        return false;
    }
    if !sync {
        if copies.deferred.get(id).is_some_and(|d| d.server == *server && d.stamp == stamp) {
            return false;
        }
        if copies.pending.get(id).is_some_and(|(s, st)| s == server && *st == stamp) {
            return false;
        }
    }
    true
}

/// Returns the suffix slice of `messages` that [`encode`] serializes.
pub(crate) fn encode_slice(messages: &[Message]) -> &[Message] {
    &messages[messages.len().saturating_sub(MESSAGES)..]
}

/// Encodes `messages` on a background worker thread and queues the compressed `v7` bytes for
/// [`flush_encoded`].
pub(crate) fn queue_encode(
    host: &mut dyn RestoreHost,
    server: ServerKey,
    id: String,
    stamp: u64,
    messages: Vec<Message>,
) {
    let wake = host.waker();
    let (encoded, has_encoded) = {
        let copies = &mut host.restore_mut().copies;
        copies.pending.insert(id.clone(), (server.clone(), stamp));
        (copies.encoded.clone(), copies.has_encoded.clone())
    };
    host.run_background(Box::new(move || {
        rune::marks::mark("state.copy.encode");
        let bytes = encode(&messages);
        rune::marks::mark("state.copy.encoded");
        encoded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((server, id, stamp, bytes));
        has_encoded.store(true, Ordering::Release);
        if let Some(w) = wake {
            w();
        }
    }));
}

/// Drains finished background-encoded copies that are still current, either writing immediately
/// (`force`, non-active route, first write, or expired cooldown) or buffering in `deferred`.
pub(crate) fn flush_encoded(host: &mut dyn RestoreHost, force: bool) {
    let has_encoded = &host.restore().copies.has_encoded;
    if !has_encoded.load(Ordering::Acquire) || !has_encoded.swap(false, Ordering::AcqRel) {
        return;
    }
    let ready = std::mem::take(
        &mut *host.restore().copies.encoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for (server, id, stamp, bytes) in ready {
        if host.restore().copies.pending.get(&id).is_some_and(|(s, st)| *s == server && *st == stamp) {
            store_or_defer(host, &server, &id, stamp, bytes, force);
        }
    }
}

/// Flushes a single session's buffered `v7` copy straight to SQLite (no live transcript needed).
pub(crate) fn flush_deferred_session(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if host.restore().copies.deferred.get(id).is_none_or(|d| d.server != *server) {
        return;
    }
    if let Some(entry) = host.restore_mut().copies.deferred.remove(id) {
        let clock = host.clock();
        write_to_storage(host, &entry.server, id, entry.stamp, entry.bytes, entry.sig, clock);
    }
}

/// Flushes buffered `v7` copies whose cooldown expired or that are no longer on screen — or, when
/// `force_all` is true (window hide/close/quit), every buffered copy except `skip_id` (when the
/// active session is about to synchronously encode a newer stamp on this same tick).
/// Zero heap allocation when nothing is ready to flush.
pub(crate) fn flush_due_deferred(
    host: &mut dyn RestoreHost,
    current_route: Option<&(ServerKey, String)>,
    force_all: bool,
    skip_id: Option<&str>,
) {
    if host.restore().copies.deferred.is_empty() {
        if host.restore().copies.deferred.capacity() > 0 {
            host.restore_mut().copies.deferred.shrink_to_fit();
        }
        return;
    }
    let clock = host.clock();
    let mut due: Vec<String> = Vec::new();
    for (id, d) in &host.restore().copies.deferred {
        if skip_id == Some(id.as_str()) {
            continue;
        }
        let is_active = current_route.is_some_and(|(s, i)| *s == d.server && i == id);
        let expired = !d.until.is_finite() || !clock.is_finite() || clock + COOLDOWN_EPS >= d.until;
        if force_all || !is_active || expired {
            due.push(id.clone());
        }
    }
    for id in due {
        if let Some(entry) = host.restore_mut().copies.deferred.remove(&id) {
            write_to_storage(host, &entry.server, &id, entry.stamp, entry.bytes, entry.sig, clock);
        }
    }
    if host.restore().copies.deferred.is_empty() && host.restore().copies.deferred.capacity() > 0 {
        host.restore_mut().copies.deferred.shrink_to_fit();
    }
}

/// Stores session `id`'s encoded `v7` copy to SQLite immediately when `force` is true, the session
/// is no longer shown (e.g. tab closed or switched mid-encode), it has not been written yet, or
/// its [`COPY_COOLDOWN_SECS`] cooldown has elapsed. Otherwise buffers the compressed bytes in
/// `deferred`, preserving the existing cooldown deadline and enforcing memory caps.
pub(crate) fn store_or_defer(
    host: &mut dyn RestoreHost,
    server: &ServerKey,
    id: &str,
    stamp: u64,
    bytes: Vec<u8>,
    force: bool,
) {
    let sig = crate::preview::payload_sig(server.as_str(), &bytes);
    let clock = host.clock();
    let is_shown = host
        .restore()
        .copies
        .last_shown
        .borrow()
        .as_ref()
        .is_some_and(|(s, i)| s == server && i == id);
    let cooldown_deadline = if !force && is_shown && clock.is_finite() {
        host.restore().copies.last_write.get(id).and_then(|&last| {
            let elapsed = clock - last;
            (elapsed.is_finite() && elapsed >= 0.0 && elapsed + COOLDOWN_EPS < COPY_COOLDOWN_SECS)
                .then_some(last + COPY_COOLDOWN_SECS)
        })
    } else {
        None
    };

    if host.restore().copies.written_sig.get(id) == Some(&sig) {
        let copies = &mut host.restore_mut().copies;
        copies.pending.remove(id);
        if copies.deferred.get(id).is_some_and(|d| d.server == *server) {
            copies.deferred.remove(id);
        }
        copies.written.insert(id.to_owned(), stamp);
        prune_maps(host, id);
        // Intentionally skip bumping `rune.copies/index` on byte-identical payloads to avoid an
        // extra 16 KiB SQLite page write on unchanged revisits (matching the `written` fast path).
        return;
    }

    if let Some(deadline) = cooldown_deadline {
        let displaced = {
            let copies = &mut host.restore_mut().copies;
            copies.pending.remove(id);
            let until = copies
                .deferred
                .get(id)
                .filter(|d| d.server == *server)
                .map_or(deadline, |prev| prev.until.min(deadline));
            let old = copies.deferred.insert(
                id.to_owned(),
                DeferredCopy { server: server.clone(), stamp, bytes, sig, until },
            );
            old.filter(|prev| prev.server != *server)
        };
        if let Some(prev) = displaced {
            write_to_storage(host, &prev.server, id, prev.stamp, prev.bytes, prev.sig, clock);
        }
        enforce_deferred_budget(host, id);
        return;
    }

    let displaced = {
        let copies = &mut host.restore_mut().copies;
        copies.pending.remove(id);
        copies.deferred.remove(id).filter(|prev| prev.server != *server)
    };
    if let Some(prev) = displaced {
        write_to_storage(host, &prev.server, id, prev.stamp, prev.bytes, prev.sig, clock);
    }
    write_to_storage(host, server, id, stamp, bytes, sig, clock);
}

fn enforce_deferred_budget(host: &mut dyn RestoreHost, prefer_keep: &str) {
    loop {
        let evict_id = {
            let deferred = &host.restore().copies.deferred;
            let total_bytes: usize = deferred.values().map(|d| d.bytes.len()).sum();
            if deferred.len() <= MAX_DEFERRED_SESSIONS && total_bytes <= MAX_DEFERRED_BYTES {
                break;
            }
            // Never evict the active `prefer_keep` session: a single >1 MiB active session keeps
            // its 120 s cooldown instead of rewriting to SQLite on every settle.
            deferred
                .iter()
                .filter(|(k, _)| k.as_str() != prefer_keep)
                .min_by(|(_, a), (_, b)| a.until.total_cmp(&b.until))
                .map(|(k, _)| k.clone())
        };
        let Some(id) = evict_id else { break };
        if let Some(entry) = host.restore_mut().copies.deferred.remove(&id) {
            let clock = host.clock();
            write_to_storage(host, &entry.server, &id, entry.stamp, entry.bytes, entry.sig, clock);
        }
    }
}

fn prune_maps(host: &mut dyn RestoreHost, keep_id: &str) {
    let copies = &host.restore().copies;
    if copies.written.len() <= 64 && copies.asked.len() <= 64 {
        return;
    }
    let routed = host.route().session_id().map(str::to_owned);
    let tabs = host.session_tab_ids();
    let Copies { written, written_sig, last_write, pending, deferred, asked, in_flight_reads, .. } =
        &mut host.restore_mut().copies;
    let reading = in_flight_reads.get_mut();
    let keep = |s: &String| {
        s == keep_id
            || routed.as_deref() == Some(s.as_str())
            || tabs.contains(s)
            || pending.contains_key(s)
            || deferred.contains_key(s)
            || reading.contains(s)
    };
    written.retain(|s, _| keep(s));
    written_sig.retain(|s, _| keep(s));
    last_write.retain(|s, _| keep(s));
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
    let unchanged = {
        let copies = &mut host.restore_mut().copies;
        copies.written.insert(id.to_owned(), stamp);
        let same = copies.written_sig.get(id) == Some(&sig);
        if !same {
            copies.written_sig.insert(id.to_owned(), sig);
            if clock.is_finite() {
                copies.last_write.insert(id.to_owned(), clock);
            }
        }
        same
    };
    prune_maps(host, id);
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
