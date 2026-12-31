//! Bounded native LRU cache storing decoded `200` `GET` JSON bodies paired with their `ETag`
//! validator for conditional `If-None-Match` (`304 Not Modified`) revalidation.
//!
//! Entries are never served without server revalidation, sensitive routes and `Cache-Control:
//! no-store` responses are skipped, and [`RequestKey`] carries only a per-process keyed digest of
//! `Authorization` (never raw credentials). On `wasm32`, the browser HTTP cache handles
//! revalidation instead so payloads are not stored twice in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::flight::RequestKey;
use super::http::AnswerBody;

const MAX_ENTRIES: usize = 64;
const MAX_TOTAL_BYTES: usize = 8 << 20;
/// Matches `MAX_ETAG_BYTES` in `packages/server/src/middleware/etag.ts`.
const MAX_ENTRY_BYTES: usize = 2 << 20;
const MAX_HEADER_BYTES: usize = 512;
const SHRINK_CAPACITY: usize = 128;
const MAX_BODY_SLACK_BYTES: usize = 4 << 10;

const SENSITIVE_PREFIXES: &[&str] = &[
    "/api/credential",
    "/api/pair",
    "/api/fs/read",
    "/api/experimental/machine/file",
];

/// Returns `true` when `path` is not a sensitive or file-download route excluded from caching.
pub(crate) fn is_cacheable_path(path: &str) -> bool {
    let route = path.split(['?', '#']).next().unwrap_or(path);
    !SENSITIVE_PREFIXES.iter().any(|prefix| {
        route
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Returns `true` when a `Cache-Control` header carries the `no-store` directive.
pub(crate) fn has_no_store(cache_control: &str) -> bool {
    cache_control.split(',').any(|part| {
        part.split('=')
            .next()
            .unwrap_or(part)
            .trim()
            .eq_ignore_ascii_case("no-store")
    })
}

struct CachedEntry {
    etag: String,
    content_type: String,
    body: Arc<Vec<u8>>,
    key_bytes: usize,
    last_used: u64,
}

impl CachedEntry {
    fn size(&self) -> usize {
        self.key_bytes
            .saturating_add(self.etag.capacity())
            .saturating_add(self.content_type.capacity())
            .saturating_add(self.body.capacity())
    }
}

enum HydrateAction {
    Keep,
    Drop,
    Resized { old_cap: usize, new_cap: usize },
}

#[derive(Default)]
struct Inner {
    entries: HashMap<RequestKey, CachedEntry>,
    total_bytes: usize,
    clock: u64,
}

impl Inner {
    fn shrink_if_sparse(&mut self) {
        if self.entries.capacity() > SHRINK_CAPACITY
            && self.entries.len().saturating_mul(4) < self.entries.capacity()
        {
            self.entries.shrink_to(self.entries.len().max(MAX_ENTRIES));
        }
    }

    fn evict_excess(&mut self, keep: Option<&RequestKey>, incoming_bytes: usize) {
        let max_entries = if keep.is_some() {
            MAX_ENTRIES
        } else {
            MAX_ENTRIES.saturating_sub(1)
        };
        while self.entries.len() > max_entries
            || self.total_bytes.saturating_add(incoming_bytes) > MAX_TOTAL_BYTES
        {
            let oldest = self
                .entries
                .iter()
                .filter(|(k, _)| keep != Some(*k))
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.size());
            }
        }
        self.shrink_if_sparse();
    }
}

/// Per-connection bounded `ETag` + decoded JSON body cache.
#[derive(Default)]
pub(crate) struct EtagCache {
    inner: Mutex<Inner>,
}

impl EtagCache {
    /// Returns the stored `ETag` for `key` if present and its decoded body fits within `limit`.
    pub(crate) fn etag_for(&self, key: &RequestKey, limit: u64) -> Option<String> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = inner.entries.get(key)?;
        (entry.body.len() as u64 <= limit).then(|| entry.etag.clone())
    }

    /// Hydrates `(content_type, body)` on a `304 Not Modified` response only if the stored entry
    /// still matches `sent_etag` and fits within `limit`, optionally refreshing the stored `ETag`
    /// and LRU recency. Returns `None` if evicted, concurrently replaced, or above `limit`.
    pub(crate) fn hydrate_if_matching(
        &self,
        key: &RequestKey,
        sent_etag: &str,
        limit: u64,
        new_etag: Option<&str>,
    ) -> Option<(String, Arc<Vec<u8>>)> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let next_clock = inner.clock.wrapping_add(1);
        let (result, action) = {
            let entry = inner.entries.get_mut(key)?;
            if entry.body.len() as u64 > limit || entry.etag != sent_etag {
                return None;
            }
            let mut action = HydrateAction::Keep;
            if let Some(tag) = new_etag
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.len() <= MAX_HEADER_BYTES)
                && entry.etag != tag
            {
                let next_etag = tag.to_owned();
                let next_size = entry
                    .key_bytes
                    .saturating_add(next_etag.capacity())
                    .saturating_add(entry.content_type.capacity())
                    .saturating_add(entry.body.capacity());
                if next_size > MAX_ENTRY_BYTES || next_size > MAX_TOTAL_BYTES {
                    action = HydrateAction::Drop;
                } else {
                    let old_cap = entry.etag.capacity();
                    let new_cap = next_etag.capacity();
                    entry.etag = next_etag;
                    action = HydrateAction::Resized { old_cap, new_cap };
                }
            }
            entry.last_used = next_clock;
            ((entry.content_type.clone(), Arc::clone(&entry.body)), action)
        };
        inner.clock = next_clock;
        match action {
            HydrateAction::Keep => {}
            HydrateAction::Drop => {
                if let Some(removed) = inner.entries.remove(key) {
                    inner.total_bytes = inner.total_bytes.saturating_sub(removed.size());
                    inner.shrink_if_sparse();
                }
            }
            HydrateAction::Resized { old_cap, new_cap } => {
                inner.total_bytes = inner
                    .total_bytes
                    .saturating_sub(old_cap)
                    .saturating_add(new_cap);
                if new_cap > old_cap {
                    inner.evict_excess(Some(key), 0);
                }
            }
        }
        Some(result)
    }

    /// Stores a decoded `200` JSON body and `ETag` when the combined key, header, and body bytes
    /// fit within per-entry and total bounds, returning a shared handle to the cached buffer (or
    /// the original owned buffer after removing any stale entry for `key` otherwise).
    pub(crate) fn insert(
        &self,
        key: RequestKey,
        etag: &str,
        content_type: &str,
        mut body: Vec<u8>,
    ) -> AnswerBody {
        let etag = etag.trim();
        let content_type = content_type.trim();
        let key_bytes = key.estimated_bytes();
        let min_bytes = key_bytes
            .saturating_add(etag.len())
            .saturating_add(content_type.len())
            .saturating_add(body.len());
        let cap_limit = MAX_ENTRY_BYTES.min(MAX_TOTAL_BYTES);
        if etag.is_empty()
            || etag.len() > MAX_HEADER_BYTES
            || content_type.len() > MAX_HEADER_BYTES
            || min_bytes > cap_limit
        {
            self.remove(&key);
            return AnswerBody::Owned(body);
        }
        let etag = etag.to_owned();
        let content_type = content_type.to_owned();
        let overhead = key_bytes
            .saturating_add(etag.capacity())
            .saturating_add(content_type.capacity());
        if body.capacity() > body.len().saturating_add(MAX_BODY_SLACK_BYTES)
            || overhead.saturating_add(body.capacity()) > cap_limit
        {
            body.shrink_to_fit();
        }
        let entry_bytes = overhead.saturating_add(body.capacity());
        if entry_bytes > cap_limit {
            self.remove(&key);
            return AnswerBody::Owned(body);
        }
        let shared = Arc::new(body);
        let mut entry = CachedEntry {
            etag,
            content_type,
            body: Arc::clone(&shared),
            key_bytes,
            last_used: 0,
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(prev) = inner.entries.remove(&key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(prev.size());
        }
        inner.evict_excess(None, entry_bytes);
        let next_clock = inner.clock.wrapping_add(1);
        inner.clock = next_clock;
        entry.last_used = next_clock;
        inner.entries.insert(key, entry);
        inner.total_bytes = inner.total_bytes.saturating_add(entry_bytes);
        AnswerBody::Shared(shared)
    }

    /// Removes any cached entry for `key` (e.g. on `Cache-Control: no-store`).
    pub(crate) fn remove(&self, key: &RequestKey) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(removed) = inner.entries.remove(key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(removed.size());
            inner.shrink_if_sparse();
        }
    }

    /// Drops all cached entries and releases the backing map allocation (called on full rest).
    pub(crate) fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.entries.clear();
        inner.entries.shrink_to(0);
        inner.total_bytes = 0;
    }

    /// Approximate heap bytes owned by the cache table, keys, headers, and decoded bodies
    /// (`0` once cleared; the inline `EtagCache` struct is counted inside `TransportState`).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.total_bytes.saturating_add(
            inner
                .entries
                .capacity()
                .saturating_mul(std::mem::size_of::<(RequestKey, CachedEntry)>()),
        )
    }
}
