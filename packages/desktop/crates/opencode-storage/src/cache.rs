//! The in-memory copy every read hits: hydrated once at open for what the first frame draws,
//! filled on the storage thread for the rest. A write updates it at once and bumps its
//! namespace's revision, so sibling windows see it on their next poll with no disk round trip.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::model::{OutboxRow, WindowFrame};

/// A `state` namespace in memory.
#[derive(Debug)]
pub(crate) enum Namespace {
    /// Every stored row is here.
    Loaded { rows: BTreeMap<String, Arc<str>>, revision: u64 },
    /// Not read yet (a namespace the first frame doesn't draw). `written` holds what was set
    /// (`Some`) or deleted (`None`) since open; a load never overwrites those.
    Unloaded { written: BTreeMap<String, Option<Arc<str>>>, revision: u64 },
}

impl Namespace {
    pub fn revision(&self) -> u64 {
        match self {
            Namespace::Loaded { revision, .. } | Namespace::Unloaded { revision, .. } => *revision,
        }
    }

    fn set(&mut self, key: String, value: Option<Arc<str>>) {
        match self {
            Namespace::Loaded { rows, revision } => {
                match value {
                    Some(v) => rows.insert(key, v),
                    None => rows.remove(&key),
                };
                *revision += 1;
            }
            Namespace::Unloaded { written, revision } => {
                written.insert(key, value);
                *revision += 1;
            }
        }
    }
}

/// A document in memory, decoded (its text chunks put back).
#[derive(Clone, Debug)]
pub(crate) enum Doc {
    Present(Arc<str>),
    /// Stored but not read yet: it loads on the storage thread.
    Stored,
}

/// Explicit eviction guard for freshly loaded documents so `trim_cold` never drops a document
/// while an active `LoadDocs` callback or woken UI frame is about to read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DocGuard {
    /// Protected while `count` in-flight `LoadDocs` callbacks are running; `read` records whether
    /// a callback already consumed the loaded text.
    Pinned { count: u32, read: bool },
    /// Delivered to cache by `LoadDocs` without yet being read by the woken caller; one rest pass
    /// clears this guard instead of evicting immediately.
    JustLoaded,
}

/// What the outbox holds in memory.
#[derive(Debug, Default)]
pub(crate) enum OutboxCache {
    #[default]
    Unloaded,
    Loaded(BTreeMap<String, Vec<OutboxRow>>),
}

#[derive(Debug, Default)]
pub(crate) struct Cache {
    pub state: HashMap<String, Namespace>,
    pub docs: HashMap<String, Doc>,
    pub windows: BTreeMap<String, WindowFrame>,
    pub plugins: BTreeMap<String, bool>,
    pub trust: BTreeMap<String, String>,
    pub outbox: OutboxCache,
    /// What each session preview and cache entry written this run holds (`updated_at` or
    /// version, and xxh3), so writing an unchanged one costs nothing.
    pub preview_sums: HashMap<(String, String), (i64, u64)>,
    pub cache_sums: HashMap<String, (i64, u64)>,
    /// Monotonic write generation and uncommitted document dirty set guarding [`Self::trim_cold`]:
    /// a document stays pinned until its matching generation commits to backing storage.
    pub(crate) write_gen: u64,
    pub(crate) dirty_docs: HashMap<String, u64>,
    pub(crate) doc_guards: HashMap<String, DocGuard>,
    /// Every namespace is in memory: an in-memory store, or a fresh database.
    pub complete: bool,
    /// Whether every stored document's key is known (the web backend learns them once its
    /// database opens): until then an unknown key may still be stored.
    pub docs_index: DocsIndex,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DocsIndex {
    #[default]
    Ready,
    Loading,
}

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

fn rows_bytes(rows: &BTreeMap<String, Arc<str>>) -> usize {
    rows.iter()
        .map(|(k, v)| std::mem::size_of::<(String, Arc<str>)>().saturating_add(k.capacity()).saturating_add(v.len()))
        .fold(0usize, usize::saturating_add)
}

impl Cache {
    /// A namespace the cache has no entry for: a boot namespace was read in full at open (it has
    /// no rows); any other may have rows on disk until loaded.
    fn absent(&self, name: &str) -> Namespace {
        if self.complete || crate::is_boot_namespace(name) {
            return Namespace::Loaded { rows: BTreeMap::new(), revision: 0 };
        }
        Namespace::Unloaded { written: BTreeMap::new(), revision: 0 }
    }

    pub fn get(&self, name: &str, key: &str) -> Lookup {
        match self.state.get(name) {
            Some(Namespace::Loaded { rows, .. }) => Lookup::Ready(rows.get(key).cloned()),
            Some(Namespace::Unloaded { written, .. }) => match written.get(key) {
                Some(v) => Lookup::Ready(v.clone()),
                None => Lookup::Pending,
            },
            None if self.complete || crate::is_boot_namespace(name) => Lookup::Ready(None),
            None => Lookup::Pending,
        }
    }

    pub fn set(&mut self, name: &str, key: String, value: Option<Arc<str>>) -> u64 {
        if let Some(ns) = self.state.get_mut(name) {
            ns.set(key, value);
            return ns.revision();
        }
        let mut fresh = self.absent(name);
        fresh.set(key, value);
        let rev = fresh.revision();
        self.state.insert(name.to_owned(), fresh);
        rev
    }

    /// Marks document `key` as having an uncommitted write at a fresh monotonic generation.
    pub fn mark_doc_dirty(&mut self, key: &str) -> u64 {
        self.write_gen = self.write_gen.wrapping_add(1).max(1);
        let seq = self.write_gen;
        self.dirty_docs.insert(key.to_owned(), seq);
        if matches!(self.doc_guards.get(key), Some(DocGuard::JustLoaded)) {
            self.doc_guards.remove(key);
        }
        seq
    }

    /// Clears the dirty pin for document `key` only if no newer write superseded `seq`.
    pub fn clear_doc_dirty(&mut self, key: &str, seq: u64) {
        if self.dirty_docs.get(key) == Some(&seq) {
            self.dirty_docs.remove(key);
        }
    }

    /// Pins `key` while `LoadDocs` runs its completion callback so `trim_cold` cannot evict it.
    pub fn pin_doc_load(&mut self, key: &str) {
        match self.doc_guards.get_mut(key) {
            Some(DocGuard::Pinned { count, .. }) => *count = count.saturating_add(1),
            Some(slot @ DocGuard::JustLoaded) => {
                *slot = DocGuard::Pinned { count: 1, read: false };
            }
            None => {
                self.doc_guards.insert(key.to_owned(), DocGuard::Pinned { count: 1, read: false });
            }
        }
    }

    /// Releases a `LoadDocs` pin: if the callback already read `key`, makes it evictable at once;
    /// otherwise keeps a one-pass `JustLoaded` grace so a woken UI frame reads it reliably.
    pub fn finish_doc_load(&mut self, key: &str) {
        match self.doc_guards.get_mut(key) {
            Some(DocGuard::Pinned { count, .. }) if *count > 1 => *count -= 1,
            Some(DocGuard::Pinned { read: true, .. }) => {
                self.doc_guards.remove(key);
            }
            Some(slot @ DocGuard::Pinned { read: false, .. }) => {
                *slot = DocGuard::JustLoaded;
            }
            _ => {}
        }
    }

    /// Notes that a caller read `Doc::Present` for `key`, clearing any `JustLoaded` grace.
    pub fn note_doc_read(&mut self, key: &str) {
        match self.doc_guards.get_mut(key) {
            Some(DocGuard::Pinned { read, .. }) => *read = true,
            Some(DocGuard::JustLoaded) => {
                self.doc_guards.remove(key);
            }
            None => {}
        }
    }

    /// Evicts clean, delivered `Doc::Present` entries to `Doc::Stored` (preserving uncommitted
    /// `dirty_docs`, active `LoadDocs` pins, and one grace pass for `JustLoaded` docs), caps
    /// `preview_sums` and `cache_sums` to `256` entries when `evict_docs` is true, prunes empty
    /// forgotten `opencode.window.*` namespaces, and shrinks over-allocated maps. Loaded `state`
    /// namespaces are never downgraded to `Unloaded`.
    pub fn trim_cold(&mut self, evict_docs: bool) -> usize {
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
        shrink_map(&mut self.preview_sums);
        shrink_map(&mut self.cache_sums);
        freed
    }

    /// Rows read from disk for `name`: what was written since open wins.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn hydrate(&mut self, name: &str, mut rows: BTreeMap<String, Arc<str>>) {
        let revision = match self.state.remove(name) {
            Some(Namespace::Loaded { rows: current, revision }) => {
                self.state.insert(name.to_owned(), Namespace::Loaded { rows: current, revision });
                return;
            }
            Some(Namespace::Unloaded { written, revision }) => {
                for (k, v) in written {
                    match v {
                        Some(v) => rows.insert(k, v),
                        None => rows.remove(&k),
                    };
                }
                revision + 1
            }
            None => 1,
        };
        self.state.insert(name.to_owned(), Namespace::Loaded { rows, revision });
    }

    /// Whether every row of `name` is in memory.
    pub fn is_loaded(&self, name: &str) -> bool {
        match self.state.get(name) {
            Some(Namespace::Loaded { .. }) => true,
            Some(Namespace::Unloaded { .. }) => false,
            None => self.complete || crate::is_boot_namespace(name),
        }
    }

    pub fn items(&self, name: &str) -> Option<Vec<(String, Arc<str>)>> {
        match self.state.get(name) {
            Some(Namespace::Loaded { rows, .. }) => Some(rows.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
            Some(Namespace::Unloaded { .. }) => None,
            None if self.complete || crate::is_boot_namespace(name) => Some(Vec::new()),
            None => None,
        }
    }

    pub fn clear(&mut self, name: &str) -> u64 {
        if let Some(ns) = self.state.get_mut(name) {
            let revision = ns.revision() + 1;
            *ns = Namespace::Loaded { rows: BTreeMap::new(), revision };
            return revision;
        }
        self.state.insert(name.to_owned(), Namespace::Loaded { rows: BTreeMap::new(), revision: 1 });
        1
    }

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
            .saturating_add(
                self.preview_sums
                    .keys()
                    .fold(0usize, |a, (s, id)| a.saturating_add(s.capacity()).saturating_add(id.capacity())),
            )
            .saturating_add(self.cache_sums.capacity().saturating_mul(std::mem::size_of::<(String, (i64, u64))>()))
            .saturating_add(self.cache_sums.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            .saturating_add(self.dirty_docs.capacity().saturating_mul(std::mem::size_of::<(String, u64)>()))
            .saturating_add(self.dirty_docs.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            .saturating_add(self.doc_guards.capacity().saturating_mul(std::mem::size_of::<(String, DocGuard)>()))
            .saturating_add(self.doc_guards.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
    }
}

/// A read from memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Ready(Option<Arc<str>>),
    /// Stored on disk and not read yet; ask the store to load it.
    Pending,
}
