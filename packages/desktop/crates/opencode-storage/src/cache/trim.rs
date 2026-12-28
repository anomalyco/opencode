//! Cold eviction for [`Cache`]: clean documents and lazy plugin rows drop to their stored
//! form, bounded dedup tables, and over-allocated maps shrunk at rest.

use std::collections::{HashMap, HashSet};

use super::{Cache, Doc, DocGuard, Namespace, StateGuard, StateVal, is_cold_boot_row, is_launch_boot_row};

/// Soft ceiling on retained `preview_sums` dedup hashes across `trim_cold` passes.
const MAX_PREVIEW_SUMS: usize = 256;
/// Soft ceiling on retained `cache_sums` dedup hashes across `trim_cold` passes.
const MAX_CACHE_SUMS: usize = 256;

fn shrink_map<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    let target = map.len().saturating_mul(2).max(16);
    if map.capacity() > target.saturating_add(16) {
        map.shrink_to(target);
    }
}

fn shrink_set<K: Eq + std::hash::Hash>(set: &mut HashSet<K>) {
    let target = set.len().saturating_mul(2).max(16);
    if set.capacity() > target.saturating_add(16) {
        set.shrink_to(target);
    }
}

impl Cache {
    /// Evicts clean, delivered `Doc::Present` entries to `Doc::Stored` (when `evict_docs`), clean
    /// lazy plugin `StateVal::Present` entries (e.g. `plugin.terminal`), and clean boot-only
    /// `rune.dev`/`plugins.contributions` rows to `StateVal::Stored` (when `evict_state`), keeping
    /// keys resident and preserving uncommitted dirty pins, active load pins, `AwaitingItems` until
    /// first `items()` read, and one `JustLoaded` grace pass. Caps `preview_sums` and `cache_sums`
    /// to `256` entries when `evict_docs` is true, prunes empty forgotten `opencode.window.*`
    /// namespaces, and shrinks over-allocated maps. Loaded `state` namespaces are never downgraded
    /// to `Unloaded`.
    pub fn trim_cold(&mut self, evict_docs: bool, evict_state: bool) -> usize {
        let mut freed = 0usize;
        // Drop empty cleared window namespaces whose window frame was already forgotten.
        let windows = &self.windows;
        self.state.retain(|name, ns| {
            if let Some(wid) = name.strip_prefix("opencode.window.").and_then(|s| s.strip_suffix(".dat"))
                && !windows.contains_key(wid)
                && matches!(ns, Namespace::Loaded { rows, .. } if rows.is_empty())
            {
                freed = freed.saturating_add(name.capacity());
                return false;
            }
            true
        });
        shrink_map(&mut self.state);
        if evict_state {
            for (name, ns) in &mut self.state {
                let Namespace::Loaded { rows, .. } = ns else { continue };
                let lazy = crate::is_lazy_plugin_namespace(name);
                if lazy {
                    match self.state_guards.get(name).copied() {
                        Some(StateGuard::Pinned { .. } | StateGuard::AwaitingItems) => continue,
                        Some(StateGuard::JustLoaded) => { self.state_guards.remove(name); continue; }
                        None => {}
                    }
                } else if !matches!(name.as_str(), "rune.dev" | "opencode.global.dat") {
                    continue;
                }
                let dirty = self.dirty_state.get(name);
                for (key, val) in rows {
                    if (!lazy && !is_cold_boot_row(name, key) && !is_launch_boot_row(name, key))
                        || dirty.is_some_and(|m| m.contains_key(key))
                    {
                        continue;
                    }
                    if let StateVal::Present(text) = val {
                        #[cfg(not(target_arch = "wasm32"))]
                        if !lazy {
                            let sum = (text.len(), twox_hash::XxHash3_64::oneshot(text.as_bytes()));
                            self.state_sums.entry(name.clone()).or_default().insert(key.clone(), sum);
                        }
                        freed = freed.saturating_add(text.len());
                        *val = StateVal::Stored;
                    }
                }
            }
        }
        if evict_docs {
            for (key, doc) in &mut self.docs {
                if self.dirty_docs.contains_key(key) {
                    continue;
                }
                match self.doc_guards.get(key).copied() {
                    Some(DocGuard::Pinned { .. }) => continue,
                    Some(DocGuard::JustLoaded) => {
                        self.doc_guards.remove(key);
                        continue;
                    }
                    None => {}
                }
                if let Doc::Present(text) = doc {
                    freed = freed.saturating_add(text.len());
                    *doc = Doc::Stored;
                }
            }
            shrink_map(&mut self.docs);
            // Bound monotonic dedup hash tables: on native SQLite, `WHERE ... != excluded.data`
            // still skips redundant disk writes if an evicted key is later written unchanged; on
            // `wasm32`, an evicted key falls back to an idempotent IndexedDB `put` on next write.
            if self.preview_sums.len() > MAX_PREVIEW_SUMS {
                let mut times: Vec<i64> = self.preview_sums.values().map(|(at, _)| *at).collect();
                let nth = times.len() - MAX_PREVIEW_SUMS;
                let (_, cutoff_ref, _) = times.select_nth_unstable(nth);
                let cutoff = *cutoff_ref;
                let mut excess = self.preview_sums.len() - MAX_PREVIEW_SUMS;
                self.preview_sums.retain(|(server, session), (at, _)| {
                    if *at < cutoff {
                        freed = freed.saturating_add(server.capacity()).saturating_add(session.capacity());
                        excess = excess.saturating_sub(1);
                        return false;
                    }
                    true
                });
                if excess > 0 {
                    self.preview_sums.retain(|(server, session), (at, _)| {
                        if excess > 0 && *at == cutoff {
                            freed = freed.saturating_add(server.capacity()).saturating_add(session.capacity());
                            excess -= 1;
                            return false;
                        }
                        true
                    });
                }
            }
            if self.cache_sums.len() > MAX_CACHE_SUMS {
                let mut excess = self.cache_sums.len() - MAX_CACHE_SUMS;
                self.cache_sums.retain(|key, _| {
                    if excess > 0 && key.starts_with("rune.copy\n") {
                        freed = freed.saturating_add(key.capacity());
                        excess -= 1;
                        return false;
                    }
                    true
                });
                if excess > 0 {
                    self.cache_sums.retain(|key, _| {
                        if excess > 0 {
                            freed = freed.saturating_add(key.capacity());
                            excess -= 1;
                            return false;
                        }
                        true
                    });
                }
            }
        }
        shrink_map(&mut self.dirty_docs);
        shrink_map(&mut self.doc_guards);
        for keys in self.dirty_state.values_mut() {
            shrink_map(keys);
        }
        shrink_map(&mut self.dirty_state);
        shrink_map(&mut self.state_guards);
        #[cfg(not(target_arch = "wasm32"))]
        {
            for keys in self.state_sums.values_mut() {
                shrink_map(keys);
            }
            shrink_map(&mut self.state_sums);
        }
        shrink_set(&mut self.loading_state);
        shrink_map(&mut self.preview_sums);
        shrink_map(&mut self.cache_sums);
        freed
    }
}
