//! Bounded native LRU cache storing decoded `200` `GET` JSON bodies paired with their `ETag`
//! validator for conditional `If-None-Match` (`304 Not Modified`) revalidation.
//!
//! Entries are never served without server revalidation, sensitive routes and `Cache-Control:
//! no-store` responses are skipped, and [`RequestKey`] carries only a per-process keyed digest of
//! `Authorization` (never raw credentials). On `wasm32`, the browser HTTP cache handles
//! revalidation instead so payloads are not stored twice in memory.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use super::flight::RequestKey;

const MAX_ENTRIES: usize = 64;
const MAX_TOTAL_BYTES: usize = 4 << 20;
const MAX_ENTRY_BYTES: usize = 1 << 20;
const MAX_HEADER_BYTES: usize = 512;
const SHRINK_CAPACITY: usize = 128;

const SENSITIVE_PREFIXES: &[&str] = &[
    "/api/experimental/env-secret",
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
    body: Vec<u8>,
    last_used: u64,
}

impl CachedEntry {
    fn size(&self) -> usize {
        self.etag
            .len()
            .saturating_add(self.content_type.len())
            .saturating_add(self.body.len())
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<RequestKey, CachedEntry>,
    total_bytes: usize,
    clock: u64,
}

impl Inner {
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
        if self.entries.capacity() > SHRINK_CAPACITY
            && self.entries.len().saturating_mul(4) < self.entries.capacity()
        {
            self.entries.shrink_to(self.entries.len().max(MAX_ENTRIES));
        }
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

    /// Hydrates `(content_type, body)` on a `304 Not Modified` response, optionally updating the
    /// stored `ETag` and refreshing LRU recency. Returns `None` if concurrently evicted or above
    /// `limit`.
    pub(crate) fn hit(
        &self,
        key: &RequestKey,
        new_etag: Option<&str>,
        limit: u64,
    ) -> Option<(String, Vec<u8>)> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let next_clock = inner.clock.wrapping_add(1);
        let (result, resized) = {
            let entry = inner.entries.get_mut(key)?;
            if entry.body.len() as u64 > limit {
                return None;
            }
            let mut resized = None;
            if let Some(tag) = new_etag
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.len() <= MAX_HEADER_BYTES)
                && entry.etag != tag
            {
                let old_len = entry.etag.len();
                entry.etag.clear();
                entry.etag.push_str(tag);
                entry.etag.shrink_to_fit();
                resized = Some((old_len, tag.len()));
            }
            entry.last_used = next_clock;
            ((entry.content_type.clone(), entry.body.clone()), resized)
        };
        inner.clock = next_clock;
        if let Some((old_len, new_len)) = resized {
            inner.total_bytes = inner
                .total_bytes
                .saturating_sub(old_len)
                .saturating_add(new_len);
            if new_len > old_len {
                inner.evict_excess(Some(key), 0);
            }
        }
        Some(result)
    }

    /// Stores a decoded `200` JSON body and `ETag` when within per-entry and total byte bounds.
    pub(crate) fn insert(&self, key: RequestKey, etag: &str, content_type: &str, body: &[u8]) {
        let etag = etag.trim();
        let content_type = content_type.trim();
        if etag.is_empty()
            || etag.len() > MAX_HEADER_BYTES
            || content_type.len() > MAX_HEADER_BYTES
            || body.len() > MAX_ENTRY_BYTES
        {
            return;
        }
        let entry_bytes = etag
            .len()
            .saturating_add(content_type.len())
            .saturating_add(body.len());
        if entry_bytes > MAX_TOTAL_BYTES {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(prev) = inner.entries.remove(&key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(prev.size());
        }
        inner.evict_excess(None, entry_bytes);
        let next_clock = inner.clock.wrapping_add(1);
        inner.clock = next_clock;
        inner.entries.insert(
            key,
            CachedEntry {
                etag: etag.to_owned(),
                content_type: content_type.to_owned(),
                body: body.to_vec(),
                last_used: next_clock,
            },
        );
        inner.total_bytes = inner.total_bytes.saturating_add(entry_bytes);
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
        let mut total = inner
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(RequestKey, CachedEntry)>());
        for (key, entry) in &inner.entries {
            total = total
                .saturating_add(key.estimated_bytes())
                .saturating_add(entry.etag.capacity())
                .saturating_add(entry.content_type.capacity())
                .saturating_add(entry.body.capacity());
        }
        total
    }
}
