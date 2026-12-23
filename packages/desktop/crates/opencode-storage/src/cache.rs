//! The in-memory copy every read hits: hydrated once at open for what the first frame draws,
//! filled on the storage thread for the rest. A write updates it at once and bumps its
//! namespace's revision, so sibling windows see it on their next poll with no disk round trip.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::model::{OutboxRow, WindowFrame};

mod bytes;
mod trim;

/// Whether `(name, key)` is a large boot-only row evictable to [`StateVal::Stored`] once clean
/// (keeping `opencode.window.*.dat` resident so window-close snapshots never block the UI thread).
pub(crate) fn is_cold_boot_row(name: &str, key: &str) -> bool {
    (name == "rune.dev" && key == "plugins.contributions")
        || (name == "opencode.global.dat"
            && (key == "legacy"
                || key == "rune.launch.list"
                || key.starts_with("rune.launch.list.")
                || key == "rune.launch.catalog"
                || key.starts_with("rune.launch.catalog.")))
}

/// Whether `(name, key)` is a consumed launch first-screen row (`rune.launch.*` in
/// `opencode.global.dat`): stays eager in `BootPacket` at startup (including on `wasm32`), then
/// evicts to [`StateVal::Stored`] after post-boot reads complete. On native, late reads of an
/// evicted launch row return `Lookup::Pending` without blocking a second window's UI thread on
/// SQLite; on `wasm32`, `localStorage` re-reads are synchronous and instant.
pub(crate) fn is_launch_boot_row(name: &str, key: &str) -> bool {
    name == "opencode.global.dat"
        && (matches!(key, "rune.launch.list" | "rune.launch.catalog" | "rune.launch.gutters")
            || key.starts_with("rune.launch.list.")
            || key.starts_with("rune.launch.catalog."))
}

/// A `state` row's value in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StateVal {
    Present(Arc<str>),
    /// Evicted cold value (lazy plugin namespace or hydration-only boot row): its key stays
    /// resident in `Namespace::Loaded` while its JSON text lives on backing storage.
    Stored,
}

/// A `state` namespace in memory.
#[derive(Debug)]
pub(crate) enum Namespace {
    /// Every stored row's key is here (and its value, unless a cold lazy plugin row was evicted
    /// to [`StateVal::Stored`]).
    Loaded { rows: BTreeMap<String, StateVal>, revision: u64 },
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
                    Some(v) => rows.insert(key, StateVal::Present(v)),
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
    /// Deleted while `DocsIndex::Loading`: prevents `index_documents` from resurrecting a buffered
    /// delete as `Doc::Stored`; pruned once `DocsIndex::Ready`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Absent,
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

/// Guard state entered once the last in-flight `LoadState` pin on a lazy plugin namespace releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PostLoadGuard {
    /// Already consumed; evictable on the next `trim_cold`.
    None,
    /// Rehydrated for a late single-row read; kept for one `trim_cold` pass.
    JustLoaded,
    /// Freshly loaded; kept across `trim_cold` passes until the first `items()` consumer reads it.
    AwaitingItems,
}

impl PostLoadGuard {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::AwaitingItems, _) | (_, Self::AwaitingItems) => Self::AwaitingItems,
            (Self::JustLoaded, _) | (_, Self::JustLoaded) => Self::JustLoaded,
            (Self::None, Self::None) => Self::None,
        }
    }
}

/// Explicit eviction guard for lazy plugin namespaces (`is_lazy_plugin_namespace`):
/// keeps initial boot rows resident until `items()` consumes them (never cleared by single-row
/// `get()`), pins across `LoadState` callbacks, and gives late rehydrations a one-pass grace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StateGuard {
    Pinned { count: u32, after: PostLoadGuard },
    AwaitingItems,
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
    /// Monotonic write generation and uncommitted dirty sets guarding [`Self::trim_cold`]:
    /// a document or lazy plugin state row stays pinned until its matching generation commits.
    pub(crate) write_gen: u64,
    pub(crate) dirty_docs: HashMap<String, u64>,
    pub(crate) doc_guards: HashMap<String, DocGuard>,
    pub(crate) dirty_state: HashMap<String, HashMap<String, u64>>,
    pub(crate) state_guards: HashMap<String, StateGuard>,
    /// `(len, xxh3)` digests of cold boot rows evicted to [`StateVal::Stored`], for native
    /// write-behind dedup (omitted on `wasm32` so cross-tab `localStorage` writes are never skipped).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) state_sums: HashMap<String, HashMap<String, (usize, u64)>>,
    /// Lazy namespaces with a `Cmd::LoadState` currently in flight (deduplicates reloads).
    pub(crate) loading_state: HashSet<String>,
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
            Some(Namespace::Loaded { rows, .. }) => match rows.get(key) {
                Some(StateVal::Present(v)) => Lookup::Ready(Some(v.clone())),
                Some(StateVal::Stored) => Lookup::Pending,
                None => Lookup::Ready(None),
            },
            Some(Namespace::Unloaded { written, .. }) => match written.get(key) {
                Some(v) => Lookup::Ready(v.clone()),
                None => Lookup::Pending,
            },
            None if self.complete || crate::is_boot_namespace(name) => Lookup::Ready(None),
            None => Lookup::Pending,
        }
    }

    pub fn set(&mut self, name: &str, key: String, value: Option<Arc<str>>) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        if self.state_sums.get_mut(name).is_some_and(|m| { m.remove(&key); m.is_empty() }) {
            self.state_sums.remove(name);
        }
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

    /// Whether `(name, key)` is currently [`StateVal::Stored`] with a matching `(len, xxh3)`
    /// digest. Always `false` on `wasm32` so cross-tab `localStorage` updates are never skipped.
    pub fn is_stored_state_unchanged(&self, name: &str, key: &str, value: &str) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (name, key, value);
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(Namespace::Loaded { rows, .. }) = self.state.get(name) else { return false };
            matches!(rows.get(key), Some(StateVal::Stored))
                && self.state_sums.get(name).and_then(|m| m.get(key)).is_some_and(|&(len, hash)| {
                    len == value.len() && hash == twox_hash::XxHash3_64::oneshot(value.as_bytes())
                })
        }
    }

    /// Marks document `key` as having an uncommitted write at a fresh monotonic generation.
    pub fn mark_doc_dirty(&mut self, key: &str) -> u64 {
        self.write_gen = self.write_gen.wrapping_add(1).max(1);
        let seq = self.write_gen;
        if let Some(slot) = self.dirty_docs.get_mut(key) {
            *slot = seq;
        } else {
            self.dirty_docs.insert(key.to_owned(), seq);
        }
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
            Some(slot @ DocGuard::JustLoaded) => *slot = DocGuard::Pinned { count: 1, read: false },
            None => { self.doc_guards.insert(key.to_owned(), DocGuard::Pinned { count: 1, read: false }); }
        }
    }

    /// Releases a `LoadDocs` pin: if the callback already read `key`, makes it evictable at once;
    /// otherwise keeps a one-pass `JustLoaded` grace so a woken UI frame reads it reliably.
    pub fn finish_doc_load(&mut self, key: &str) {
        match self.doc_guards.get_mut(key) {
            Some(DocGuard::Pinned { count, .. }) if *count > 1 => *count -= 1,
            Some(DocGuard::Pinned { read: true, .. }) => { self.doc_guards.remove(key); }
            Some(slot @ DocGuard::Pinned { read: false, .. }) => *slot = DocGuard::JustLoaded,
            _ => {}
        }
    }

    /// Notes that a caller read `Doc::Present` for `key`, clearing any `JustLoaded` grace.
    pub fn note_doc_read(&mut self, key: &str) {
        match self.doc_guards.get_mut(key) {
            Some(DocGuard::Pinned { read, .. }) => *read = true,
            Some(DocGuard::JustLoaded) => { self.doc_guards.remove(key); }
            None => {}
        }
    }

    /// Marks state row `(name, key)` as having an uncommitted write at a fresh monotonic
    /// generation so `trim_cold` keeps it `StateVal::Present` until committed.
    pub fn mark_state_dirty(&mut self, name: &str, key: &str) -> u64 {
        self.write_gen = self.write_gen.wrapping_add(1).max(1);
        let seq = self.write_gen;
        if let Some(keys) = self.dirty_state.get_mut(name) {
            if let Some(slot) = keys.get_mut(key) {
                *slot = seq;
            } else {
                keys.insert(key.to_owned(), seq);
            }
        } else {
            self.dirty_state.entry(name.to_owned()).or_default().insert(key.to_owned(), seq);
        }
        seq
    }

    /// Clears the dirty pin for `(name, key)` only if no newer write superseded `seq`.
    pub fn clear_state_dirty(&mut self, name: &str, key: &str, seq: u64) {
        if self.dirty_state.get_mut(name).is_some_and(|keys| {
            if keys.get(key) == Some(&seq) { keys.remove(key); }
            keys.is_empty()
        }) {
            self.dirty_state.remove(name);
        }
    }

    /// Pins lazy plugin namespace `name` while `LoadState` runs its completion callback so
    /// `trim_cold` cannot evict its values before the callback or consumer reads them.
    pub fn pin_state_load(&mut self, name: &str, after: PostLoadGuard) {
        match self.state_guards.get_mut(name) {
            Some(StateGuard::Pinned { count, after: prev }) => { *count = count.saturating_add(1); *prev = prev.merge(after); }
            Some(slot @ StateGuard::AwaitingItems) => *slot = StateGuard::Pinned { count: 1, after: PostLoadGuard::AwaitingItems },
            Some(slot @ StateGuard::JustLoaded) => *slot = StateGuard::Pinned { count: 1, after: PostLoadGuard::JustLoaded.merge(after) },
            None => { self.state_guards.insert(name.to_owned(), StateGuard::Pinned { count: 1, after }); }
        }
    }

    /// Releases a `LoadState` pin, transitioning to `AwaitingItems` / `JustLoaded` or removing it.
    pub fn finish_state_load(&mut self, name: &str) {
        match self.state_guards.get_mut(name) {
            Some(StateGuard::Pinned { count, .. }) if *count > 1 => *count -= 1,
            Some(slot @ StateGuard::Pinned { after: PostLoadGuard::AwaitingItems, .. }) => *slot = StateGuard::AwaitingItems,
            Some(slot @ StateGuard::Pinned { after: PostLoadGuard::JustLoaded, .. }) => *slot = StateGuard::JustLoaded,
            Some(StateGuard::Pinned { after: PostLoadGuard::None, .. }) => { self.state_guards.remove(name); }
            _ => {}
        }
    }

    /// Notes that a caller consumed the full namespace via `items()` (never called from `get()`),
    /// clearing `AwaitingItems` / `JustLoaded` so clean values can be evicted on the next `trim_cold`.
    pub fn note_state_items_read(&mut self, name: &str) {
        match self.state_guards.get_mut(name) {
            Some(StateGuard::Pinned { after, .. }) => *after = PostLoadGuard::None,
            Some(StateGuard::AwaitingItems | StateGuard::JustLoaded) => { self.state_guards.remove(name); }
            None => {}
        }
    }

    /// Authoritative snapshot read from SQLite for `name`: returns `true` on initial hydration
    /// (from `Unloaded`/absent) and `false` when rehydrating an already-`Loaded` namespace.
    /// What was written since open wins; when rehydrating an already-loaded lazy plugin namespace,
    /// `StateVal::Stored` slots present in `rows` fill in while `StateVal::Stored` slots absent
    /// from the authoritative snapshot are pruned so missing keys never loop forever.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn hydrate(&mut self, name: &str, mut rows: BTreeMap<String, Arc<str>>) -> bool {
        let (rows, revision) = match self.state.remove(name) {
            Some(Namespace::Loaded { rows: mut current, revision }) => {
                self.state_sums.remove(name);
                current.retain(|k, slot| match slot {
                    StateVal::Present(_) => true,
                    StateVal::Stored => match rows.remove(k) {
                        Some(v) => {
                            *slot = StateVal::Present(v);
                            true
                        }
                        None => false,
                    },
                });
                self.state.insert(name.to_owned(), Namespace::Loaded { rows: current, revision });
                return false;
            }
            Some(Namespace::Unloaded { written, revision }) => {
                let mut loaded: BTreeMap<String, StateVal> =
                    rows.into_iter().map(|(k, v)| (k, StateVal::Present(v))).collect();
                for (k, v) in written {
                    match v {
                        Some(v) => loaded.insert(k, StateVal::Present(v)),
                        None => loaded.remove(&k),
                    };
                }
                (loaded, revision + 1)
            }
            None => {
                let loaded: BTreeMap<String, StateVal> =
                    rows.into_iter().map(|(k, v)| (k, StateVal::Present(v))).collect();
                (loaded, 1)
            }
        };
        self.state.insert(name.to_owned(), Namespace::Loaded { rows, revision });
        true
    }

    /// Rehydrates evicted `StateVal::Stored` rows on `wasm32` from `localStorage`: fills `found`
    /// entries and removes `absent` entries confirmed missing (`Ok(None)`), leaving `Present`
    /// rows untouched and never deleting entries that failed to read.
    #[cfg(target_arch = "wasm32")]
    pub fn rehydrate_web(&mut self, name: &str, found: BTreeMap<String, Arc<str>>, absent: &[String]) {
        let Some(Namespace::Loaded { rows, .. }) = self.state.get_mut(name) else { return };
        for (k, v) in found {
            if let Some(slot @ StateVal::Stored) = rows.get_mut(&k) {
                *slot = StateVal::Present(v);
            }
        }
        for k in absent {
            if matches!(rows.get(k), Some(StateVal::Stored)) {
                rows.remove(k);
            }
        }
    }

    /// Whether every row key of `name` is in memory.
    pub fn is_loaded(&self, name: &str) -> bool {
        match self.state.get(name) {
            Some(Namespace::Loaded { .. }) => true,
            Some(Namespace::Unloaded { .. }) => false,
            None => self.complete || crate::is_boot_namespace(name),
        }
    }

    /// Whether `name` is loaded with one or more cold rows evicted to [`StateVal::Stored`].
    pub fn has_evicted_state(&self, name: &str) -> bool {
        matches!(
            self.state.get(name),
            Some(Namespace::Loaded { rows, .. }) if rows.values().any(|v| matches!(v, StateVal::Stored))
        )
    }

    /// Whether `name` needs a storage-thread / browser load (unloaded or has evicted rows).
    pub fn needs_load(&self, name: &str) -> bool {
        !self.is_loaded(name) || self.has_evicted_state(name)
    }

    /// Whether a `Cmd::LoadState` for `name` is currently in flight.
    pub fn is_loading_state(&self, name: &str) -> bool {
        self.loading_state.contains(name)
    }

    /// Evicted keys currently in [`StateVal::Stored`] for `name` (used on `wasm32` rehydration).
    #[cfg(target_arch = "wasm32")]
    pub fn evicted_state_keys(&self, name: &str) -> Vec<String> {
        match self.state.get(name) {
            Some(Namespace::Loaded { rows, .. }) => rows
                .iter()
                .filter(|(_, v)| matches!(v, StateVal::Stored))
                .map(|(k, _)| k.clone())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Every stored key of `name` (including cold [`StateVal::Stored`] rows); none while unloaded.
    pub fn keys(&self, name: &str) -> Option<Vec<String>> {
        match self.state.get(name) {
            Some(Namespace::Loaded { rows, .. }) => Some(rows.keys().cloned().collect()),
            Some(Namespace::Unloaded { .. }) => None,
            None if self.complete || crate::is_boot_namespace(name) => Some(Vec::new()),
            None => None,
        }
    }

    /// Every row of `name` when all values are resident in memory; none if unloaded or if any
    /// cold row was evicted to [`StateVal::Stored`].
    pub fn items(&self, name: &str) -> Option<Vec<(String, Arc<str>)>> {
        match self.state.get(name) {
            Some(Namespace::Loaded { rows, .. }) => {
                let mut out = Vec::with_capacity(rows.len());
                for (k, v) in rows {
                    let StateVal::Present(text) = v else { return None };
                    out.push((k.clone(), text.clone()));
                }
                Some(out)
            }
            Some(Namespace::Unloaded { .. }) => None,
            None if self.complete || crate::is_boot_namespace(name) => Some(Vec::new()),
            None => None,
        }
    }

    /// Evicts clean boot-only rows in `opencode.global.dat` (`rune.launch.list*`,
    /// `rune.launch.catalog*`, `legacy`) back to [`StateVal::Stored`] after boot reads.
    pub fn trim_cold_global_boot_rows(&mut self) -> usize {
        const GLOBAL: &str = "opencode.global.dat";
        let Some(Namespace::Loaded { rows, .. }) = self.state.get_mut(GLOBAL) else { return 0 };
        let dirty = self.dirty_state.get(GLOBAL);
        #[cfg(not(target_arch = "wasm32"))]
        let mut existing_sums = self.state_sums.get_mut(GLOBAL);
        #[cfg(not(target_arch = "wasm32"))]
        let mut new_sums = HashMap::new();
        let mut freed = 0usize;
        for (key, val) in rows {
            if !is_cold_boot_row(GLOBAL, key) || dirty.is_some_and(|m| m.contains_key(key)) {
                continue;
            }
            if let StateVal::Present(text) = val {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let sum = (text.len(), twox_hash::XxHash3_64::oneshot(text.as_bytes()));
                    let sums = existing_sums.as_deref_mut().unwrap_or(&mut new_sums);
                    if let Some(slot) = sums.get_mut(key) {
                        *slot = sum;
                    } else {
                        sums.insert(key.clone(), sum);
                    }
                }
                freed = freed.saturating_add(text.len());
                *val = StateVal::Stored;
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !new_sums.is_empty() {
            self.state_sums.insert(GLOBAL.to_owned(), new_sums);
        }
        freed
    }

    pub fn clear(&mut self, name: &str) -> u64 {
        self.dirty_state.remove(name);
        self.state_guards.remove(name);
        #[cfg(not(target_arch = "wasm32"))]
        self.state_sums.remove(name);
        if let Some(ns) = self.state.get_mut(name) {
            let revision = ns.revision() + 1;
            *ns = Namespace::Loaded { rows: BTreeMap::new(), revision };
            return revision;
        }
        self.state.insert(name.to_owned(), Namespace::Loaded { rows: BTreeMap::new(), revision: 1 });
        1
    }

    /// Evicts one clean cold boot row (`name`, `key`) from [`StateVal::Present`] to
    /// [`StateVal::Stored`], caching its `(len, xxh3)` digest on native so subsequent unchanged
    /// writes skip both RAM allocation and SQLite I/O.
    pub fn evict_cold_row(&mut self, name: &str, key: &str) -> usize {
        if (!is_cold_boot_row(name, key) && !is_launch_boot_row(name, key))
            || self.dirty_state.get(name).is_some_and(|m| m.contains_key(key))
        {
            return 0;
        }
        let Some(Namespace::Loaded { rows, .. }) = self.state.get_mut(name) else {
            return 0;
        };
        let Some(val) = rows.get_mut(key) else {
            return 0;
        };
        let StateVal::Present(text) = val else {
            return 0;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let sum = (text.len(), twox_hash::XxHash3_64::oneshot(text.as_bytes()));
            if let Some(sums) = self.state_sums.get_mut(name) {
                if let Some(slot) = sums.get_mut(key) {
                    *slot = sum;
                } else {
                    sums.insert(key.to_owned(), sum);
                }
            } else {
                self.state_sums.entry(name.to_owned()).or_default().insert(key.to_owned(), sum);
            }
        }
        let freed = text.len();
        *val = StateVal::Stored;
        freed
    }
}

/// A read from memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Ready(Option<Arc<str>>),
    /// Stored on disk and not read yet; ask the store to load it.
    Pending,
}

/// Outcome of a single-row cold state read ([`crate::StateStore::read_cold`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColdRead {
    /// The row exists and its JSON text was read from memory or backing storage.
    Present(Arc<str>),
    /// Backing storage confirmed the row does not exist.
    Absent,
    /// Could not confirm presence or absence (writer offline, I/O error, or timeout).
    Unavailable,
}
