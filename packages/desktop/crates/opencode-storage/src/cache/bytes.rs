//! Heap accounting for [`Cache`]: what its namespaces, documents and metadata tables retain.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::{Cache, Doc, Namespace, OutboxCache, StateVal};
use crate::model::{OutboxRow, WindowFrame};

fn rows_bytes(rows: &BTreeMap<String, StateVal>) -> usize {
    rows.iter()
        .map(|(k, v)| {
            std::mem::size_of::<(String, StateVal)>()
                .saturating_add(k.capacity())
                .saturating_add(match v { StateVal::Present(s) => s.len(), StateVal::Stored => 0 })
        })
        .fold(0usize, usize::saturating_add)
}

fn str_map_bytes<V>(map: &HashMap<String, V>) -> usize {
    map.capacity()
        .saturating_mul(std::mem::size_of::<(String, V)>())
        .saturating_add(map.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
}

fn nested_str_map_bytes<V>(map: &HashMap<String, HashMap<String, V>>) -> usize {
    str_map_bytes(map).saturating_add(map.values().fold(0usize, |a, m| a.saturating_add(str_map_bytes(m))))
}

fn str_set_bytes(set: &HashSet<String>) -> usize {
    set.capacity()
        .saturating_mul(std::mem::size_of::<String>())
        .saturating_add(set.iter().fold(0usize, |a, k| a.saturating_add(k.capacity())))
}

impl Cache {
    /// Approximate heap bytes retained by cached namespaces, decoded documents, and metadata tables.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.state.capacity().saturating_mul(std::mem::size_of::<(String, Namespace)>());
        for (name, ns) in &self.state {
            total = total.saturating_add(name.capacity());
            match ns {
                Namespace::Loaded { rows, .. } => {
                    total = total.saturating_add(rows_bytes(rows));
                }
                Namespace::Unloaded { written, .. } => {
                    for (k, v) in written {
                        total = total
                            .saturating_add(std::mem::size_of::<(String, Option<Arc<str>>)>())
                            .saturating_add(k.capacity())
                            .saturating_add(v.as_ref().map_or(0, |s| s.len()));
                    }
                }
            }
        }
        total = total.saturating_add(self.docs.capacity().saturating_mul(std::mem::size_of::<(String, Doc)>()));
        for (k, doc) in &self.docs {
            total = total.saturating_add(k.capacity());
            if let Doc::Present(s) = doc {
                total = total.saturating_add(s.len());
            }
        }
        for k in self.windows.keys() {
            total = total.saturating_add(std::mem::size_of::<(String, WindowFrame)>()).saturating_add(k.capacity());
        }
        for k in self.plugins.keys() {
            total = total.saturating_add(std::mem::size_of::<(String, bool)>()).saturating_add(k.capacity());
        }
        for (k, v) in &self.trust {
            total = total
                .saturating_add(std::mem::size_of::<(String, String)>())
                .saturating_add(k.capacity())
                .saturating_add(v.capacity());
        }
        if let OutboxCache::Loaded(map) = &self.outbox {
            for (k, rows) in map {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(rows.capacity().saturating_mul(std::mem::size_of::<OutboxRow>()));
                for r in rows {
                    total = total
                        .saturating_add(r.server.capacity())
                        .saturating_add(r.id.capacity())
                        .saturating_add(r.session.capacity())
                        .saturating_add(r.state.capacity())
                        .saturating_add(r.operation_json.capacity())
                        .saturating_add(r.draft_json.capacity())
                        .saturating_add(r.prompt_json.as_ref().map_or(0, String::capacity))
                        .saturating_add(r.paths_json.capacity())
                        .saturating_add(r.why.capacity())
                        .saturating_add(r.legacy_json.as_ref().map_or(0, String::capacity));
                }
            }
        }
        total
            .saturating_add(self.preview_sums.capacity().saturating_mul(std::mem::size_of::<((String, String), (i64, u64))>()))
            .saturating_add(self.preview_sums.keys().fold(0usize, |a, (s, id)| a.saturating_add(s.capacity()).saturating_add(id.capacity())))
            .saturating_add(str_map_bytes(&self.cache_sums))
            .saturating_add(str_map_bytes(&self.dirty_docs))
            .saturating_add(str_map_bytes(&self.doc_guards))
            .saturating_add(nested_str_map_bytes(&self.dirty_state))
            .saturating_add(str_map_bytes(&self.state_guards))
            .saturating_add({
                #[cfg(not(target_arch = "wasm32"))]
                { nested_str_map_bytes(&self.state_sums) }
                #[cfg(target_arch = "wasm32")]
                { 0 }
            })
            .saturating_add(str_set_bytes(&self.loading_state))
    }
}
