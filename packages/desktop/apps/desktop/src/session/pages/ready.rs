//! Bounded newest-page ready cache with explicit `Loaded` -> `Adopted` transition so once a
//! session's messages move into `App::transcripts`, `Pages` drops the duplicate `Vec<Message>`,
//! `Vec<PreparedImage>`, and `telemetry::Read::prepared` image handles while retaining the tiny
//! metadata stub needed for `open_page` freshness checks and `schedule_history`.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use opencode_kit::model::Message;

use super::{Key, Page};

/// Maximum metadata stubs (including `Loaded` + `Adopted`) retained so warm tab switches across
/// many open tabs preserve `(epoch, key, explicit_open, cursor, stubs)` freshness without duplicating data.
pub(super) const META_ENTRIES: usize = 32;

pub(super) enum ReadyEntry {
    /// Full prefetched newest page not yet adopted into `App::transcripts`.
    Loaded(Arc<Page>),
    /// Metadata-only stub after `messages` and `images` moved into `App::transcripts`.
    Adopted(Arc<Page>),
}

impl ReadyEntry {
    pub(super) fn page(&self) -> &Arc<Page> {
        match self {
            Self::Loaded(p) | Self::Adopted(p) => p,
        }
    }

    pub(super) fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded(_))
    }

    pub(super) fn loaded_bytes(&self) -> usize {
        match self {
            Self::Loaded(p) => p.bytes,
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

/// Lightweight metadata-only copy of `page` with empty `messages`, empty `images`, cleared
/// `read.prepared` image handles, and `bytes = 0`.
pub(super) fn meta_stub(page: &Page) -> Arc<Page> {
    let mut read = page.read.clone();
    read.prepared.clear();
    read.prepared.shrink_to_fit();
    Arc::new(Page {
        epoch: page.epoch,
        explicit_open: page.explicit_open,
        key: page.key.clone(),
        messages: Vec::new(),
        cursor: page.cursor.clone(),
        stubs: page.stubs.clone(),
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
    page: Arc<Page>,
    body_cap: usize,
    byte_cap: usize,
) {
    if page.bytes > byte_cap {
        ready.retain(|e| e.page().key.id != page.key.id);
        return;
    }
    ready.retain(|e| e.page().key.id != page.key.id);
    ready.push_back(ReadyEntry::Loaded(page));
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
    trim_meta(ready);
}

fn trim_meta(ready: &mut VecDeque<ReadyEntry>) {
    while ready.len() > META_ENTRIES {
        if let Some(pos) = ready.iter().position(|e| !e.is_loaded()) {
            ready.remove(pos);
        } else {
            ready.pop_front();
        }
    }
}

/// Replaces `Loaded(slot)` matching `page` by pointer identity with `Adopted(meta_stub(page))`
/// so the caller's `Arc::try_unwrap(page)` moves `messages` with zero clones. Also records an
/// `Adopted` stub when an oversized explicit newest page skipped `Loaded` storage.
pub(super) fn adopt_arc(ready: &mut VecDeque<ReadyEntry>, page: &Arc<Page>) {
    if page.history {
        return;
    }
    if let Some(entry) = ready.iter_mut().find(|e| matches!(e, ReadyEntry::Loaded(s) if Arc::ptr_eq(s, page))) {
        *entry = ReadyEntry::Adopted(meta_stub(page));
        return;
    }
    if !should_store(ready, page) {
        return;
    }
    if let Some(existing) = ready.iter_mut().find(|e| e.page().key.id == page.key.id) {
        let same_stub = matches!(existing, ReadyEntry::Adopted(s) if s.epoch == page.epoch && s.key == page.key && s.explicit_open == page.explicit_open && s.cursor == page.cursor);
        if !same_stub {
            *existing = ReadyEntry::Adopted(meta_stub(page));
        }
        return;
    }
    ready.push_back(ReadyEntry::Adopted(meta_stub(page)));
    trim_meta(ready);
}

/// Takes a `Loaded` page out for `open_page`, demoting its cache slot to `Adopted` in place.
/// Records a weak marker in `taken_pending` when `strong_count > 1` so an undrained duplicate
/// `Arc<Page>` in `pool.results` is skipped even if a newer read later replaces the stub.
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
        ReadyEntry::Loaded(page) => {
            taken_pending.retain(|w| w.strong_count() > 0);
            if Arc::strong_count(&page) > 1 {
                taken_pending.push(Arc::downgrade(&page));
            }
            ready.push_back(ReadyEntry::Adopted(meta_stub(&page)));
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
    ready.iter().any(|e| matches!(e, ReadyEntry::Loaded(p) if p.epoch == epoch && p.key == *key))
}

pub(super) fn user_message_ids(ready: &VecDeque<ReadyEntry>) -> Vec<String> {
    ready
        .iter()
        .filter_map(|e| match e {
            ReadyEntry::Loaded(p) => Some(p),
            ReadyEntry::Adopted(_) => None,
        })
        .flat_map(|p| p.messages.iter())
        .filter_map(|m| match m {
            Message::User { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

impl super::State {
    /// Non-blocking sum of un-adopted prefetched page bytes in `Pages::ready` (`0` if contended).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let Some(pool) = &self.pool else {
            return 0;
        };
        let Ok(guard) = pool.shared.0.try_lock() else {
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
