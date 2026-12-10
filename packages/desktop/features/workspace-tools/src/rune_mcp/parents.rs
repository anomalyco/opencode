//! Per-window cached `(session_id -> parent_id)` lookup snapshots for `rune` client MCP routing.
//!
//! Avoids rebuilding and synchronously freeing a multi-thousand-entry `HashMap` on every route
//! switch, metadata-only `sessions` version bump (`time.viewed`, title, cost, busy/idle), or
//! small burst of newly created subagent/session rows arriving over SSE.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;

use super::{EndpointKey, RuneMcpHost};

/// Minimum entry count before freeing an unshared parent map is moved off the UI thread.
const RETIRE_MIN_LEN: usize = 256;
/// Maximum added/re-parented entries held in the incremental overlay before compacting into `base`.
/// Bounded to 64 so the read-only scan tracks seen overlay entries in a single `u64` bitmask.
const MAX_OVERLAY: usize = 64;

/// Maps each session ID to `(dense_index, parent_id)`.
///
/// The dense index in `0..map.len()` lets [`diff`] verify an exact bijection against a new
/// `&[SessionInfo]` slice so duplicate session IDs cannot produce a false cache hit.
pub(super) type ParentsMap = HashMap<Arc<str>, (usize, Option<Box<str>>)>;

/// Immutable shared snapshot of `(session_id -> parent_id)` pairs with a small incremental
/// overlay so spawning a new session/subagent does not clone and rehash every known session.
#[derive(Clone)]
pub(super) struct KnownParents {
    base: Arc<ParentsMap>,
    overlay: Option<Arc<Vec<(Arc<str>, Option<Box<str>>)>>>,
    /// False in the common append-only case (no session re-parented), letting `diff` skip scanning
    /// `overlay` for every unchanged `base` entry.
    has_base_override: bool,
}

impl KnownParents {
    fn from_base(map: ParentsMap) -> Self {
        Self { base: Arc::new(map), overlay: None, has_base_override: false }
    }

    pub(super) fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.base, &other.base)
            && match (&self.overlay, &other.overlay) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    pub(super) fn contains_key(&self, sid: &str) -> bool {
        self.base.contains_key(sid)
            || self.overlay.as_deref().is_some_and(|ov| ov.iter().any(|(k, _)| &**k == sid))
    }

    pub(super) fn for_each<'a>(&'a self, mut f: impl FnMut(&'a str, Option<&'a str>)) {
        for (k, (_, v)) in self.base.iter() {
            f(k.as_ref(), v.as_deref());
        }
        if let Some(ov) = &self.overlay {
            for (k, v) in ov.iter() {
                f(k.as_ref(), v.as_deref());
            }
        }
    }
}

struct CachedEntry {
    server: ServerKey,
    endpoint: EndpointKey,
    version: (u64, u64),
    map: KnownParents,
}

#[derive(Default)]
pub(super) struct ParentsCache {
    entries: Vec<CachedEntry>,
    /// Reusable bitset for [`diff`] so read-only scans allocate 0 bytes in steady state.
    seen: Vec<u64>,
    /// Reusable slice-index scratch buffer for incremental overlay diffs (at most `MAX_OVERLAY`).
    pending: Vec<usize>,
}

impl ParentsCache {
    fn get(&self, server: &ServerKey, endpoint: &EndpointKey, version: (u64, u64)) -> Option<KnownParents> {
        self.entries
            .iter()
            .find(|e| e.server == *server && e.endpoint == *endpoint && e.version == version)
            .map(|e| e.map.clone())
    }

    fn begin_scan(&mut self, server: &ServerKey) -> (Option<KnownParents>, Vec<u64>, Vec<usize>) {
        let prev = self.entries.iter().find(|e| e.server == *server).map(|e| e.map.clone());
        (prev, std::mem::take(&mut self.seen), std::mem::take(&mut self.pending))
    }

    fn commit(
        &mut self,
        server: ServerKey,
        endpoint: EndpointKey,
        version: (u64, u64),
        map: &KnownParents,
        seen: Vec<u64>,
        pending: Vec<usize>,
    ) -> Option<KnownParents> {
        self.seen = seen;
        self.pending = pending;
        if let Some(slot) = self.entries.iter_mut().find(|e| e.server == server) {
            slot.endpoint = endpoint;
            slot.version = version;
            if slot.map.same_snapshot(map) {
                None
            } else {
                Some(std::mem::replace(&mut slot.map, map.clone()))
            }
        } else {
            self.entries.push(CachedEntry { server, endpoint, version, map: map.clone() });
            None
        }
    }

    fn retain_servers(&mut self, keep: &HashSet<ServerKey>, retired: &mut Vec<ParentsMap>) {
        let mut i = 0;
        while i < self.entries.len() {
            if keep.contains(&self.entries[i].server) {
                i += 1;
            } else {
                collect_retirable(self.entries.swap_remove(i).map, retired);
            }
        }
    }

    /// Drops all cached entries and scratch buffers, queuing any unshared large maps.
    pub(super) fn clear(&mut self, retired: &mut Vec<ParentsMap>) {
        for entry in self.entries.drain(..) {
            collect_retirable(entry.map, retired);
        }
        self.seen = Vec::new();
        self.pending = Vec::new();
    }
}

/// Returns `(snapshot, changed)` for `(server, endpoint, version)`, reusing the cached snapshot
/// when either the version key matches (O(1), zero reads) or a read-only bijection scan finds
/// identical `(id, parent)` pairs after a metadata-only `sessions` version bump. When at most
/// `MAX_OVERLAY` sessions were added or re-parented without removing any `base` entry, shares the
/// existing `base` `Arc` with a small overlay instead of rebuilding the full map.
pub(super) fn resolve(
    host: &dyn RuneMcpHost,
    server: &ServerKey,
    endpoint: EndpointKey,
    keep: Option<&HashSet<ServerKey>>,
    retired: &mut Vec<ParentsMap>,
) -> (KnownParents, bool) {
    let version = host.sessions_version();
    let cache = &host.rune_mcp().parents;
    let cached = cache.borrow().get(server, &endpoint, version);
    if let Some(cached) = cached {
        if let Some(keep) = keep {
            let needs_prune = cache.borrow().entries.iter().any(|e| !keep.contains(&e.server));
            if needs_prune {
                cache.borrow_mut().retain_servers(keep, retired);
            }
        }
        return (cached, false);
    }
    let (prev_map, mut seen, mut pending) = cache.borrow_mut().begin_scan(server);
    let sessions = host.sessions();
    let (next, changed) = match prev_map {
        Some(prev) => match diff(&prev, sessions, &mut seen, &mut pending) {
            Diff::Unchanged => (prev, false),
            Diff::Overlay { has_base_override } => {
                let overlay = (!pending.is_empty()).then(|| {
                    Arc::new(
                        pending
                            .iter()
                            .map(|&i| (sessions[i].id.clone_arc(), sessions[i].parent.clone()))
                            .collect(),
                    )
                });
                (KnownParents { base: Arc::clone(&prev.base), overlay, has_base_override }, true)
            }
            Diff::Rebuild => {
                drop(prev);
                (build(sessions), true)
            }
        },
        None => (build(sessions), true),
    };
    let mut cache_mut = cache.borrow_mut();
    if let Some(old) = cache_mut.commit(server.clone(), endpoint, version, &next, seen, pending) {
        collect_retirable(old, retired);
    }
    if let Some(keep) = keep
        && cache_mut.entries.iter().any(|e| !keep.contains(&e.server))
    {
        cache_mut.retain_servers(keep, retired);
    }
    (next, changed)
}

enum Diff {
    Unchanged,
    Overlay { has_base_override: bool },
    Rebuild,
}

/// Compares `sessions` against `cached` with zero allocations. Duplicate IDs, base removals, or
/// more than `MAX_OVERLAY` added/re-parented rows fall back to `Diff::Rebuild`.
fn diff(cached: &KnownParents, sessions: &[SessionInfo], seen: &mut Vec<u64>, pending: &mut Vec<usize>) -> Diff {
    let base = &cached.base;
    let base_len = base.len();
    if base_len == 0 && !sessions.is_empty() {
        return Diff::Rebuild;
    }
    if sessions.len() < base_len || sessions.len() - base_len > MAX_OVERLAY {
        return Diff::Rebuild;
    }
    let words = base_len.div_ceil(64);
    if seen.len() < words {
        seen.resize(words, 0);
    }
    seen[..words].fill(0);
    pending.clear();

    let prev_ov = cached.overlay.as_deref().map_or(&[][..], Vec::as_slice);
    let mut seen_ov: u64 = 0;
    let mut seen_base = 0usize;
    let mut overlay_changed = false;
    let mut next_has_base_override = false;

    for (i, info) in sessions.iter().enumerate() {
        if let Some((idx, base_parent)) = base.get(info.id.as_str()) {
            let idx = *idx;
            let word = idx >> 6;
            let bit = 1u64 << (idx & 63);
            if seen[word] & bit != 0 {
                return Diff::Rebuild;
            }
            seen[word] |= bit;
            seen_base += 1;

            if !cached.has_base_override {
                if *base_parent != info.parent {
                    if pending.len() >= MAX_OVERLAY {
                        return Diff::Rebuild;
                    }
                    pending.push(i);
                    overlay_changed = true;
                    next_has_base_override = true;
                }
            } else if let Some(ov_idx) = prev_ov.iter().position(|(k, _)| k == &info.id) {
                seen_ov |= 1u64 << ov_idx;
                if *base_parent != info.parent {
                    if pending.len() >= MAX_OVERLAY {
                        return Diff::Rebuild;
                    }
                    pending.push(i);
                    next_has_base_override = true;
                    if prev_ov[ov_idx].1 != info.parent {
                        overlay_changed = true;
                    }
                } else {
                    overlay_changed = true;
                }
            } else if *base_parent != info.parent {
                if pending.len() >= MAX_OVERLAY {
                    return Diff::Rebuild;
                }
                pending.push(i);
                overlay_changed = true;
                next_has_base_override = true;
            }
        } else {
            if pending.iter().any(|&j| sessions[j].id == info.id) || pending.len() >= MAX_OVERLAY {
                return Diff::Rebuild;
            }
            pending.push(i);
            if let Some(ov_idx) = prev_ov.iter().position(|(k, _)| k == &info.id) {
                seen_ov |= 1u64 << ov_idx;
                if prev_ov[ov_idx].1 != info.parent {
                    overlay_changed = true;
                }
            } else {
                overlay_changed = true;
            }
        }
    }

    if seen_base != base_len {
        return Diff::Rebuild;
    }
    if seen_ov.count_ones() as usize != prev_ov.len() {
        overlay_changed = true;
    }
    if overlay_changed {
        Diff::Overlay { has_base_override: next_has_base_override }
    } else {
        Diff::Unchanged
    }
}

/// Builds a new parent map with exact capacity and last-write-wins semantics on duplicate IDs.
fn build(sessions: &[SessionInfo]) -> KnownParents {
    let mut map: ParentsMap = HashMap::with_capacity(sessions.len());
    for info in sessions {
        let next_idx = map.len();
        match map.entry(info.id.clone_arc()) {
            Entry::Occupied(mut e) => e.get_mut().1 = info.parent.clone(),
            Entry::Vacant(e) => {
                e.insert((next_idx, info.parent.clone()));
            }
        }
    }
    KnownParents::from_base(map)
}

/// Unwraps `known.base` if it is the sole remaining reference and queues large maps for off-UI disposal.
pub(super) fn collect_retirable(known: KnownParents, retired: &mut Vec<ParentsMap>) {
    if let Ok(map) = Arc::try_unwrap(known.base)
        && map.len() >= RETIRE_MIN_LEN
    {
        retired.push(map);
    }
}

pub(super) fn resolve_root<'a>(sid: &'a str, parents: &HashMap<&'a str, Option<&'a str>>) -> &'a str {
    let mut cur = sid;
    for _ in 0..32 {
        match parents.get(cur).copied().flatten() {
            Some(p) if !p.is_empty() && p != cur => cur = p,
            _ => break,
        }
    }
    cur
}

pub(super) fn fetch_chain(
    server: &opencode_kit::client::Server,
    sid: &str,
    cache: &Mutex<super::router::ParentCache>,
) {
    let ep = server.endpoint_key();
    let mut cur = sid.to_owned();
    for _ in 0..8 {
        let key = (ep.clone(), cur.clone());
        if let Some(cached) = super::lock(cache).get(&key).cloned() {
            match cached {
                Some(next) => {
                    cur = next;
                    continue;
                }
                None => break,
            }
        }
        let Ok(v) = server.get_timeout(&format!("/api/session/{cur}"), std::time::Duration::from_millis(750)) else {
            break;
        };
        let data = v.get("data").unwrap_or(&v);
        let parent = data["parentID"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        {
            let mut guard = super::lock(cache);
            if guard.len() > 512 {
                guard.clear();
            }
            guard.insert(key, parent.clone());
        }
        match parent {
            Some(next) if next != cur => cur = next,
            _ => break,
        }
    }
}
