//! Bounded newest-page ready cache with explicit `Loaded` -> `Adopted` transition so once a
//! session's messages move into `App::transcripts`, `Pages` drops the duplicate `Vec<Message>`,
//! `Vec<PreparedImage>`, and `telemetry::Read::prepared` image handles while retaining the tiny
//! metadata stub needed for `open_page` freshness checks and `schedule_history`.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Duration;

use opencode_kit::model::Message;
use rune::time::Instant;

use super::{Key, Page};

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

pub(super) enum ReadyEntry {
    /// Full prefetched newest page not yet adopted into `App::transcripts`, with arrival time.
    Loaded { page: Arc<Page>, loaded_at: Instant },
    /// Metadata-only stub after `messages` and `images` moved into `App::transcripts`.
    Adopted(Arc<Page>),
}

impl ReadyEntry {
    pub(super) fn page(&self) -> &Arc<Page> {
        match self {
            Self::Loaded { page, .. } | Self::Adopted(page) => page,
        }
    }

    pub(super) fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded { .. })
    }

    pub(super) fn loaded_bytes(&self) -> usize {
        match self {
            Self::Loaded { page, .. } => page.bytes,
            Self::Adopted(_) => 0,
        }
    }
}

/// Outcome of inspecting the ready cache when opening an unsynced session.
pub(super) enum OpenCache {
    /// Unique (when not racing the worker channel) full page ready to move into `App::transcripts`.
    Loaded(Arc<Page>),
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

pub(super) fn should_store(ready: &VecDeque<ReadyEntry>, page: &Page) -> bool {
    ready.iter().all(|e| {
        let p = e.page();
        p.key.id != page.key.id
            || p.epoch < page.epoch
            || (p.key.updated <= page.key.updated && (page.explicit_open || !p.explicit_open))
    })
}

pub(super) fn insert_loaded(
    ready: &mut VecDeque<ReadyEntry>,
    protected: &HashSet<String>,
    page: Arc<Page>,
    body_cap: usize,
    byte_cap: usize,
) {
    if page.bytes > byte_cap {
        ready.retain(|e| e.page().key.id != page.key.id);
        return;
    }
    ready.retain(|e| e.page().key.id != page.key.id);
    ready.push_back(ReadyEntry::Loaded { page, loaded_at: Instant::now() });
    loop {
        let (mut count, mut bytes) = (0usize, 0usize);
        for e in ready.iter() {
            if e.is_loaded() {
                count += 1;
                bytes = bytes.saturating_add(e.loaded_bytes());
            }
        }
        if count <= body_cap && bytes <= byte_cap {
            break;
        }
        let Some(pos) = ready.iter().position(ReadyEntry::is_loaded) else { break };
        ready.remove(pos);
    }
    trim_meta_keeping(ready, META_ENTRIES, &|id| protected.contains(id));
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
        ReadyEntry::Loaded { .. } => false,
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

/// Removes a `Loaded` slot matching `page` by pointer identity without inserting `Adopted`, so
/// the caller's `Arc::try_unwrap(page)` moves `messages` with zero clones while `adopt_meta`
/// records the freshness stub only once the page actually merges into `App::transcripts`.
pub(super) fn release_loaded(ready: &mut VecDeque<ReadyEntry>, page: &Arc<Page>) {
    if page.history {
        return;
    }
    if let Some(pos) = ready.iter().position(|e| matches!(e, ReadyEntry::Loaded { page: s, .. } if Arc::ptr_eq(s, page))) {
        ready.remove(pos);
    }
}

/// Records or updates the metadata-only `Adopted` stub once a newest page merges into
/// `App::transcripts`, capping unkept stubs outside `protected` at `META_ENTRIES`.
pub(super) fn adopt_meta(
    ready: &mut VecDeque<ReadyEntry>,
    protected: &HashSet<String>,
    page: &Page,
) {
    if page.history || !should_store(ready, page) {
        return;
    }
    let mut changed = false;
    if let Some(existing) = ready.iter_mut().find(|e| e.page().key.id == page.key.id) {
        let same_stub = matches!(existing, ReadyEntry::Adopted(s) if s.epoch == page.epoch && s.key == page.key && s.explicit_open == page.explicit_open && s.cursor == page.cursor);
        if !same_stub {
            *existing = ReadyEntry::Adopted(meta_stub(page));
            changed = true;
        }
    } else {
        ready.push_back(ReadyEntry::Adopted(meta_stub(page)));
        changed = true;
    }
    if changed {
        trim_meta_keeping(ready, META_ENTRIES, &|id| protected.contains(id));
    }
}

/// Removes any `Loaded` or `Adopted` ready entry for session `id`.
pub(super) fn evict_id(ready: &mut VecDeque<ReadyEntry>, id: &str) {
    ready.retain(|e| e.page().key.id != id);
}

/// Takes a `Loaded` page out for `open_page` without inserting an `Adopted` stub yet
/// (`merge_joined` records the stub via `adopt_meta` only once the page merges). Records a weak
/// marker in `taken_pending` when `strong_count > 1` so an undrained duplicate `Arc<Page>` in
/// `pool.results` is skipped even if a newer read later replaces the stub.
pub(super) fn take_for_open(
    ready: &mut VecDeque<ReadyEntry>,
    taken_pending: &mut Vec<Weak<Page>>,
    id: &str,
) -> OpenCache {
    let Some(at) = ready.iter().position(|e| e.page().key.id == id) else {
        return OpenCache::Miss;
    };
    let Some(entry) = ready.remove(at) else {
        return OpenCache::Miss;
    };
    match entry {
        ReadyEntry::Loaded { page, .. } => {
            taken_pending.retain(|w| w.strong_count() > 0);
            if Arc::strong_count(&page) > 1 {
                taken_pending.push(Arc::downgrade(&page));
            }
            OpenCache::Loaded(page)
        }
        ReadyEntry::Adopted(stub) => {
            ready.push_back(ReadyEntry::Adopted(stub.clone()));
            OpenCache::Adopted(stub)
        }
    }
}

/// Returns `true` once if `page` was already handed to `open_page` via `take_for_open` while
/// this duplicate `Arc<Page>` waited in `pool.results`, pruning matched and dead weak markers.
pub(super) fn consume_taken(taken_pending: &mut Vec<Weak<Page>>, page: &Arc<Page>) -> bool {
    if taken_pending.is_empty() {
        return false;
    }
    let ptr = Arc::as_ptr(page);
    let mut matched = false;
    taken_pending.retain(|w| {
        if !matched && std::ptr::eq(w.as_ptr(), ptr) {
            matched = true;
            return false;
        }
        w.strong_count() > 0
    });
    if taken_pending.is_empty() && taken_pending.capacity() > 8 {
        taken_pending.shrink_to(0);
    }
    matched
}

pub(super) fn peek(ready: &mut VecDeque<ReadyEntry>, id: &str) -> Option<Arc<Page>> {
    let at = ready.iter().position(|e| e.page().key.id == id)?;
    let entry = ready.remove(at)?;
    let page = entry.page().clone();
    ready.push_back(entry);
    Some(page)
}

/// Only matches current-epoch `Loaded` entries so after `tab_hibernate` clears a transcript or a
/// stream blip bumps `epoch`, hover/WARM prefetch can re-warm it.
pub(super) fn has_key(ready: &VecDeque<ReadyEntry>, key: &Key, epoch: u64) -> bool {
    ready.iter().any(|e| matches!(e, ReadyEntry::Loaded { page: p, .. } if p.epoch == epoch && p.key == *key))
}

pub(super) fn user_message_ids(ready: &VecDeque<ReadyEntry>) -> Vec<String> {
    ready
        .iter()
        .filter_map(|e| match e {
            ReadyEntry::Loaded { page: p, .. } => Some(p),
            ReadyEntry::Adopted(_) => None,
        })
        .flat_map(|p| p.messages.iter())
        .filter_map(|m| match m {
            Message::User { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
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
                trim_meta_keeping(&mut q.ready, PARKED_META_ENTRIES, keep);
            }
        }
    }

    /// Active-sweep reclamation (immutable `&self` so callers read `Tracked::untracked(&s.pages)`
    /// without bumping reactive versions): evicts unopened speculative `ReadyEntry::Loaded` entries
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
                while i < q.ready.len() {
                    let evict = matches!(
                        &q.ready[i],
                        ReadyEntry::Loaded { page, loaded_at }
                            if !page.explicit_open
                                && !keep(&page.key.id)
                                && now.saturating_duration_since(*loaded_at) >= SPECULATIVE_TTL
                    );
                    if evict {
                        if let Some(e) = q.ready.remove(i) {
                            dropped.push(e);
                        }
                    } else {
                        i += 1;
                    }
                }
                if parked {
                    trim_meta_keeping(&mut q.ready, PARKED_META_ENTRIES, keep);
                }
            }
        }
        if !dropped.is_empty() {
            opencode_ui::drop_off_ui(dropped);
        }
    }

    /// Non-blocking sum of un-adopted prefetched page bytes in `Pages::ready` (`0` if contended).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let Some(pool) = &self.pool else {
            return 0;
        };
        let Some(guard) = pool.shared.try_lock() else {
            return 0;
        };
        match &*guard {
            super::QueueState::Running(q) => {
                q.ready.iter().fold(0usize, |acc, e| acc.saturating_add(e.loaded_bytes()))
            }
            super::QueueState::Stopped => 0,
        }
    }
}
