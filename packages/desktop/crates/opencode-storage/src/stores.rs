//! The typed views over [`Storage`]: every read from memory, every write queued.

use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::cache::{ColdRead, Doc, Lookup, PostLoadGuard};
use crate::{Cmd, Loaded, Storage, WindowFrame};

/// Outcome of an atomic compare-and-set claim on a `state` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateClaim {
    /// Claim won; committed in backing storage (SQLite) and resident in memory.
    Claimed,
    /// Predicate declined the claim; carries the existing committed value (if any).
    Rejected(Option<Arc<str>>),
    /// Target namespace is not loaded yet or backing storage is unavailable.
    Unavailable,
}

/// Namespaced key-value state (`state(name, key, value)`), as Desktop's `platform.storage(name)`.
/// Values are JSON text.
pub struct StateStore<'a> {
    pub(crate) storage: &'a Storage,
}

impl StateStore<'_> {
    pub fn get(&self, name: &str, key: &str) -> Lookup {
        let lookup = self.storage.cache().get(name, key);
        let read_cold = crate::cache::is_cold_boot_row(name, key)
            || (cfg!(target_arch = "wasm32") && crate::cache::is_launch_boot_row(name, key));
        if matches!(lookup, Lookup::Pending) && read_cold {
            #[cfg(not(target_arch = "wasm32"))]
            if std::thread::current().name() == Some(crate::WRITER_THREAD) {
                return Lookup::Pending;
            }
            return match self.storage.read_state_cold(name, key) {
                ColdRead::Present(v) => Lookup::Ready(Some(v)),
                ColdRead::Absent => Lookup::Ready(None),
                ColdRead::Unavailable => Lookup::Pending,
            };
        }
        lookup
    }

    /// The value as text; none when absent or not loaded yet.
    pub fn text(&self, name: &str, key: &str) -> Option<Arc<str>> {
        match self.get(name, key) {
            Lookup::Ready(v) => v,
            Lookup::Pending => None,
        }
    }

    /// Reads the latest committed backing-storage value directly (bypassing the in-memory cache so
    /// concurrent browser tabs observe each other's `localStorage` writes), falling back to
    /// [`Self::text`] when backing storage is unavailable.
    pub fn text_fresh(&self, name: &str, key: &str) -> Option<Arc<str>> {
        match self.storage.read_state_cold(name, key) {
            ColdRead::Present(v) => {
                #[cfg(target_arch = "wasm32")]
                if !crate::cache::is_cold_boot_row(name, key) {
                    let mut cache = self.storage.cache();
                    if !matches!(cache.get(name, key), Lookup::Ready(Some(ref cur)) if *cur == v) {
                        cache.set(name, key.to_owned(), Some(v.clone()));
                    }
                }
                Some(v)
            }
            ColdRead::Absent => {
                #[cfg(target_arch = "wasm32")]
                {
                    let mut cache = self.storage.cache();
                    if matches!(cache.get(name, key), Lookup::Ready(Some(_))) {
                        cache.set(name, key.to_owned(), None);
                    }
                }
                None
            }
            ColdRead::Unavailable => self.text(name, key),
        }
    }

    /// Reads one row's text: from memory when present, or synchronously from backing storage when
    /// a cold row is [`crate::cache::StateVal::Stored`] (or unloaded). Distinguishes confirmed
    /// absence from writer timeout/offline. Intended for background worker threads.
    pub fn read_cold(&self, name: &str, key: &str) -> ColdRead {
        let lookup = self.storage.cache().get(name, key);
        match lookup {
            Lookup::Ready(Some(v)) => ColdRead::Present(v),
            Lookup::Ready(None) => ColdRead::Absent,
            Lookup::Pending => self.storage.read_state_cold(name, key),
        }
    }

    /// The value parsed; none when absent, not loaded yet, or another shape.
    pub fn json<T: DeserializeOwned>(&self, name: &str, key: &str) -> Option<T> {
        serde_json::from_str(&self.text(name, key)?).ok()
    }

    /// Sets a value (JSON text) and returns the namespace's new revision.
    pub fn set(&self, name: &str, key: &str, value: impl Into<Arc<str>>) -> u64 {
        self.put(name, key, Some(value.into()))
    }

    pub fn set_json<T: Serialize + ?Sized>(&self, name: &str, key: &str, value: &T) -> u64 {
        self.set(name, key, serde_json::to_string(value).unwrap_or_else(|_| "null".into()))
    }

    pub fn delete(&self, name: &str, key: &str) -> u64 {
        self.put(name, key, None)
    }

    /// Atomically claims `(name, key)` when `can_claim` accepts its current value.
    /// On SQLite-backed storage this runs a synchronous `BEGIN IMMEDIATE` compare-and-set
    /// (`INSERT OR IGNORE` / `UPDATE ... WHERE value = ?`, checking `changes == 1`) so sibling
    /// windows and separate OS processes serialize atomically; in-memory/web falls back to cache.
    pub fn try_claim(
        &self,
        name: &str,
        key: &str,
        claim_value: impl Into<Arc<str>>,
        can_claim: impl FnOnce(Option<&str>) -> bool + Send + 'static,
    ) -> StateClaim {
        let claim_value = claim_value.into();
        #[cfg(not(target_arch = "wasm32"))]
        if self.storage.has_backing() {
            return self.storage.claim_state_sync(name, key, claim_value, Box::new(can_claim));
        }
        let mut cache = self.storage.cache();
        let current = match cache.get(name, key) {
            Lookup::Ready(v) => v,
            Lookup::Pending => return StateClaim::Unavailable,
        };
        if !can_claim(current.as_deref()) {
            return StateClaim::Rejected(current);
        }
        cache.set(name, key.to_owned(), Some(claim_value.clone()));
        let seq = if self.storage.tracks_dirty_state()
            && (crate::is_lazy_plugin_namespace(name)
                || crate::cache::is_cold_boot_row(name, key)
                || crate::cache::is_launch_boot_row(name, key))
        {
            cache.mark_state_dirty(name, key)
        } else {
            0
        };
        self.storage.send(Cmd::State {
            name: name.to_owned(),
            key: key.to_owned(),
            value: Some(claim_value),
            seq,
        });
        drop(cache);
        self.storage.commit_soon();
        StateClaim::Claimed
    }

    /// Atomically deletes `(name, key)` only if its committed value still matches `expected`.
    /// Runs a synchronous SQLite `DELETE ... WHERE value = ?` (`changes == 1`) inside
    /// `BEGIN IMMEDIATE` when backed by SQLite; falls back to the cache lock for memory/web.
    pub fn release_claim(&self, name: &str, key: &str, expected: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.storage.has_backing() {
            return self.storage.release_state_claim_sync(name, key, expected);
        }
        let mut cache = self.storage.cache();
        match cache.get(name, key) {
            Lookup::Ready(Some(cur)) if cur.as_ref() == expected => {}
            _ => return false,
        }
        cache.set(name, key.to_owned(), None);
        let seq = if self.storage.tracks_dirty_state()
            && (crate::is_lazy_plugin_namespace(name)
                || crate::cache::is_cold_boot_row(name, key)
                || crate::cache::is_launch_boot_row(name, key))
        {
            cache.mark_state_dirty(name, key)
        } else {
            0
        };
        self.storage.send(Cmd::State {
            name: name.to_owned(),
            key: key.to_owned(),
            value: None,
            seq,
        });
        drop(cache);
        self.storage.commit_soon();
        true
    }

    fn put(&self, name: &str, key: &str, value: Option<Arc<str>>) -> u64 {
        let mut cache = self.storage.cache();
        if matches!(cache.get(name, key), Lookup::Ready(ref v) if *v == value)
            || value.as_deref().is_some_and(|v| cache.is_stored_state_unchanged(name, key, v))
        {
            return cache.state.get(name).map_or(0, crate::cache::Namespace::revision);
        }
        let revision = cache.set(name, key.to_owned(), value.clone());
        let seq = if self.storage.tracks_dirty_state()
            && (crate::is_lazy_plugin_namespace(name)
                || crate::cache::is_cold_boot_row(name, key)
                || crate::cache::is_launch_boot_row(name, key))
        {
            cache.mark_state_dirty(name, key)
        } else {
            0
        };
        // Enqueue while holding the cache lock so concurrent writers' seq and Cmd order match.
        self.storage.send(Cmd::State { name: name.to_owned(), key: key.to_owned(), value, seq });
        revision
    }

    /// Every stored key of `name` (including cold [`crate::cache::StateVal::Stored`] rows) without
    /// reading or cloning values; none until a lazy namespace is loaded ([`StateStore::load`]).
    pub fn keys(&self, name: &str) -> Option<Vec<String>> {
        self.storage.cache().keys(name)
    }

    /// Every row of `name` when all values are resident; none while unloaded or if cold rows were
    /// evicted to [`crate::cache::StateVal::Stored`].
    pub fn items(&self, name: &str) -> Option<Vec<(String, Arc<str>)>> {
        let mut cache = self.storage.cache();
        let res = cache.items(name);
        if res.is_some() && crate::is_lazy_plugin_namespace(name) {
            cache.note_state_items_read(name);
        }
        res
    }

    /// Removes every row of `name` (a window closed for good).
    pub fn clear(&self, name: &str) -> u64 {
        let mut cache = self.storage.cache();
        let revision = cache.clear(name);
        self.storage.send(Cmd::ClearState { name: name.to_owned() });
        revision
    }

    /// The namespace's revision: it grows with every write, so a window compares it to the one
    /// it last read.
    pub fn revision(&self, name: &str) -> u64 {
        self.storage.cache().state.get(name).map_or(0, crate::cache::Namespace::revision)
    }

    /// Whether `name`'s key index is in memory in full.
    pub fn is_loaded(&self, name: &str) -> bool {
        self.storage.cache().is_loaded(name)
    }

    /// Whether `name` is loaded with one or more cold rows evicted to [`crate::cache::StateVal::Stored`].
    pub fn has_evicted(&self, name: &str) -> bool {
        self.storage.cache().has_evicted_state(name)
    }

    /// Whether a `LoadState` request for `name` is currently in flight.
    pub fn is_loading(&self, name: &str) -> bool {
        self.storage.cache().is_loading_state(name)
    }

    /// Loads lazy namespaces (or rehydrates evicted cold rows) on the storage thread; `done` runs
    /// there once they're in memory. Deduplicates in-flight loads and pins requested lazy plugin
    /// namespaces across `done()` so a concurrent `trim_cold` cannot race with the callback.
    pub fn load(&self, names: &[&str], done: Option<Loaded>) {
        let mut to_load = Vec::new();
        let mut lazy_ready = Vec::new();
        let mut any_in_flight = false;
        let has_done = done.is_some();
        {
            let mut cache = self.storage.cache();
            for &n in names {
                if cache.needs_load(n) {
                    if cache.is_loading_state(n) {
                        any_in_flight = true;
                        if has_done && crate::is_lazy_plugin_namespace(n) {
                            to_load.push(n.to_owned());
                        }
                    } else {
                        cache.loading_state.insert(n.to_owned());
                        to_load.push(n.to_owned());
                    }
                } else if has_done && crate::is_lazy_plugin_namespace(n) {
                    lazy_ready.push(n.to_owned());
                }
            }
            if to_load.is_empty() && !any_in_flight {
                for n in &lazy_ready {
                    cache.pin_state_load(n, PostLoadGuard::None);
                }
            }
        }
        if to_load.is_empty() {
            if !any_in_flight {
                if let Some(done) = done {
                    done();
                }
                if !lazy_ready.is_empty() {
                    let mut cache = self.storage.cache();
                    for n in &lazy_ready {
                        cache.finish_state_load(n);
                    }
                }
            } else if let Some(done) = done {
                // Attach callback behind the already-in-flight LoadState on the storage queue.
                self.storage.send(Cmd::LoadState { names: lazy_ready, done: Some(done) });
            }
            return;
        }
        to_load.extend(lazy_ready);
        self.storage.send(Cmd::LoadState { names: to_load, done });
    }
}

/// Drafts and prompt history (`document(key, value)`), with long strings kept as text chunks in
/// `blob`, and binary attachments by content hash.
pub struct DocumentStore<'a> {
    pub(crate) storage: &'a Storage,
}

impl DocumentStore<'_> {
    /// The document's JSON text, its chunks put back.
    pub fn get(&self, key: &str) -> Lookup {
        let mut cache = self.storage.cache();
        match cache.docs.get(key).cloned() {
            Some(Doc::Present(v)) => {
                cache.note_doc_read(key);
                Lookup::Ready(Some(v))
            }
            Some(Doc::Stored) => Lookup::Pending,
            Some(Doc::Absent) => Lookup::Ready(None),
            None if cache.docs_index == crate::cache::DocsIndex::Loading => Lookup::Pending,
            None => Lookup::Ready(None),
        }
    }

    pub fn json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        match self.get(key) {
            Lookup::Ready(Some(v)) => serde_json::from_str(&v).ok(),
            _ => None,
        }
    }

    /// Sets (`Some`) or removes a document. Long strings are split into chunks on the storage
    /// thread, never on the caller's.
    pub fn set(&self, key: &str, value: Option<String>) {
        self.set_rev(key, value, 0);
    }

    /// [`DocumentStore::set`] for a draft the journal recorded at revision `rev`
    /// ([`crate::journal::record`]): the database keeps the revision with it. Returns `true` when
    /// the document changed and a write was queued.
    pub fn set_rev(&self, key: &str, value: Option<String>, rev: u64) -> bool {
        let mut cache = self.storage.cache();
        let same = match (cache.docs.get(key), &value) {
            (Some(Doc::Present(old)), Some(new)) => **old == **new,
            (None | Some(Doc::Absent), None) => true,
            _ => false,
        };
        if same {
            return false;
        }
        let value: Option<Arc<str>> = value.map(Into::into);
        match &value {
            Some(v) => { cache.docs.insert(key.to_owned(), Doc::Present(v.clone())); }
            None if cache.docs_index == crate::cache::DocsIndex::Loading => {
                cache.docs.insert(key.to_owned(), Doc::Absent);
            }
            None => { cache.docs.remove(key); }
        };
        let seq = if self.storage.tracks_dirty_docs() { cache.mark_doc_dirty(key) } else { 0 };
        #[cfg(target_arch = "wasm32")]
        let _ = rev;
        // Enqueue while holding the cache lock so concurrent writers' seq and Cmd order match.
        self.storage.send(Cmd::Doc {
            key: key.to_owned(),
            value,
            #[cfg(not(target_arch = "wasm32"))]
            rev,
            seq,
        });
        true
    }

    /// The keys stored under `prefix` (what's in memory and what waits on disk).
    pub fn keys(&self, prefix: &str) -> Vec<String> {
        let mut keys: Vec<String> = self
            .storage
            .cache()
            .docs
            .iter()
            .filter(|(k, v)| !matches!(v, Doc::Absent) && k.starts_with(prefix))
            .map(|(k, _)| k.clone())
            .collect();
        // Map keys are unique, so an unstable sort gives the same order without its scratch buffer.
        keys.sort_unstable();
        keys
    }

    /// Loads documents on the storage thread; `done` runs there once they're in memory.
    pub fn load(&self, keys: &[&str], done: Option<Loaded>) {
        let keys: Vec<String> = keys.iter().filter(|k| matches!(self.get(k), Lookup::Pending)).map(|k| (*k).to_owned()).collect();
        if keys.is_empty() {
            if let Some(done) = done {
                done();
            }
            return;
        }
        self.storage.send(Cmd::LoadDocs { keys, done });
    }

    /// Stores binary bytes by their SHA-256 and returns the id. Hashing runs on the caller's
    /// thread: call it from a worker for a large file.
    pub fn put_blob(&self, data: Arc<[u8]>) -> String {
        let id = crate::chunk::blob_id(&data);
        self.storage.send(Cmd::Blob { id: id.clone(), data });
        id
    }

    /// Reads a blob on the storage thread.
    pub fn get_blob(&self, id: &str, done: Box<dyn FnOnce(Option<Vec<u8>>) + Send>) {
        self.storage.send(Cmd::GetBlob { id: id.to_owned(), done });
    }
}

/// Each window's frame (`window_state`), read before its window opens.
pub struct WindowStore<'a> {
    pub(crate) storage: &'a Storage,
}

impl WindowStore<'_> {
    pub fn frame(&self, id: &str) -> Option<WindowFrame> {
        self.storage.cache().windows.get(id).copied()
    }

    /// Records the frame (coalesced for 2 s). Call it when a move or resize settles and on close.
    /// Returns `true` when the frame changed and a write was queued.
    pub fn set_frame(&self, id: &str, frame: WindowFrame) -> bool {
        if self.storage.cache().windows.insert(id.to_owned(), frame) == Some(frame) {
            return false;
        }
        self.storage.send(Cmd::Window { id: id.to_owned(), frame: Some(frame) });
        true
    }

    /// The window ids saved at the last quit (`opencode.settings` `windowIds`), in order.
    pub fn ids(&self) -> Option<Vec<String>> {
        self.storage.state().json::<Vec<String>>("opencode.settings", "windowIds").map(|ids| ids.into_iter().filter(|id| !id.is_empty()).collect())
    }

    pub fn save_ids(&self, ids: &[String]) {
        self.storage.state().set_json("opencode.settings", "windowIds", ids);
    }

    /// The id of every window that has rows of its own (`opencode.window.<id>.dat`), in the
    /// saved list or not, in id order.
    pub fn stored(&self) -> Vec<String> {
        let cache = self.storage.cache();
        let mut ids: Vec<String> = cache
            .state
            .iter()
            .filter(|(_, ns)| matches!(ns, crate::cache::Namespace::Loaded { rows, .. } if !rows.is_empty()))
            .filter_map(|(name, _)| Some(name.strip_prefix("opencode.window.")?.strip_suffix(".dat")?.to_owned()))
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Window `id` closed for good while others stay: its frame, state and drafts go
    /// (Desktop's `registry.closed`).
    pub fn forget(&self, id: &str) {
        let name = crate::window_namespace(id);
        let drafts = self.storage.documents().keys(&format!("{name}:"));
        #[cfg(not(target_arch = "wasm32"))]
        crate::native::journal::forget_window(&name);
        self.storage.cache().windows.remove(id);
        self.storage.send(Cmd::Window { id: id.to_owned(), frame: None });
        self.storage.state().clear(&name);
        for key in drafts {
            self.storage.documents().set(&key, None);
        }
    }
}

/// What the first screen of a session draws (its latest visible messages, in the timeline's own
/// encoding), per `(server, session)`. The app keeps it current; the active tab of each window
/// goes into the boot record, so the first frame draws real messages before anything else loads.
pub struct PreviewStore<'a> {
    pub(crate) storage: &'a Storage,
}

impl PreviewStore<'_> {
    /// Sets (`Some((updated_at, bytes))`) or removes a session's preview (5 s; unchanged bytes
    /// write nothing even when `updated_at` advances).
    pub fn set(&self, server: &str, session: &str, value: Option<(i64, Arc<[u8]>)>) {
        let key = (server.to_owned(), session.to_owned());
        let sum = value.as_ref().map(|(at, data)| (*at, twox_hash::XxHash3_64::oneshot(data)));
        {
            let mut cache = self.storage.cache();
            if let Some((_, hash)) = sum
                && cache.preview_sums.get(&key).map(|(_, h)| *h) == Some(hash)
            {
                return;
            }
            match sum {
                Some(s) => cache.preview_sums.insert(key, s),
                None => cache.preview_sums.remove(&key),
            };
        }
        self.storage.send(Cmd::Preview { server: server.to_owned(), session: session.to_owned(), value });
    }

    /// Reads a session's preview on the storage thread.
    pub fn get(&self, server: &str, session: &str, done: crate::PreviewRead) {
        self.storage.send(Cmd::GetPreview { server: server.to_owned(), session: session.to_owned(), done });
    }
}

/// Discardable caches of computed inputs (compiled bytecode, shaped runs), by key and version.
/// Never read by the first frame's path: a row it can use is read on the open's thread instead
/// (`StorageConfig::early_cache`). A version other than the stored one reads as absent.
pub struct CacheStore<'a> {
    pub(crate) storage: &'a Storage,
}

impl CacheStore<'_> {
    pub fn put(&self, key: &str, version: i64, data: Arc<[u8]>) {
        self.put_inner(key, version, data);
    }

    /// Like [`Self::put`], accepting an owned `Vec<u8>` so an unchanged row skips the `Arc<[u8]>`
    /// copy altogether.
    pub fn put_vec(&self, key: &str, version: i64, data: Vec<u8>) {
        self.put_inner(key, version, data);
    }

    fn put_inner(&self, key: &str, version: i64, data: impl AsRef<[u8]> + Into<Arc<[u8]>>) {
        let sum = (version, twox_hash::XxHash3_64::oneshot(data.as_ref()));
        {
            let mut cache = self.storage.cache();
            if cache.cache_sums.get(key) == Some(&sum) {
                return;
            }
            cache.cache_sums.insert(key.to_owned(), sum);
        }
        self.storage.send(Cmd::Cache { key: key.to_owned(), value: Some((version, data.into())) });
    }

    pub fn discard(&self, key: &str) {
        self.storage.cache().cache_sums.remove(key);
        self.storage.send(Cmd::Cache { key: key.to_owned(), value: None });
    }

    /// Reads `key` at `version` on the storage thread.
    pub fn get(&self, key: &str, version: i64, done: Box<dyn FnOnce(Option<Vec<u8>>) + Send>) {
        self.get_range(key, version..=version, done);
    }

    /// Reads `key` when its stored version lies within `versions` on the storage thread.
    pub fn get_range(&self, key: &str, versions: std::ops::RangeInclusive<i64>, done: Box<dyn FnOnce(Option<Vec<u8>>) + Send>) {
        self.storage.send(Cmd::GetCache { key: key.to_owned(), min_version: *versions.start(), max_version: *versions.end(), done });
    }
}
