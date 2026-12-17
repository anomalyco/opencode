//! Bounded newest-page ready cache with explicit `Loaded` -> `Adopted` transition so once a
//! session's messages move into `App::transcripts`, `Pages` drops the duplicate `Vec<Message>`,
//! `Vec<PreparedImage>`, and `telemetry::Read::prepared` image handles while retaining the tiny
//! metadata stub needed for `open_page` freshness checks and `schedule_history`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use opencode_kit::model::Message;
use rune::time::Instant;

use super::{DeliveredPage, Key, Page, PageResult, bridge::ReadOf};

/// Owned message payload carried alongside a [`Page`] with guaranteed single ownership.
pub(super) enum OwnedMessages {
    /// Worker-prepared `Transcript` with pre-shrunk `Vec<Message>`, restamped parts, and pre-built `TranscriptIndex`.
    Prepared(opencode_kit::model::Transcript),
    /// Plain owned `Vec<Message>` (history pages, fixture pages, bridge joins, or duplicate/empty IDs).
    Raw(Vec<Message>),
}

impl OwnedMessages {
    #[inline]
    pub(super) fn as_slice(&self) -> &[Message] {
        match self { Self::Prepared(t) => &t.messages, Self::Raw(v) => v }
    }
    #[inline]
    pub(super) fn into_vec(self) -> Vec<Message> {
        match self { Self::Prepared(t) => t.messages, Self::Raw(v) => v }
    }
}

/// Sole-owner page plus optional off-UI prepared `Transcript`, eliminating dual-`Arc` clone races.
pub(super) struct OwnedPage {
    pub(super) page: Page,
    pub(super) prepared: Option<opencode_kit::model::Transcript>,
}

impl OwnedPage {
    #[inline]
    pub(super) fn messages(&self) -> &[Message] {
        match &self.prepared { Some(t) => &t.messages, None => &self.page.messages }
    }
    #[inline]
    pub(super) fn into_parts(mut self) -> (Page, OwnedMessages) {
        let owned = match self.prepared.take() {
            Some(t) => OwnedMessages::Prepared(t),
            None => OwnedMessages::Raw(std::mem::take(&mut self.page.messages)),
        };
        (self.page, owned)
    }
}

/// Single-owner worker delivery: either an owned [`OwnedPage`] transferred directly or a lightweight
/// token referencing the sole `ReadyEntry::Loaded` owner in `Queue::ready`.
pub(super) enum DeliveredOutcome {
    Direct(Box<OwnedPage>),
    Ready { slot_id: u64, key: Key, explicit_open: bool, read_of: ReadOf },
    Err((Key, ReadOf, bool, opencode_kit::wire_error::WireError)),
}

pub(super) fn from_fixture_result((epoch, outcome): PageResult) -> DeliveredPage {
    let delivered = match outcome {
        Ok(arc) => DeliveredOutcome::Direct(Box::new(OwnedPage {
            page: Arc::try_unwrap(arc).unwrap_or_else(|p| (*p).clone()),
            prepared: None,
        })),
        Err(err) => DeliveredOutcome::Err(err),
    };
    ((epoch, delivered), None)
}

/// Maximum metadata stubs (including `Loaded` + `Adopted`) retained on active servers so warm tab
/// switches preserve `(epoch, key, explicit_open, cursor, oldest stub)` freshness without duplicating data.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const META_ENTRIES: usize = 64;
#[cfg(target_arch = "wasm32")]
pub(super) const META_ENTRIES: usize = 32;
/// Tighter unkept metadata-stub cap enforced on parked servers during memory reclamation sweeps.
const PARKED_META_ENTRIES: usize = 4;
/// Age after which unopened speculative `ReadyEntry::Loaded` pages are evicted on `SweepMode::Active`.
const SPECULATIVE_TTL: Duration = Duration::from_secs(60);

/// Sole-owner page waiting in `ReadyCache::deliveries` until `open_page` or `poll_pages` claims it.
/// Stored separately from `ReadyCache::entries` so cache eviction, `evict_ready(id)` on an unrelated
/// failed read, or same-session replacement can never drop an undelivered page before `poll_pages`.
pub(super) struct PendingDelivery {
    pub(super) entry: Box<OwnedPage>,
    pub(super) loaded_at: Instant,
}

/// Bounded ready cache paired with an eviction-immune `deliveries` map keyed by `slot_id`.
#[derive(Default)]
pub(super) struct ReadyCache {
    pub(super) entries: VecDeque<ReadyEntry>,
    pub(super) deliveries: HashMap<u64, PendingDelivery>,
    next_slot_id: u64,
}

/// Explicit lifecycle of a newest-page slot in `ReadyCache::entries`:
/// - `AwaitingDelivery`: sole body resides in `ReadyCache::deliveries[slot_id]` (immune to cache
///   eviction); `open_page` may claim `slot_id` directly with zero clone.
/// - `Cached`: `poll_pages` observed its token without adopting it (speculative prefetch); sole
///   body now lives in `ReadyCache::entries` subject to normal LRU / `SPECULATIVE_TTL` eviction.
/// - `Adopted`: body moved into `App::transcripts`; tiny metadata stub retained for freshness.
pub(super) enum ReadyEntry {
    AwaitingDelivery { slot_id: u64, meta: Arc<Page> },
    Cached { entry: Box<OwnedPage>, loaded_at: Instant },
    Adopted(Arc<Page>),
}

impl ReadyEntry {
    pub(super) fn page(&self) -> &Page {
        match self {
            Self::AwaitingDelivery { meta, .. } => meta,
            Self::Cached { entry, .. } => &entry.page,
            Self::Adopted(page) => page,
        }
    }

    pub(super) fn is_loaded(&self) -> bool {
        matches!(self, Self::AwaitingDelivery { .. } | Self::Cached { .. })
    }
}

/// Outcome of inspecting the ready cache when opening an unsynced session.
pub(super) enum OpenCache {
    /// Sole-owner undelivered page claimed directly from `ReadyCache::deliveries` before `poll_pages`.
    ClaimedDelivery(Box<OwnedPage>),
    /// Sole-owner cached speculative page taken from `ReadyCache::entries` (`poll_pages` already saw it).
    Cached(Box<OwnedPage>),
    /// Metadata-only stub whose body was already moved into `App::transcripts`.
    Adopted(Arc<Page>),
    Miss,
}

/// Lightweight metadata-only copy of `page` with empty `messages`, empty `images`, at most the
/// single oldest `MessageStub` (preserving `schedule_history`'s `oldest_position` progress guard),
/// cleared `read.prepared` image handles and `read.thread`, and `bytes = 0`.
///
/// `Adopted` entries are never passed to `show_page_with` / `telemetry::page` or `window_read`
/// (both run on the original `Loaded` `Page` before adoption drops it).
pub(super) fn meta_stub(page: &Page) -> Arc<Page> {
    let r = &page.read;
    let read = crate::telemetry::Read {
        source: r.source,
        fetch: r.fetch,
        first_byte: r.first_byte,
        bytes: r.bytes,
        json: r.json,
        parse: r.parse,
        images: r.images,
        messages: r.messages,
        inline_images: r.inline_images,
        inline_image_bytes: r.inline_image_bytes,
        prepared: Vec::new(),
        thread: String::new(),
    };
    let stubs: Vec<_> = page
        .stubs
        .iter()
        .filter(|s| !s.id.is_empty())
        .min_by(|a, b| (a.created, a.id.as_str()).cmp(&(b.created, b.id.as_str())))
        .cloned()
        .into_iter()
        .collect();
    Arc::new(Page {
        epoch: page.epoch,
        explicit_open: page.explicit_open,
        key: page.key.clone(),
        messages: Vec::new(),
        cursor: page.cursor.clone(),
        stubs,
        asked: page.asked,
        history: page.history,
        read_of: page.read_of.clone(),
        images: Vec::new(),
        bytes: 0,
        read,
    })
}

pub(super) fn should_store(ready: &ReadyCache, page: &Page) -> bool {
    ready.entries.iter().all(|e| {
        let p = e.page();
        p.key.id != page.key.id
            || p.epoch < page.epoch
            || (p.key.updated <= page.key.updated && (page.explicit_open || !p.explicit_open))
    })
}

fn remove_id_entries(entries: &mut VecDeque<ReadyEntry>, id: &str, evicted: &mut Vec<Box<OwnedPage>>) {
    let mut i = 0;
    while i < entries.len() {
        if entries[i].page().key.id == id {
            if let Some(ReadyEntry::Cached { entry, .. }) = entries.remove(i) {
                evicted.push(entry);
            }
        } else {
            i += 1;
        }
    }
}

fn evict_cached_over_cap(
    entries: &mut VecDeque<ReadyEntry>,
    body_cap: usize,
    byte_cap: usize,
    evicted: &mut Vec<Box<OwnedPage>>,
) {
    loop {
        let (mut count, mut bytes) = (0usize, 0usize);
        for e in entries.iter() {
            if let ReadyEntry::Cached { entry, .. } = e {
                count += 1;
                bytes = bytes.saturating_add(entry.page.bytes);
            }
        }
        if count <= body_cap && bytes <= byte_cap {
            break;
        }
        let Some(pos) = entries.iter().position(|e| matches!(e, ReadyEntry::Cached { .. })) else {
            break;
        };
        if let Some(ReadyEntry::Cached { entry, .. }) = entries.remove(pos) {
            evicted.push(entry);
        }
    }
}

/// Inserts `entry` into the eviction-immune `ready.deliveries` map under a fresh `slot_id`,
/// records a lightweight `ReadyEntry::AwaitingDelivery` reference in `ready.entries`, and returns
/// `DeliveredOutcome::Ready`. Oversized pages (`> byte_cap`) bypass caching via `Direct`.
pub(super) fn insert_awaiting(
    ready: &mut ReadyCache,
    protected: &HashSet<String>,
    entry: Box<OwnedPage>,
    body_cap: usize,
    byte_cap: usize,
    evicted: &mut Vec<Box<OwnedPage>>,
) -> DeliveredOutcome {
    let bytes = entry.page.bytes;
    if bytes > byte_cap {
        remove_id_entries(&mut ready.entries, &entry.page.key.id, evicted);
        return DeliveredOutcome::Direct(entry);
    }
    remove_id_entries(&mut ready.entries, &entry.page.key.id, evicted);
    ready.next_slot_id = ready.next_slot_id.wrapping_add(1).max(1);
    let slot_id = ready.next_slot_id;
    let meta = meta_stub(&entry.page);
    let outcome = DeliveredOutcome::Ready {
        slot_id,
        key: entry.page.key.clone(),
        explicit_open: entry.page.explicit_open,
        read_of: entry.page.read_of.clone(),
    };
    ready.deliveries.insert(slot_id, PendingDelivery { entry, loaded_at: Instant::now() });
    ready.entries.push_back(ReadyEntry::AwaitingDelivery { slot_id, meta });
    evict_cached_over_cap(&mut ready.entries, body_cap, byte_cap, evicted);
    trim_meta_keeping(&mut ready.entries, META_ENTRIES, &|sid| protected.contains(sid));
    outcome
}

/// Claims sole ownership of `slot_id` from `ready.deliveries` for `poll_pages` and clears any
/// matching `ReadyEntry::AwaitingDelivery` reference from `ready.entries`.
pub(super) fn take_delivery(ready: &mut ReadyCache, slot_id: u64) -> Option<PendingDelivery> {
    if let Some(pos) = ready
        .entries
        .iter()
        .position(|e| matches!(e, ReadyEntry::AwaitingDelivery { slot_id: s, .. } if *s == slot_id))
    {
        ready.entries.remove(pos);
    }
    ready.deliveries.remove(&slot_id)
}

/// Settles an obsolete-epoch or skipped speculative delivery token: removes `slot_id` from
/// `ready.deliveries`, transitioning its matching `AwaitingDelivery` slot to `Cached` (keeping
/// stale-while-revalidate warm) or pushing the body to `evicted` if superseded/evicted.
pub(super) fn settle_unadopted_delivery(
    ready: &mut ReadyCache,
    protected: &HashSet<String>,
    slot_id: u64,
    body_cap: usize,
    byte_cap: usize,
    evicted: &mut Vec<Box<OwnedPage>>,
) {
    let Some(PendingDelivery { entry, loaded_at }) = ready.deliveries.remove(&slot_id) else {
        return;
    };
    let pos = ready
        .entries
        .iter()
        .position(|e| matches!(e, ReadyEntry::AwaitingDelivery { slot_id: s, .. } if *s == slot_id));
    if let Some(at) = pos
        && entry.page.bytes <= byte_cap
    {
        ready.entries[at] = ReadyEntry::Cached { entry, loaded_at };
        evict_cached_over_cap(&mut ready.entries, body_cap, byte_cap, evicted);
        trim_meta_keeping(&mut ready.entries, META_ENTRIES, &|sid| protected.contains(sid));
    } else {
        if let Some(at) = pos {
            ready.entries.remove(at);
        }
        evicted.push(entry);
    }
}

/// Moves a non-adopted speculative `OwnedPage` into `ReadyEntry::Cached` after `poll_pages`
/// inspects it for send reconciliation and subagent marks.
#[allow(clippy::too_many_arguments)]
pub(super) fn cache_delivered(
    ready: &mut ReadyCache,
    protected: &HashSet<String>,
    epoch: u64,
    entry: Box<OwnedPage>,
    loaded_at: Instant,
    body_cap: usize,
    byte_cap: usize,
    evicted: &mut Vec<Box<OwnedPage>>,
) {
    if entry.page.epoch != epoch || entry.page.bytes > byte_cap || !should_store(ready, &entry.page) {
        evicted.push(entry);
        return;
    }
    remove_id_entries(&mut ready.entries, &entry.page.key.id, evicted);
    ready.entries.push_back(ReadyEntry::Cached { entry, loaded_at });
    evict_cached_over_cap(&mut ready.entries, body_cap, byte_cap, evicted);
    trim_meta_keeping(&mut ready.entries, META_ENTRIES, &|sid| protected.contains(sid));
}

/// Caps metadata-only `ReadyEntry::Adopted` stubs outside `keep` at `unkept_cap`, never evicting
/// `ReadyEntry::Loaded` bodies or `Adopted` stubs for sessions in `keep`. Returns immediately
/// without looping when all `Adopted` entries are protected or within `unkept_cap`.
///
/// INVARIANT (Desktop open-tab residency): Both active-server trimming (`insert_loaded` /
/// `adopt_meta` via `Queue::protected_tabs`) and parked-server trimming (`rest_with_inner` /
/// `trim_active` via `keep`) protect every open session tab on that server. Evicting an open
/// tab's `Adopted` freshness stub (`epoch`, `key`, `explicit_open`, `cursor`, oldest stub) forces
/// `take_for_open` to return `OpenCache::Miss` (`fresh == false`) on switch-back, triggering a
/// redundant foreground HTTP re-fetch even when the tab's `Transcript` is still resident.
fn trim_meta_keeping(
    ready: &mut VecDeque<ReadyEntry>,
    unkept_cap: usize,
    keep: &dyn Fn(&str) -> bool,
) {
    let is_evictable = |e: &ReadyEntry| match e {
        ReadyEntry::Adopted(p) => !keep(&p.key.id),
        ReadyEntry::AwaitingDelivery { .. } | ReadyEntry::Cached { .. } => false,
    };
    let mut excess = ready
        .iter()
        .filter(|e| is_evictable(e))
        .count()
        .saturating_sub(unkept_cap);
    if excess == 0 {
        return;
    }
    ready.retain(|e| {
        if excess > 0 && is_evictable(e) {
            excess -= 1;
            false
        } else {
            true
        }
    });
}

/// Records or updates the metadata-only `Adopted` stub once a newest page merges into
/// `App::transcripts`, capping unkept stubs outside `protected` at `META_ENTRIES`.
pub(super) fn adopt_meta(
    ready: &mut ReadyCache,
    protected: &HashSet<String>,
    page: &Page,
    evicted: &mut Vec<Box<OwnedPage>>,
) {
    if page.history || !should_store(ready, page) {
        return;
    }
    let mut changed = false;
    if let Some(existing) = ready.entries.iter_mut().find(|e| e.page().key.id == page.key.id) {
        let same_stub = matches!(existing, ReadyEntry::Adopted(s) if s.epoch == page.epoch && s.key == page.key && s.explicit_open == page.explicit_open && s.cursor == page.cursor);
        if !same_stub {
            if let ReadyEntry::Cached { entry, .. } = std::mem::replace(existing, ReadyEntry::Adopted(meta_stub(page))) {
                evicted.push(entry);
            }
            changed = true;
        }
    } else {
        ready.entries.push_back(ReadyEntry::Adopted(meta_stub(page)));
        changed = true;
    }
    if changed {
        trim_meta_keeping(&mut ready.entries, META_ENTRIES, &|id| protected.contains(id));
    }
}

/// Removes cache entries for session `id` from `ready.entries` without touching `ready.deliveries`,
/// so an unrelated failed read or invalidation never drops an undelivered newer `slot_id`.
pub(super) fn evict_id(ready: &mut ReadyCache, id: &str, evicted: &mut Vec<Box<OwnedPage>>) {
    remove_id_entries(&mut ready.entries, id, evicted);
}

/// Removes all ready entries AND pending deliveries for sessions rejected by `keep` (`rest` / `forget`).
pub(super) fn evict_unkept(ready: &mut ReadyCache, keep: impl Fn(&str) -> bool, dropped: &mut Vec<Box<OwnedPage>>) {
    let mut i = 0;
    while i < ready.entries.len() {
        if keep(&ready.entries[i].page().key.id) {
            i += 1;
        } else if let Some(ReadyEntry::Cached { entry, .. }) = ready.entries.remove(i) {
            dropped.push(entry);
        }
    }
    for (_, d) in ready.deliveries.extract_if(|_, d| !keep(&d.entry.page.key.id)) {
        dropped.push(d.entry);
    }
}

/// Takes sole ownership of a ready page for `open_page` without inserting an `Adopted` stub yet
/// (`merge_joined` records the stub via `adopt_meta` only once the page merges).
pub(super) fn take_for_open(ready: &mut ReadyCache, id: &str) -> OpenCache {
    let Some(at) = ready.entries.iter().position(|e| e.page().key.id == id) else {
        return OpenCache::Miss;
    };
    let Some(entry) = ready.entries.remove(at) else {
        return OpenCache::Miss;
    };
    match entry {
        ReadyEntry::AwaitingDelivery { slot_id, .. } => match ready.deliveries.remove(&slot_id) {
            Some(d) => OpenCache::ClaimedDelivery(d.entry),
            None => OpenCache::Miss,
        },
        ReadyEntry::Cached { entry, .. } => OpenCache::Cached(entry),
        ReadyEntry::Adopted(stub) => {
            ready.entries.push_back(ReadyEntry::Adopted(stub.clone()));
            OpenCache::Adopted(stub)
        }
    }
}

pub(super) fn peek(ready: &mut ReadyCache, id: &str) -> Option<Arc<Page>> {
    let at = ready.entries.iter().position(|e| e.page().key.id == id)?;
    let entry = ready.entries.remove(at)?;
    let stub = match &entry {
        ReadyEntry::AwaitingDelivery { meta, .. } | ReadyEntry::Adopted(meta) => meta.clone(),
        ReadyEntry::Cached { entry, .. } => meta_stub(&entry.page),
    };
    ready.entries.push_back(entry);
    Some(stub)
}

/// Only matches current-epoch loaded (`AwaitingDelivery` or `Cached`) entries so after
/// `tab_hibernate` clears a transcript or a stream blip bumps `epoch`, hover/WARM can re-warm it.
pub(super) fn has_key(ready: &ReadyCache, key: &Key, epoch: u64) -> bool {
    ready.entries.iter().any(|e| e.is_loaded() && e.page().epoch == epoch && e.page().key == *key)
}

pub(super) fn visit_user_message_ids(ready: &ReadyCache, visit: &mut impl FnMut(&str)) {
    for entry in &ready.entries {
        if let ReadyEntry::Cached { entry, .. } = entry {
            for m in entry.messages() {
                if let Message::User { id, .. } = m { visit(id); }
            }
        }
    }
    for d in ready.deliveries.values() {
        for m in d.entry.messages() {
            if let Message::User { id, .. } = m { visit(id); }
        }
    }
}

impl super::Pages {
    /// Mirrors open non-draft session tab IDs for `server` into `Queue::protected_tabs` whenever
    /// `App::tabs`'s tracked version advances. Steady-state frames short-circuit in O(1) via
    /// `tabs_ver` without locking `Queue`.
    pub(super) fn sync_protected_tabs(
        &self,
        tabs_ver: u64,
        server: &opencode_kit::servers::ServerKey,
        tabs: &[crate::tabs::Tab],
    ) {
        if self.tabs_ver.get() == tabs_ver {
            return;
        }
        self.tabs_ver.set(tabs_ver);
        self.with_queue_mut((), |q| {
            q.protected_tabs.clear();
            for t in tabs {
                if !t.is_draft() && t.server == *server {
                    q.protected_tabs.insert(t.id.clone());
                }
            }
        });
    }
}

impl super::State {
    /// Syncs `Queue::protected_tabs` from `App::tabs` when its tracked version changes so both
    /// worker-side `insert_loaded` and UI-side `adopt_meta` preserve every open tab's `Adopted` stub.
    pub(super) fn sync_protected_tabs(
        &self,
        tabs_ver: u64,
        server: &opencode_kit::servers::ServerKey,
        tabs: &[crate::tabs::Tab],
    ) {
        if let Some(pool) = &self.pool {
            pool.sync_protected_tabs(tabs_ver, server, tabs);
        }
    }

    /// Rests pages to `keep`, additionally capping parked servers' unkept `Adopted` stubs to `PARKED_META_ENTRIES`.
    pub fn rest_with(&mut self, keep: &dyn Fn(&str) -> bool, parked: bool) {
        self.rest_with_inner(keep, parked, false);
    }

    /// `wasm32` tab-hide variant: drops evicted loaded pages and reconnect bridges synchronously.
    #[cfg(target_arch = "wasm32")]
    pub fn rest_with_now(&mut self, keep: &dyn Fn(&str) -> bool, parked: bool) {
        self.rest_with_inner(keep, parked, true);
    }

    fn rest_with_inner(&mut self, keep: &dyn Fn(&str) -> bool, parked: bool, sync_drop: bool) {
        self.rest_inner(keep, sync_drop);
        if !parked {
            return;
        }
        if let Some(pool) = &self.pool {
            let mut guard = pool.shared.lock_mut();
            if let super::QueueState::Running(q) = &mut *guard {
                trim_meta_keeping(&mut q.ready.entries, PARKED_META_ENTRIES, keep);
            }
        }
    }

    /// Active-sweep reclamation (immutable `&self` so callers read `Tracked::untracked(&s.pages)`
    /// without bumping reactive versions): evicts unopened speculative `ReadyEntry::Cached` entries
    /// older than `SPECULATIVE_TTL` (60 s) outside `keep`, trims parked servers' unkept `Adopted`
    /// stubs to `PARKED_META_ENTRIES` (`4`), and offloads dropped loaded pages via `drop_off_ui`.
    pub fn trim_active(&self, keep: &dyn Fn(&str) -> bool, parked: bool) {
        let Some(pool) = &self.pool else { return };
        let mut dropped = Vec::new();
        {
            let mut guard = pool.shared.lock_mut();
            if let super::QueueState::Running(q) = &mut *guard {
                let now = Instant::now();
                let mut i = 0;
                while i < q.ready.entries.len() {
                    let evict = matches!(
                        &q.ready.entries[i],
                        ReadyEntry::Cached { entry, loaded_at }
                            if !entry.page.explicit_open
                                && !keep(&entry.page.key.id)
                                && now.saturating_duration_since(*loaded_at) >= SPECULATIVE_TTL
                    );
                    if evict {
                        if let Some(ReadyEntry::Cached { entry, .. }) = q.ready.entries.remove(i) {
                            dropped.push(entry);
                        }
                    } else {
                        i += 1;
                    }
                }
                if parked {
                    trim_meta_keeping(&mut q.ready.entries, PARKED_META_ENTRIES, keep);
                }
            }
        }
        if !dropped.is_empty() {
            opencode_ui::drop_off_ui(dropped);
        }
    }

    /// Non-blocking approximate heap bytes retained by `Pages::pool`: `ReadyEntry::Cached` and
    /// `PendingDelivery` `OwnedPage` + worker-prepared `Transcript` payloads, `ReadyEntry::Adopted`
    /// and `AwaitingDelivery` metadata stubs, `peeked` delivered pages, and queue bookkeeping.
    ///
    /// Deduplicates shared `Arc<Page>`, `MessageStub::id`, and message payload pointers against
    /// `seen_bytes` so nothing double-counts against `app.transcripts` or `app.media.*`.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        mut message_bytes: impl FnMut(&Message, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let Some(pool) = &self.pool else {
            return 0;
        };
        let mut total = pool.server.capacity();
        if let Ok(peeked) = pool.peeked.try_borrow()
            && let Some(((_, outcome), _)) = peeked.as_ref()
        {
            total = total.saturating_add(match outcome {
                DeliveredOutcome::Direct(owned) => size_of::<OwnedPage>()
                    .saturating_add(owned_page_bytes(owned, seen_bytes, &mut message_bytes)),
                DeliveredOutcome::Ready { key, read_of, .. }
                | DeliveredOutcome::Err((key, read_of, _, _)) => {
                    key.id.capacity().saturating_add(read_of_bytes(read_of))
                }
            });
        }
        let Some(guard) = pool.shared.try_lock() else {
            return total;
        };
        if let super::QueueState::Running(q) = &*guard {
            total = total
                .saturating_add(q.active_session.as_ref().map_or(0, String::capacity))
                .saturating_add(q.ready.entries.capacity().saturating_mul(size_of::<ReadyEntry>()))
                .saturating_add(
                    q.ready
                        .deliveries
                        .capacity()
                        .saturating_mul(size_of::<u64>() + size_of::<PendingDelivery>() + 1),
                )
                .saturating_add(q.protected_tabs.capacity().saturating_mul(size_of::<String>() + 1))
                .saturating_add(
                    q.protected_tabs
                        .iter()
                        .fold(0usize, |acc, s| acc.saturating_add(s.capacity())),
                )
                .saturating_add(
                    q.bridge_users
                        .capacity()
                        .saturating_mul(size_of::<String>() + size_of::<Vec<String>>() + 1),
                )
                .saturating_add(q.bridge_users.iter().fold(0usize, |acc, (k, ids)| {
                    acc.saturating_add(k.capacity())
                        .saturating_add(ids.capacity().saturating_mul(size_of::<String>()))
                        .saturating_add(ids.iter().fold(0usize, |a, id| a.saturating_add(id.capacity())))
                }))
                .saturating_add(
                    q.failed
                        .capacity()
                        .saturating_mul(size_of::<Key>() + size_of::<Instant>() + 1),
                )
                .saturating_add(q.failed.keys().fold(0usize, |acc, k| acc.saturating_add(k.id.capacity())))
                .saturating_add(q.jobs.capacity().saturating_mul(size_of::<super::Job>()))
                .saturating_add(
                    q.active
                        .capacity()
                        .saturating_mul(size_of::<(u64, Key, Option<String>, bool)>() + 1),
                );
            for j in &q.jobs {
                total = total
                    .saturating_add(j.key.id.capacity())
                    .saturating_add(j.cursor.as_ref().map_or(0, String::capacity));
                if let Some((wire, _, _)) = &j.preloaded {
                    total = total
                        .saturating_add(wire.messages.capacity().saturating_mul(size_of::<Message>()))
                        .saturating_add(
                            wire.stubs
                                .capacity()
                                .saturating_mul(size_of::<crate::context_window::Stub>()),
                        )
                        .saturating_add(wire.next_cursor.as_ref().map_or(0, String::capacity));
                    for msg in &wire.messages {
                        total = total.saturating_add(message_bytes(msg, seen_bytes));
                    }
                    for stub in &wire.stubs {
                        total = total.saturating_add(stub.id.heap_bytes(seen_bytes));
                    }
                }
            }
            for e in &q.ready.entries {
                total = total.saturating_add(match e {
                    ReadyEntry::Cached { entry, .. } => size_of::<OwnedPage>()
                        .saturating_add(owned_page_bytes(entry, seen_bytes, &mut message_bytes)),
                    ReadyEntry::AwaitingDelivery { meta, .. } | ReadyEntry::Adopted(meta) => {
                        arc_page_bytes(meta, seen_bytes, &mut message_bytes)
                    }
                });
            }
            for d in q.ready.deliveries.values() {
                total = total
                    .saturating_add(size_of::<OwnedPage>())
                    .saturating_add(owned_page_bytes(&d.entry, seen_bytes, &mut message_bytes));
            }
        }
        total
    }
}

#[cfg(feature = "perf-monitor")]
fn read_of_bytes(read_of: &ReadOf) -> usize {
    match read_of {
        ReadOf::Before(cursor) | ReadOf::One(cursor) => cursor.capacity(),
        ReadOf::Newest => 0,
    }
}

#[cfg(feature = "perf-monitor")]
fn arc_page_bytes(
    page: &Arc<Page>,
    seen_bytes: &mut HashSet<usize>,
    message_bytes: &mut impl FnMut(&Message, &mut HashSet<usize>) -> usize,
) -> usize {
    if !seen_bytes.insert(Arc::as_ptr(page).addr()) {
        return 0;
    }
    size_of::<Page>().saturating_add(page_bytes(page, seen_bytes, message_bytes))
}

#[cfg(feature = "perf-monitor")]
fn page_bytes(
    page: &Page,
    seen_bytes: &mut HashSet<usize>,
    message_bytes: &mut impl FnMut(&Message, &mut HashSet<usize>) -> usize,
) -> usize {
    let mut total = page
        .key
        .id
        .capacity()
        .saturating_add(page.cursor.as_ref().map_or(0, String::capacity))
        .saturating_add(read_of_bytes(&page.read_of))
        .saturating_add(page.messages.capacity().saturating_mul(size_of::<Message>()))
        .saturating_add(page.stubs.capacity().saturating_mul(size_of::<crate::context_window::Stub>()))
        .saturating_add(
            page.images
                .capacity()
                .saturating_mul(size_of::<crate::attachments::PreparedImage>()),
        )
        .saturating_add(page.read.prepared.capacity().saturating_mul(size_of::<rune::Image>()))
        .saturating_add(page.read.thread.capacity());
    for msg in &page.messages {
        total = total.saturating_add(message_bytes(msg, seen_bytes));
    }
    for stub in &page.stubs {
        total = total.saturating_add(stub.id.heap_bytes(seen_bytes));
    }
    total
}

#[cfg(feature = "perf-monitor")]
fn owned_page_bytes(
    owned: &OwnedPage,
    seen_bytes: &mut HashSet<usize>,
    message_bytes: &mut impl FnMut(&Message, &mut HashSet<usize>) -> usize,
) -> usize {
    let mut total = page_bytes(&owned.page, seen_bytes, message_bytes);
    if let Some(t) = &owned.prepared {
        total = total
            .saturating_add(t.session.capacity())
            .saturating_add(t.messages.capacity().saturating_mul(size_of::<Message>()))
            .saturating_add(t.index_bytes())
            .saturating_add(t.cold_index_bytes())
            .saturating_add(t.append_proof_bytes());
        if t.has_cold() {
            total = total.saturating_add(t.cold.heap_bytes().saturating_sub(t.cold_index_bytes()));
        }
        for msg in &t.messages {
            total = total.saturating_add(message_bytes(msg, seen_bytes));
        }
    }
    total
}
