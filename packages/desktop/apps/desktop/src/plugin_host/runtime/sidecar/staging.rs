//! Bounded global byte-budget cache for uncommitted remote/web GUI plugin bundles.
//!
//! Keeps valid downloaded bundles keyed by `(ServerKey, server_id)` only while a server is actively
//! `Fetching` or `ResyncQueued`, dropping them on commit, `RetryWait`/settlement, endpoint-stamp
//! change, server deactivation, or thread rest/maintenance sweeps.

use std::collections::BTreeMap;

use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::sidecar_gui::SidecarGuiState;
use opencode_plugin_runtime::sources::Origin;

use super::fetch::{CachedBundle, FetchedPackage};

const MAX_STAGED_BUNDLES_PER_SERVER: usize = 64;
const MAX_STAGED_BUNDLE_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn should_stage(state: &SidecarGuiState) -> bool {
    matches!(state, SidecarGuiState::Fetching { .. } | SidecarGuiState::ResyncQueued { .. })
}

fn origin_bytes(origin: &Origin) -> usize {
    match origin {
        Origin::Dir { dir, files } => files.iter().fold(dir.as_os_str().len(), |acc, (p, s)| {
            acc.saturating_add(p.len()).saturating_add(s.len())
        }),
        Origin::Embedded { .. } => 0,
    }
}

fn bundle_bytes(id: &str, rev: &str, origin: &Origin, hash: Option<&str>) -> usize {
    id.len()
        .saturating_add(rev.len())
        .saturating_add(origin_bytes(origin))
        .saturating_add(hash.map_or(0, str::len))
}

#[derive(Default)]
pub(super) struct StagedBundles {
    by_server: BTreeMap<ServerKey, BTreeMap<String, (usize, CachedBundle)>>,
    total_bytes: usize,
}

impl StagedBundles {
    #[cfg(feature = "perf-monitor")]
    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(super) fn stage<'a>(&mut self, key: &ServerKey, iter: impl IntoIterator<Item = &'a FetchedPackage>) -> bool {
        let mut inserted_any = false;
        for p in iter {
            if p.found.error.is_some() || p.entry.revision.is_empty() || p.found.server.is_none() {
                continue;
            }
            let id = &p.entry.server_id;
            let bytes = bundle_bytes(id, &p.entry.revision, &p.found.origin, p.found.hash.as_deref());
            let prev = self.by_server.get(key).and_then(|m| m.get(id)).map(|(sz, _)| *sz);
            if bytes > MAX_STAGED_BUNDLE_BYTES {
                if prev.is_some() {
                    self.remove_entry(key, id);
                }
                continue;
            }
            if prev.is_none() && self.by_server.get(key).map_or(0, BTreeMap::len) >= MAX_STAGED_BUNDLES_PER_SERVER {
                continue;
            }
            if prev.is_some() {
                self.remove_entry(key, id);
            }
            while self.total_bytes.saturating_add(bytes) > MAX_STAGED_BUNDLE_BYTES {
                if !self.evict_one(key) {
                    self.total_bytes = 0;
                    break;
                }
            }
            let bundle = (p.entry.revision.clone(), p.found.origin.clone(), p.found.manifest.clone(), p.found.hash.clone());
            self.by_server.entry(key.clone()).or_default().insert(id.clone(), (bytes, bundle));
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            inserted_any = true;
        }
        inserted_any
    }

    pub(super) fn extend_cached(&self, key: &ServerKey, cached: &mut BTreeMap<String, CachedBundle>) {
        if let Some(map) = self.by_server.get(key) {
            for (k, (_, v)) in map {
                cached.insert(k.clone(), v.clone());
            }
        }
    }

    pub(super) fn clear_server(&mut self, key: &ServerKey) {
        if let Some(map) = self.by_server.remove(key) {
            for (sz, _) in map.into_values() {
                self.total_bytes = self.total_bytes.saturating_sub(sz);
            }
        }
    }

    pub(super) fn retain_servers(&mut self, mut keep: impl FnMut(&ServerKey) -> bool) {
        if self.by_server.is_empty() {
            return;
        }
        let mut dropped = 0usize;
        self.by_server.retain(|k, map| {
            if keep(k) && !map.is_empty() {
                true
            } else {
                for (sz, _) in map.values() {
                    dropped = dropped.saturating_add(*sz);
                }
                false
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(dropped);
    }

    pub(super) fn clear_all(&mut self) {
        if !self.by_server.is_empty() {
            self.by_server.clear();
            self.total_bytes = 0;
        }
    }

    fn remove_entry(&mut self, key: &ServerKey, id: &str) {
        let mut empty = false;
        if let Some(map) = self.by_server.get_mut(key) {
            if let Some((sz, _)) = map.remove(id) {
                self.total_bytes = self.total_bytes.saturating_sub(sz);
            }
            empty = map.is_empty();
        }
        if empty {
            self.by_server.remove(key);
        }
    }

    fn evict_one(&mut self, prefer_keep: &ServerKey) -> bool {
        let Some(victim) = self.by_server.keys().find(|&k| k != prefer_keep).or_else(|| self.by_server.keys().next()).cloned() else {
            return false;
        };
        let mut empty = false;
        if let Some(map) = self.by_server.get_mut(&victim) {
            if let Some((_, (sz, _))) = map.pop_first() {
                self.total_bytes = self.total_bytes.saturating_sub(sz);
            }
            empty = map.is_empty();
        }
        if empty {
            self.by_server.remove(&victim);
        }
        true
    }
}
