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

type StagedEntry = (String, usize, CachedBundle);

#[derive(Default)]
pub(super) struct StagedBundles {
    by_server: Vec<(ServerKey, Vec<StagedEntry>)>,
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
            let (prev, count) = self
                .by_server
                .iter()
                .find(|(k, _)| k == key)
                .map_or((false, 0), |(_, entries)| (entries.iter().any(|entry| entry.0 == *id), entries.len()));
            if bytes > MAX_STAGED_BUNDLE_BYTES {
                if prev {
                    self.remove_entry(key, id);
                }
                continue;
            }
            if !prev && count >= MAX_STAGED_BUNDLES_PER_SERVER {
                continue;
            }
            if prev {
                self.remove_entry(key, id);
            }
            while self.total_bytes.saturating_add(bytes) > MAX_STAGED_BUNDLE_BYTES {
                if !self.evict_one(key) {
                    self.total_bytes = 0;
                    break;
                }
            }
            let bundle = (p.entry.revision.clone(), p.found.origin.clone(), p.found.manifest.clone(), p.found.hash.clone());
            let entry = (id.clone(), bytes, bundle);
            if let Some((_, entries)) = self.by_server.iter_mut().find(|(k, _)| k == key) {
                entries.push(entry);
            } else {
                self.by_server.push((key.clone(), vec![entry]));
            }
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            inserted_any = true;
        }
        inserted_any
    }

    pub(super) fn extend_cached(&self, key: &ServerKey, cached: &mut BTreeMap<String, CachedBundle>) {
        if let Some((_, entries)) = self.by_server.iter().find(|(k, _)| k == key) {
            for (k, _, v) in entries {
                cached.insert(k.clone(), v.clone());
            }
        }
    }

    pub(super) fn clear_server(&mut self, key: &ServerKey) {
        if let Some(idx) = self.by_server.iter().position(|(k, _)| k == key) {
            let (_, entries) = self.by_server.swap_remove(idx);
            for (_, sz, _) in entries {
                self.total_bytes = self.total_bytes.saturating_sub(sz);
            }
        }
    }

    pub(super) fn retain_servers(&mut self, mut keep: impl FnMut(&ServerKey) -> bool) {
        if self.by_server.is_empty() {
            return;
        }
        let mut dropped = 0usize;
        self.by_server.retain(|(k, entries)| {
            if keep(k) && !entries.is_empty() {
                true
            } else {
                for (_, sz, _) in entries {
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
        let Some(server_idx) = self.by_server.iter().position(|(k, _)| k == key) else {
            return;
        };
        let entries = &mut self.by_server[server_idx].1;
        if let Some(entry_idx) = entries.iter().position(|entry| entry.0 == id) {
            let (_, sz, _) = entries.swap_remove(entry_idx);
            self.total_bytes = self.total_bytes.saturating_sub(sz);
        }
        if entries.is_empty() {
            self.by_server.swap_remove(server_idx);
        }
    }

    fn evict_one(&mut self, prefer_keep: &ServerKey) -> bool {
        let Some(victim_idx) = self
            .by_server
            .iter()
            .enumerate()
            .min_by(|(_, (a, _)), (_, (b, _))| {
                (a == prefer_keep).cmp(&(b == prefer_keep)).then_with(|| a.cmp(b))
            })
            .map(|(idx, _)| idx)
        else {
            return false;
        };
        let entries = &mut self.by_server[victim_idx].1;
        if let Some(entry_idx) = entries
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.0.cmp(&b.0))
            .map(|(idx, _)| idx)
        {
            let (_, sz, _) = entries.swap_remove(entry_idx);
            self.total_bytes = self.total_bytes.saturating_sub(sz);
        }
        if entries.is_empty() {
            self.by_server.swap_remove(victim_idx);
        }
        true
    }
}
