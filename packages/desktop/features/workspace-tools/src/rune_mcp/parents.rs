//! Per-window cached `(session_id -> parent_id)` lookup snapshots for `rune` client MCP routing.
//!
//! Avoids rebuilding and synchronously freeing a multi-thousand-entry `HashMap` on every route
//! switch, metadata-only `sessions` version bump (`time.viewed`, title, cost, busy/idle), or
//! small burst of newly created subagent/session rows arriving over SSE.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use opencode_kit::model::{OptParentId, SessionInfo, SharedStr};
use opencode_kit::servers::ServerKey;

use super::{EndpointKey, RuneMcpHost};

/// Minimum entry count before freeing an unshared parent map is moved off the UI thread.
const RETIRE_MIN_LEN: usize = 256;
/// Maximum added/re-parented/removed entries held in the incremental overlay before compacting into `base`.
/// Bounded to 64 so the read-only scan tracks seen overlay entries in a single `u64` bitmask.
const MAX_OVERLAY: usize = 64;

/// Dense base-map entry storing a unique index in `0..map.len()` and the session's parent ID.
///
/// The dense index lets [`diff`] verify an exact bijection against a new `&[SessionInfo]` slice so
/// duplicate session IDs cannot produce a false cache hit.
pub(super) struct BaseEntry {
    index: usize,
    parent: OptParentId,
}

/// Maps each session ID to its [`BaseEntry`] (inline-SSO [`SharedStr`] keys, 0 B heap for `<= 30 B`).
pub(super) type ParentsMap = HashMap<SharedStr, BaseEntry>;

/// Incremental per-session delta against [`KnownParents::base`], supporting both added/re-parented
/// rows (`Set`) and small removals (`Removed` tombstones) without rebuilding the full base map.
#[derive(Clone, PartialEq, Eq)]
enum ParentOverlay {
    Removed,
    Set(OptParentId),
}

/// Indexed overlay entry pairing a dense `0..MAX_OVERLAY` bit position (for `diff`'s `u64` seen
/// mask) with its [`ParentOverlay`] state for O(1) `HashMap` lookups.
#[derive(Clone)]
struct OverlayEntry {
    bit: u8,
    state: ParentOverlay,
}

type ParentOverlayMap = HashMap<SharedStr, OverlayEntry>;

/// Immutable shared snapshot of `(session_id -> parent_id)` pairs with a small indexed
/// incremental overlay so spawning, re-parenting, or pruning a few sessions does not clone and
/// rehash every known session.
#[derive(Clone)]
pub(super) struct KnownParents {
    base: Arc<ParentsMap>,
    overlay: Option<Arc<ParentOverlayMap>>,
    /// True when `overlay` contains at least one key present in `base` (re-parented or removed),
    /// letting `diff` skip overlay lookups for unchanged `base` entries in the append-only case.
    has_base_override: bool,
    /// True when `overlay` contains at least one `ParentOverlay::Removed` tombstone, letting
    /// `for_each` skip filtering `base` entries when the overlay only adds or re-parents keys.
    has_base_removal: bool,
}

impl KnownParents {
    fn from_base(map: ParentsMap) -> Self {
        Self { base: Arc::new(map), overlay: None, has_base_override: false, has_base_removal: false }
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
        if let Some(ov) = self.overlay.as_deref()
            && let Some(entry) = ov.get(sid)
        {
            return matches!(entry.state, ParentOverlay::Set(_));
        }
        self.base.contains_key(sid)
    }

    pub(super) fn for_each<'a>(&'a self, mut f: impl FnMut(&'a str, Option<&'a str>)) {
        if let Some(ov) = self.overlay.as_deref() {
            if self.has_base_removal {
                for (k, entry) in self.base.iter() {
                    if !matches!(ov.get(k), Some(OverlayEntry { state: ParentOverlay::Removed, .. })) {
                        f(k.as_ref(), entry.parent.as_deref());
                    }
                }
            } else {
                for (k, entry) in self.base.iter() {
                    f(k.as_ref(), entry.parent.as_deref());
                }
            }
            for (k, entry) in ov.iter() {
                if let ParentOverlay::Set(v) = &entry.state {
                    f(k.as_ref(), v.as_deref());
                }
            }
        } else {
            for (k, entry) in self.base.iter() {
                f(k.as_ref(), entry.parent.as_deref());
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
struct ScanScratch {
    /// Reusable bitset for [`diff`] so read-only scans allocate 0 bytes in steady state.
    seen: Vec<u64>,
    /// Reusable slice-index scratch buffer for incremental overlay additions/re-parents (at most `MAX_OVERLAY`).
    pending: Vec<usize>,
    /// Reusable key scratch buffer for tombstoned `base` removals (at most `MAX_OVERLAY`; cleared on commit).
    removed: Vec<SharedStr>,
}

#[derive(Default)]
pub(super) struct ParentsCache {
    entries: Vec<CachedEntry>,
    scratch: ScanScratch,
}

impl ParentsCache {
    fn get(
        &self,
        host: &dyn RuneMcpHost,
        server: &ServerKey,
        endpoint: &EndpointKey,
        version: (u64, u64),
    ) -> Option<KnownParents> {
        self.entries
            .iter()
            .find(|e| host.same_server(&e.server, server) && e.endpoint == *endpoint && e.version == version)
            .map(|e| e.map.clone())
    }

    fn begin_scan(&mut self, host: &dyn RuneMcpHost, server: &ServerKey) -> (Option<KnownParents>, ScanScratch) {
        let prev = self.entries.iter().find(|e| host.same_server(&e.server, server)).map(|e| e.map.clone());
        (prev, std::mem::take(&mut self.scratch))
    }

    fn commit(
        &mut self,
        host: &dyn RuneMcpHost,
        server: ServerKey,
        endpoint: EndpointKey,
        version: (u64, u64),
        map: &KnownParents,
        mut scratch: ScanScratch,
    ) -> Option<KnownParents> {
        scratch.removed.clear();
        self.scratch = scratch;
        if let Some(slot) = self.entries.iter_mut().find(|e| host.same_server(&e.server, &server)) {
            slot.server = server;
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

    fn retain_servers(&mut self, host: &dyn RuneMcpHost, keep: &HashSet<ServerKey>, retired: &mut Vec<ParentsMap>) {
        let mut i = 0;
        while i < self.entries.len() {
            if keep.iter().any(|k| host.same_server(k, &self.entries[i].server)) {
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
        self.scratch = ScanScratch::default();
    }
}

/// Returns `(snapshot, changed)` for `(server, endpoint, version)`, reusing the cached snapshot
/// when either the version key matches (O(1), zero reads) or a read-only bijection scan finds
/// identical `(id, parent)` pairs after a metadata-only `sessions` version bump. When at most
/// `MAX_OVERLAY` sessions were added, re-parented, or removed from `base`, shares the existing
/// `base` `Arc` with a small tombstoned overlay instead of rebuilding the full map.
pub(super) fn resolve(
    host: &dyn RuneMcpHost,
    server: &ServerKey,
    endpoint: EndpointKey,
    keep: Option<&HashSet<ServerKey>>,
    retired: &mut Vec<ParentsMap>,
) -> (KnownParents, bool) {
    let version = host.sessions_version();
    let cache = &host.rune_mcp().parents;
    let cached = cache.borrow().get(host, server, &endpoint, version);
    if let Some(cached) = cached {
        if let Some(keep) = keep {
            let needs_prune = cache
                .borrow()
                .entries
                .iter()
                .any(|e| !keep.iter().any(|k| host.same_server(k, &e.server)));
            if needs_prune {
                cache.borrow_mut().retain_servers(host, keep, retired);
            }
        }
        return (cached, false);
    }
    let (prev_map, mut scratch) = cache.borrow_mut().begin_scan(host, server);
    let sessions = host.sessions();
    let (next, changed) = match prev_map {
        Some(prev) => match diff(&prev, sessions, &mut scratch) {
            Diff::Unchanged => (prev, false),
            Diff::Overlay { has_base_override, has_base_removal } => {
                let total = scratch.pending.len() + scratch.removed.len();
                let overlay = (total > 0).then(|| {
                    let mut map: ParentOverlayMap = HashMap::with_capacity(total);
                    let mut bit: u8 = 0;
                    for &i in &scratch.pending {
                        map.insert(
                            sessions[i].id.clone(),
                            OverlayEntry { bit, state: ParentOverlay::Set(sessions[i].parent.clone()) },
                        );
                        bit += 1;
                    }
                    for k in scratch.removed.drain(..) {
                        map.insert(k, OverlayEntry { bit, state: ParentOverlay::Removed });
                        bit += 1;
                    }
                    Arc::new(map)
                });
                (
                    KnownParents {
                        base: Arc::clone(&prev.base),
                        overlay,
                        has_base_override,
                        has_base_removal,
                    },
                    true,
                )
            }
            Diff::Rebuild => {
                drop(prev);
                (build(sessions), true)
            }
        },
        None => (build(sessions), true),
    };
    let mut cache_mut = cache.borrow_mut();
    if let Some(old) = cache_mut.commit(host, server.clone(), endpoint, version, &next, scratch) {
        collect_retirable(old, retired);
    }
    if let Some(keep) = keep
        && cache_mut
            .entries
            .iter()
            .any(|e| !keep.iter().any(|k| host.same_server(k, &e.server)))
    {
        cache_mut.retain_servers(host, keep, retired);
    }
    (next, changed)
}

enum Diff {
    Unchanged,
    Overlay { has_base_override: bool, has_base_removal: bool },
    Rebuild,
}

/// Compares `sessions` against `cached` in strictly O(N) time with zero allocations on
/// steady-state bumps. Duplicate IDs, empty resets, or more than `MAX_OVERLAY` total
/// added/re-parented/removed rows fall back to `Diff::Rebuild`.
fn diff(cached: &KnownParents, sessions: &[SessionInfo], scratch: &mut ScanScratch) -> Diff {
    let base = &cached.base;
    let base_len = base.len();
    if sessions.is_empty() {
        return if base_len == 0 && cached.overlay.is_none() {
            Diff::Unchanged
        } else {
            Diff::Rebuild
        };
    }
    if base_len == 0 || sessions.len().abs_diff(base_len) > MAX_OVERLAY {
        return Diff::Rebuild;
    }
    let words = base_len.div_ceil(64);
    if scratch.seen.len() < words {
        scratch.seen.resize(words, 0);
    }
    scratch.seen[..words].fill(0);
    scratch.pending.clear();
    scratch.removed.clear();

    let prev_ov = cached.overlay.as_deref();
    let prev_ov_len = prev_ov.map_or(0, ParentOverlayMap::len);
    let mut seen_ov: u64 = 0;
    let mut seen_base = 0usize;
    let mut overlay_changed = false;
    let mut next_has_base_override = false;

    for (i, info) in sessions.iter().enumerate() {
        if let Some(base_entry) = base.get(info.id.as_str()) {
            let idx = base_entry.index;
            let word = idx >> 6;
            let bit = 1u64 << (idx & 63);
            if scratch.seen[word] & bit != 0 {
                return Diff::Rebuild;
            }
            scratch.seen[word] |= bit;
            seen_base += 1;

            if !cached.has_base_override {
                if base_entry.parent != info.parent {
                    if scratch.pending.len() >= MAX_OVERLAY {
                        return Diff::Rebuild;
                    }
                    scratch.pending.push(i);
                    overlay_changed = true;
                    next_has_base_override = true;
                }
            } else if let Some(ov_entry) = prev_ov.and_then(|ov| ov.get(info.id.as_str())) {
                seen_ov |= 1u64 << ov_entry.bit;
                if base_entry.parent != info.parent {
                    if scratch.pending.len() >= MAX_OVERLAY {
                        return Diff::Rebuild;
                    }
                    scratch.pending.push(i);
                    next_has_base_override = true;
                    if !matches!(&ov_entry.state, ParentOverlay::Set(prev_p) if prev_p == &info.parent) {
                        overlay_changed = true;
                    }
                } else {
                    overlay_changed = true;
                }
            } else if base_entry.parent != info.parent {
                if scratch.pending.len() >= MAX_OVERLAY {
                    return Diff::Rebuild;
                }
                scratch.pending.push(i);
                overlay_changed = true;
                next_has_base_override = true;
            }
        } else {
            if scratch.pending.iter().any(|&j| sessions[j].id == info.id) || scratch.pending.len() >= MAX_OVERLAY {
                return Diff::Rebuild;
            }
            scratch.pending.push(i);
            if let Some(ov_entry) = prev_ov.and_then(|ov| ov.get(info.id.as_str())) {
                seen_ov |= 1u64 << ov_entry.bit;
                if !matches!(&ov_entry.state, ParentOverlay::Set(prev_p) if prev_p == &info.parent) {
                    overlay_changed = true;
                }
            } else {
                overlay_changed = true;
            }
        }
    }

    let removed_base = base_len - seen_base;
    if scratch.pending.len() + removed_base > MAX_OVERLAY {
        return Diff::Rebuild;
    }
    let next_has_base_removal = removed_base > 0;
    if next_has_base_removal {
        next_has_base_override = true;
        let mut matched_prev_removed = 0usize;
        if cached.has_base_removal
            && let Some(prev_ov) = prev_ov
        {
            for (k, ov_entry) in prev_ov.iter() {
                if matches!(ov_entry.state, ParentOverlay::Removed)
                    && let Some(base_entry) = base.get(k)
                {
                    let idx = base_entry.index;
                    let word = idx >> 6;
                    let bit = 1u64 << (idx & 63);
                    if scratch.seen[word] & bit == 0 {
                        seen_ov |= 1u64 << ov_entry.bit;
                        scratch.seen[word] |= bit;
                        matched_prev_removed += 1;
                        scratch.removed.push(k.clone());
                    }
                }
            }
        }
        if matched_prev_removed < removed_base {
            overlay_changed = true;
            for (k, base_entry) in base.iter() {
                let idx = base_entry.index;
                let word = idx >> 6;
                let bit = 1u64 << (idx & 63);
                if scratch.seen[word] & bit == 0 {
                    scratch.removed.push(k.clone());
                    if scratch.removed.len() == removed_base {
                        break;
                    }
                }
            }
        }
    }

    if seen_ov.count_ones() as usize != prev_ov_len {
        overlay_changed = true;
    }
    if overlay_changed {
        Diff::Overlay {
            has_base_override: next_has_base_override,
            has_base_removal: next_has_base_removal,
        }
    } else {
        Diff::Unchanged
    }
}

/// Builds a new parent map with exact capacity and last-write-wins semantics on duplicate IDs.
fn build(sessions: &[SessionInfo]) -> KnownParents {
    let mut map: ParentsMap = HashMap::with_capacity(sessions.len());
    for info in sessions {
        let next_idx = map.len();
        match map.entry(info.id.clone()) {
            Entry::Occupied(mut e) => e.get_mut().parent = info.parent.clone(),
            Entry::Vacant(e) => {
                e.insert(BaseEntry { index: next_idx, parent: info.parent.clone() });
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

pub(super) async fn fetch_chain(
    server: &opencode_kit::client::Server,
    sid: &str,
    cache: &Mutex<super::router::ParentCache>,
) {
    let ep = server.endpoint_key();
    let mut cur = sid.to_owned();
    for _ in 0..8 {
        let key = (ep.clone(), cur.clone());
        let cached = super::lock(cache).get(&key).cloned();
        if let Some(cached) = cached {
            match cached {
                Some(next) => {
                    cur = next;
                    continue;
                }
                None => break,
            }
        }
        let Ok(v) = server.get_timeout(&format!("/api/session/{cur}"), std::time::Duration::from_millis(750)).await else {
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
