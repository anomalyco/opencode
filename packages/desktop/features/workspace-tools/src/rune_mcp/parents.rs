//! Per-window cached `(session_id -> parent_id)` lookup maps for `rune` client MCP routing.
//!
//! Avoids rebuilding and synchronously freeing a multi-thousand-entry `HashMap` on every route
//! switch or metadata-only `sessions` version bump (`time.viewed`, title, cost, busy/idle).

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;

use super::{EndpointKey, RuneMcpHost};

/// Minimum entry count before freeing an unshared parent map is moved off the UI thread.
const RETIRE_MIN_LEN: usize = 256;

/// Maps each session ID to `(dense_index, parent_id)`.
///
/// The dense index in `0..map.len()` lets [`matches`] verify an exact bijection against a new
/// `&[SessionInfo]` slice so duplicate session IDs cannot produce a false cache hit.
pub(super) type ParentsMap = HashMap<String, (usize, Option<String>)>;
pub(super) type KnownParents = Arc<ParentsMap>;

struct CachedEntry {
    server: ServerKey,
    endpoint: EndpointKey,
    version: (u32, u64),
    map: KnownParents,
}

#[derive(Default)]
pub(super) struct ParentsCache {
    entries: Vec<CachedEntry>,
    /// Reusable bitset for [`matches`] so read-only scans allocate 0 bytes in steady state.
    seen: Vec<u64>,
}

impl ParentsCache {
    fn get(&self, server: &ServerKey, endpoint: &EndpointKey, version: (u32, u64)) -> Option<KnownParents> {
        self.entries
            .iter()
            .find(|e| e.server == *server && e.endpoint == *endpoint && e.version == version)
            .map(|e| Arc::clone(&e.map))
    }

    fn begin_scan(&mut self, server: &ServerKey) -> (Option<KnownParents>, Vec<u64>) {
        let prev = self
            .entries
            .iter()
            .find(|e| e.server == *server)
            .map(|e| Arc::clone(&e.map));
        (prev, std::mem::take(&mut self.seen))
    }

    fn commit(
        &mut self,
        server: ServerKey,
        endpoint: EndpointKey,
        version: (u32, u64),
        map: &KnownParents,
        seen: Vec<u64>,
    ) -> Option<KnownParents> {
        self.seen = seen;
        if let Some(slot) = self.entries.iter_mut().find(|e| e.server == server) {
            slot.endpoint = endpoint;
            slot.version = version;
            if Arc::ptr_eq(&slot.map, map) {
                None
            } else {
                Some(std::mem::replace(&mut slot.map, Arc::clone(map)))
            }
        } else {
            self.entries.push(CachedEntry { server, endpoint, version, map: Arc::clone(map) });
            None
        }
    }

    fn needs_prune(&self, keep: &HashSet<ServerKey>) -> bool {
        self.entries.iter().any(|e| !keep.contains(&e.server))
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

    /// Drops all cached entries and the scratch bitset, queuing any unshared large maps.
    pub(super) fn clear(&mut self, retired: &mut Vec<ParentsMap>) {
        for entry in self.entries.drain(..) {
            collect_retirable(entry.map, retired);
        }
        self.seen = Vec::new();
    }
}

/// Returns a cached `(session_id -> parent_id)` map for `(server, endpoint, version)`, reusing the
/// existing `Arc` when either the version key matches (O(1), zero reads) or a read-only bijection
/// scan finds identical `(id, parent)` pairs after a metadata-only `sessions` version bump.
pub(super) fn resolve(
    host: &mut dyn RuneMcpHost,
    server: &ServerKey,
    endpoint: EndpointKey,
    keep: &HashSet<ServerKey>,
    retired: &mut Vec<ParentsMap>,
) -> KnownParents {
    let version = host.sessions_version();
    if let Some(cached) = host.rune_mcp().parents.get(server, &endpoint, version) {
        if host.rune_mcp().parents.needs_prune(keep) {
            host.rune_mcp_mut().parents.retain_servers(keep, retired);
        }
        return cached;
    }
    let (prev_map, mut seen) = host.rune_mcp_mut().parents.begin_scan(server);
    let next = match prev_map {
        Some(prev) => {
            if matches(&prev, host.sessions(), &mut seen) {
                prev
            } else {
                drop(prev);
                build(host.sessions())
            }
        }
        None => build(host.sessions()),
    };
    let cache = &mut host.rune_mcp_mut().parents;
    if let Some(old) = cache.commit(server.clone(), endpoint, version, &next, seen) {
        collect_retirable(old, retired);
    }
    if cache.needs_prune(keep) {
        cache.retain_servers(keep, retired);
    }
    next
}

/// Returns `true` iff `sessions` has unique IDs forming an exact `(id, parent)` bijection with `cached`.
fn matches(cached: &ParentsMap, sessions: &[SessionInfo], seen: &mut Vec<u64>) -> bool {
    if cached.len() != sessions.len() {
        return false;
    }
    let words = cached.len().div_ceil(64);
    if seen.len() < words {
        seen.resize(words, 0);
    }
    seen[..words].fill(0);
    for info in sessions {
        let Some((idx, parent)) = cached.get(&info.id) else {
            return false;
        };
        if *parent != info.parent {
            return false;
        }
        let idx = *idx;
        let word = idx >> 6;
        let bit = 1u64 << (idx & 63);
        if seen[word] & bit != 0 {
            return false;
        }
        seen[word] |= bit;
    }
    true
}

/// Builds a new parent map with exact capacity and last-write-wins semantics on duplicate IDs.
fn build(sessions: &[SessionInfo]) -> KnownParents {
    let mut map: ParentsMap = HashMap::with_capacity(sessions.len());
    for info in sessions {
        let next_idx = map.len();
        match map.entry(info.id.clone()) {
            Entry::Occupied(mut e) => e.get_mut().1 = info.parent.clone(),
            Entry::Vacant(e) => {
                e.insert((next_idx, info.parent.clone()));
            }
        }
    }
    Arc::new(map)
}

/// Unwraps `arc` if it is the sole remaining reference and queues large maps for off-UI disposal.
pub(super) fn collect_retirable(arc: KnownParents, retired: &mut Vec<ParentsMap>) {
    if let Ok(map) = Arc::try_unwrap(arc)
        && map.len() >= RETIRE_MIN_LEN
    {
        retired.push(map);
    }
}
