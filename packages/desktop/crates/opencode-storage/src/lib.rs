//! OpenCode desktop persistence in one place, as Desktop keeps it (`packages/desktop/AGENTS.md:22`,
//! `packages/desktop/src/main/storage/`): one SQLite database per process on native targets,
//! `localStorage` and `IndexedDB` on `wasm32`. Callers never see a path or a file.
//!
//! - **Reads come from memory.** [`Storage::open`] hydrates what the first frame draws in one
//!   read transaction; everything else loads on the storage thread when asked ([`Lookup::Pending`]).
//! - **Writes go behind.** A write updates memory at once and queues a row: `state` and window
//!   frames coalesce for 2 s, documents, previews and caches for 5 s (Desktop's `WriteBehind`,
//!   [`machine::write_behind`]). Outbox admission/updates and plugin enable/trust are Tier 0:
//!   committed with `synchronous = FULL` before their callback runs.
//! - **Flush hooks** ([`Storage::flush`]) land every queued row on hide, close, quit, session
//!   end and update restart; a flush with nothing queued touches nothing.

mod boot_packet;
pub mod cache;
pub mod chunk;
pub mod machine;
pub mod model;
mod outbox;
mod plugins;
mod stores;

/// The draft journal (native: `native::journal`): what the composer has, kept through a kill
/// even while the database's writes wait on a busy disk. A no-op on the web.
pub mod journal {
    #[cfg(not(target_arch = "wasm32"))]
    pub use crate::native::journal::{is_draft_key, latest, record, record_journaled};

    #[cfg(target_arch = "wasm32")]
    pub fn record(_key: &str, _text: Option<&str>) -> u64 {
        0
    }

    #[cfg(target_arch = "wasm32")]
    pub fn record_journaled(_key: &str, _text: Option<&str>) -> (u64, bool) {
        (0, false)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn latest(_key: &str) -> u64 {
        0
    }

    #[cfg(target_arch = "wasm32")]
    pub fn is_draft_key(key: &str) -> bool {
        key.starts_with("opencode.window.") && key.contains(".dat:draft:")
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub mod native;
#[cfg(target_arch = "wasm32")]
pub mod web;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

pub use boot_packet::{BootPacket, BootSource};
pub use cache::{ColdRead, Lookup};
pub use model::{FlushReason, FlushReport, ImportGroup, OutboxAttachment, OutboxRow, WindowFrame};
pub use outbox::{OutboxBuild, OutboxEntry, OutboxLease, OutboxPut, OutboxRead, OutboxStore, OutboxUpdate, acquire_outbox_lease, release_outbox_lease};
pub use plugins::{HOST_KEY_PREFIX, PluginRecord, PluginStore};
pub use stores::{CacheStore, DocumentStore, PreviewStore, StateClaim, StateStore, WindowStore};

/// Why writes to the database fail, while they keep failing: the disk is full, or something else
/// (the error's words). What failed stays in memory and is written again once a write succeeds
/// (the write-behind buffers retry; an outbox row that couldn't be saved is answered as not
/// saved). A failed transaction rolls back whole, so what was saved before stays as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteTrouble {
    DiskFull,
    Failed(String),
}

static TROUBLE: Mutex<Option<WriteTrouble>> = Mutex::new(None);
static TROUBLE_GEN: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "wasm32")]
type TroubleWaker = Arc<dyn Fn() + Send + Sync>;
#[cfg(target_arch = "wasm32")]
static TROUBLE_WAKER: Mutex<Option<TroubleWaker>> = Mutex::new(None);

/// Registers the waker fired when [`write_trouble`] transitions so an idle browser tab updates
/// its save-status toast as soon as a retry settles.
#[cfg(target_arch = "wasm32")]
pub fn on_write_trouble(wake: impl Fn() + Send + Sync + 'static) {
    *TROUBLE_WAKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(wake));
}

/// Monotonic generation bumped whenever [`write_trouble`] transitions.
pub fn write_trouble_generation() -> u64 {
    TROUBLE_GEN.load(Ordering::Acquire)
}

/// The trouble writes are in now: `None` once the last write succeeded.
pub fn write_trouble() -> Option<WriteTrouble> {
    TROUBLE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Whether this process holds the profile (its lease), so may write what else lives beside the
/// database (the crash record, the updater's staging): `None` until the storage's open decides.
/// The browser build has one profile per page: always.
pub fn holds_profile() -> Option<bool> {
    #[cfg(not(target_arch = "wasm32"))]
    return native::lease::holds();
    #[cfg(target_arch = "wasm32")]
    Some(true)
}

/// Waits up to `timeout` for the storage open to decide whether this process holds the profile,
/// returning immediately when already decided. Returns `None` if `timeout` elapses first.
/// The browser build has one profile per page: always `Some(true)`.
#[cfg(not(target_arch = "wasm32"))]
pub fn wait_holds_profile(timeout: std::time::Duration) -> Option<bool> {
    native::lease::wait_holds_profile(timeout)
}

/// Waits up to `timeout` for the storage open to decide whether this process holds the profile,
/// returning immediately when already decided. Returns `None` if `timeout` elapses first.
/// The browser build has one profile per page: always `Some(true)`.
#[cfg(target_arch = "wasm32")]
pub fn wait_holds_profile(_timeout: std::time::Duration) -> Option<bool> {
    Some(true)
}

/// Whether a held first frame (`BootSource::held`) was held for another copy of the app finishing
/// a save, not for another program holding the file.
pub fn held_by_another_copy() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    return native::lease::held_by_copy();
    #[cfg(target_arch = "wasm32")]
    false
}

/// What an open refused for another copy gives as its reason (`BootReport::error`): the app says
/// it in its own words. The browser build never refuses one.
pub const IN_USE: &str = "another copy of OpenCode has this profile open";

/// A write's outcome, for [`write_trouble`]: `error` is the failure's words, `full` when it says
/// the disk is full.
pub(crate) fn note_write(error: Option<(String, bool)>) {
    let next = error.map(|(why, full)| {
        if full {
            WriteTrouble::DiskFull
        } else {
            WriteTrouble::Failed(why)
        }
    });
    let changed = {
        let mut guard = TROUBLE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard != next {
            *guard = next;
            TROUBLE_GEN.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    };
    #[cfg(target_arch = "wasm32")]
    if changed {
        let wake = TROUBLE_WAKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(wake) = wake {
            wake();
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = changed;
}

// The same names on both targets: what differs is behind the backend.
#[cfg(not(target_arch = "wasm32"))]
use native::Backend;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{BootReport, Opening, StorageConfig, count_sqlite_memory, desktop_recent_tabs, sqlite_memory};
#[cfg(target_arch = "wasm32")]
use web::Backend;
#[cfg(target_arch = "wasm32")]
pub use web::{BootReport, Opening, StorageConfig, desktop_recent_tabs};

/// Where the app keeps its state, as the app knows it; each backend takes what it uses. Native:
/// `opencode.sqlite` in `data`, the legacy files there (and the updater's in `updates`) imported
/// for the cut-over `groups`, a fresh profile seeded from Desktop's `official` folders; the old
/// files' server addresses are classified with `sidecar` (the app's own server's). Web: the
/// browser's stores (`sidecar`'s active URL qualifies `"sidecar"` IndexedDB keys so `?server=A`
/// and `?server=B` never collide); the folders mean nothing there.
pub struct AppStorage {
    pub data: Option<std::path::PathBuf>,
    pub updates: Option<std::path::PathBuf>,
    pub official: Vec<std::path::PathBuf>,
    pub sidecar: Vec<String>,
    pub groups: Vec<ImportGroup>,
    /// Wall-clock milliseconds since the epoch.
    pub clock: fn() -> i64,
}

/// A storage failure handed to a Tier 0 callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageError(pub String);

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A Tier 0 write's answer: runs on the storage thread once the row is durable (or failed).
pub type Done = Box<dyn FnOnce(Result<(), StorageError>) + Send>;
/// A session preview read's answer: its `updated_at` and bytes.
pub type PreviewRead = Box<dyn FnOnce(Option<(i64, Vec<u8>)>) + Send>;
/// Runs on the storage thread once a load put its rows in memory: wake the UI with it.
pub type Loaded = Box<dyn FnOnce() + Send>;

/// Thread name of the native storage writer thread (shared with `StateStore::get`'s deadlock guard).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const WRITER_THREAD: &str = "opencode-storage";

/// The `state` namespaces the first frame draws, carried whole in the boot record and hydrated
/// at open: the window list and app settings (`opencode.settings`), the app-wide keys
/// (`opencode.global.dat`), the small plugin namespaces read before the first frame
/// (`plugin.file`, `plugin.browser`, `plugin.updater`), the developer tools' (`rune.dev`), the
/// dormant built-ins' first-use records (`rune.plugins`: what each registered, so its commands
/// are there before it runs; ~19 KB), and
/// every window's tabs, page and panes (`opencode.window.<id>.dat`). The rest (plugin
/// stores, terminal workspaces, the legacy archive) load on the storage thread when asked.
/// Everything here is read before the first frame on every launch: keep it to what that frame
/// draws, and large values out (a record past 64 KiB costs a positioned read per page).
pub const BOOT_NAMESPACES: [&str; 7] = ["opencode.settings", "opencode.global.dat", "plugin.file", "plugin.browser", "plugin.updater", "rune.dev", "rune.plugins"];

pub fn is_boot_namespace(name: &str) -> bool {
    BOOT_NAMESPACES.contains(&name) || name.starts_with("opencode.window.")
}

/// Plugin namespaces loaded lazily after the first frame (never read from the boot record):
/// keeping them out of the plugin slice avoids scanning multi-megabyte terminal buffers on every
/// boot record rebuild and avoids triggering rebuilds/checkpoints on terminal saves.
pub const LAZY_PLUGIN_NAMESPACES: [&str; 1] = ["plugin.terminal"];

pub fn is_lazy_plugin_namespace(name: &str) -> bool {
    LAZY_PLUGIN_NAMESPACES.contains(&name)
}

/// Whether a change to `name`/`key` can change the boot record: a boot namespace's row, or a
/// plugin value its plugin slice may carry (any session's: which sessions show changes too).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn in_boot_record(name: &str, key: &str) -> bool {
    if name.starts_with("opencode.window.") {
        return !boot_packet::LAZY_KEYS.contains(&key);
    }
    is_boot_namespace(name)
        || (name.starts_with("plugin.")
            && !is_lazy_plugin_namespace(name)
            && !key.starts_with(HOST_KEY_PREFIX))
}

/// Every boot namespace's rows, as SQL (the boot record's rebuild and stage B's read).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn boot_state_query() -> &'static str {
    static SQL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SQL.get_or_init(|| {
        let names: Vec<String> = BOOT_NAMESPACES.iter().map(|n| format!("'{n}'")).collect();
        format!("SELECT name, key, value FROM state WHERE name IN ({}) OR (name >= 'opencode.window.' AND name < 'opencode.window/')", names.join(", "))
    })
}

/// A window's `state` namespace (Desktop's `windowStorage`, `persistence/storage.ts:366-370`).
pub fn window_namespace(window_id: &str) -> String {
    let safe: String = window_id.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    format!("opencode.window.{}.dat", if safe.is_empty() { "browser" } else { &safe })
}

/// The document a window's draft for tab `tab_key` (its encoded `TabKey`) is kept under.
pub fn draft_document(window_id: &str, tab_key: &str) -> String {
    format!("{}:draft:{tab_key}", window_namespace(window_id))
}

/// A plugin's own `state` namespace (Desktop's `plugin/storage.ts:31`).
pub fn plugin_namespace(plugin_id: &str) -> String {
    format!("plugin.{plugin_id}")
}

/// The sent-prompt history document (normal and shell lists).
pub const PROMPT_HISTORY_DOCUMENT: &str = "opencode.global.dat:prompt-history.v1";

pub(crate) use outbox::OutboxOp;

/// What the stores send the storage thread (or the web backend).
pub(crate) enum Cmd {
    State { name: String, key: String, value: Option<Arc<str>>, seq: u64 },
    ClearState { name: String },
    #[cfg(not(target_arch = "wasm32"))]
    GetState { name: String, key: String, done: Box<dyn FnOnce(ColdRead) + Send> },
    #[cfg(not(target_arch = "wasm32"))]
    ClaimState {
        name: String,
        key: String,
        value: Arc<str>,
        can_claim: Box<dyn FnOnce(Option<&str>) -> bool + Send>,
        gate: Arc<std::sync::atomic::AtomicU8>,
        done: Box<dyn FnOnce(StateClaim) + Send>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    ReleaseStateClaim {
        name: String,
        key: String,
        expected: String,
        done: Box<dyn FnOnce(bool) + Send>,
    },
    /// `rev`: the draft journal's revision of this text (0 for a document it doesn't record).
    Doc {
        key: String,
        value: Option<Arc<str>>,
        #[cfg(not(target_arch = "wasm32"))]
        rev: u64,
        seq: u64,
    },
    Blob { id: String, data: Arc<[u8]> },
    Window { id: String, frame: Option<WindowFrame> },
    PluginRecord { id: String, record: PluginRecord, done: Option<Done> },
    Outbox { op: OutboxOp, done: Option<Done> },
    LoadState { names: Vec<String>, done: Option<Loaded> },
    LoadDocs { keys: Vec<String>, done: Option<Loaded> },
    LoadOutbox { done: Option<Loaded> },
    GetBlob { id: String, done: Box<dyn FnOnce(Option<Vec<u8>>) + Send> },
    Preview { server: String, session: String, value: Option<(i64, Arc<[u8]>)> },
    GetPreview { server: String, session: String, done: PreviewRead },
    Cache { key: String, value: Option<(i64, Arc<[u8]>)> },
    GetCache { key: String, min_version: i64, max_version: i64, done: Box<dyn FnOnce(Option<Vec<u8>>) + Send> },
    /// Commit the state, document and window rows set so far at the storage thread's next turn.
    CommitSoon,
    /// Release SQLite's idle page-cache memory without starting a parked writer thread.
    #[cfg(not(target_arch = "wasm32"))]
    ShrinkMemory,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const BUFFER_STATE: u8 = 1;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const BUFFER_DOCS: u8 = 2;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const BUFFER_WINDOWS: u8 = 4;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const BUFFER_PREVIEWS: u8 = 8;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const BUFFER_CACHES: u8 = 16;

#[cfg(not(target_arch = "wasm32"))]
impl Cmd {
    /// The write-behind buffer that coalesces this write (`BUFFER_*`), if any: while that buffer's
    /// timer is armed the write waits for it and needs no wake of its own.
    pub(crate) fn buffer(&self) -> u8 {
        match self {
            Cmd::State { .. } => BUFFER_STATE,
            Cmd::Doc { .. } => BUFFER_DOCS,
            Cmd::Window { .. } => BUFFER_WINDOWS,
            Cmd::Preview { .. } => BUFFER_PREVIEWS,
            Cmd::Cache { .. } => BUFFER_CACHES,
            _ => 0,
        }
    }
}

/// The process's storage. Clone it freely: every clone shares one cache and one writer.
#[derive(Clone)]
pub struct Storage {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) cache: Arc<Mutex<cache::Cache>>,
    pub(crate) backend: Backend,
}

impl Storage {
    /// Storage that keeps everything in memory for this run: fixtures, tests, unattended runs.
    pub fn memory() -> Storage {
        let cache = Arc::new(Mutex::new(cache::Cache { complete: true, outbox: cache::OutboxCache::Loaded(Default::default()), ..Default::default() }));
        Storage { inner: Arc::new(Inner { backend: Backend::memory(), cache }) }
    }

    pub(crate) fn from_parts(cache: Arc<Mutex<cache::Cache>>, backend: Backend) -> Storage {
        Storage { inner: Arc::new(Inner { cache, backend }) }
    }

    pub fn state(&self) -> StateStore<'_> {
        StateStore { storage: self }
    }

    pub fn documents(&self) -> DocumentStore<'_> {
        DocumentStore { storage: self }
    }

    pub fn windows(&self) -> WindowStore<'_> {
        WindowStore { storage: self }
    }

    pub fn plugins(&self) -> PluginStore<'_> {
        PluginStore { storage: self }
    }

    pub fn outbox(&self) -> OutboxStore<'_> {
        OutboxStore { storage: self }
    }

    pub fn previews(&self) -> PreviewStore<'_> {
        PreviewStore { storage: self }
    }

    pub fn caches(&self) -> CacheStore<'_> {
        CacheStore { storage: self }
    }

    /// Lands every queued row and waits up to `deadline` for it. Call on window hide, close,
    /// app quit, session end and update restart. Nothing queued: returns at once, touching nothing.
    pub fn flush(&self, reason: FlushReason, deadline: std::time::Duration) -> FlushReport {
        self.inner.backend.flush(reason, deadline)
    }

    /// Starts a non-blocking flush on native targets whose `<db>-handoff` write is deferred until
    /// [`Self::close_with`] drops SQLite, so commit and WAL sync overlap with window teardown
    /// without writing `<db>-handoff` twice. On `wasm32`, forwards immediately to the backend.
    pub fn flush_deferred_async(&self, reason: FlushReason) {
        #[cfg(not(target_arch = "wasm32"))]
        self.inner.backend.flush_deferred_async(reason);
        #[cfg(target_arch = "wasm32")]
        {
            self.inner.backend.flush(reason, std::time::Duration::ZERO);
        }
    }

    /// The kill-safe tier: the state, document and window rows set so far are committed to the
    /// WAL at the storage thread's next turn, rather than when their write-behind timer fires.
    /// Calls made before that turn share one commit. The commit hands the rows to the operating
    /// system without a sync, so they survive the process being killed at any moment after it;
    /// a power cut can still lose what came after the last synced checkpoint. For what the user
    /// just did: a keystroke's draft (once per frame), a tab, panel or window change.
    pub fn commit_soon(&self) {
        self.send(Cmd::CommitSoon);
    }

    /// Whether the document key index is ready (always `true` on native and in-memory storage;
    /// on `wasm32`, `true` once IndexedDB `index_documents` finishes or IDB fails permanently).
    pub fn docs_index_ready(&self) -> bool {
        self.cache().docs_index == cache::DocsIndex::Ready
    }

    /// Invokes `wake` once [`Self::docs_index_ready`] becomes `true` (immediately if ready).
    pub fn on_docs_index_ready(&self, wake: Loaded) {
        #[cfg(target_arch = "wasm32")]
        {
            if self.docs_index_ready() {
                wake();
                return;
            }
            self.inner.backend.on_docs_index_ready(wake);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            wake();
        }
    }

    /// The first frame is on screen: the work that waited for it (removing imported files, the
    /// first-run seed from Desktop's database, the blob sweep's clock) starts on the storage
    /// thread. `done` runs there once a seed put new rows in memory.
    pub fn first_frame_presented(&self, done: Option<Loaded>) {
        self.inner.backend.first_frame(done);
    }

    /// Flushes and stops the writer. The database closes; later writes stay in memory only.
    pub fn close(&self) -> FlushReport {
        self.close_with(FlushReason::Quit)
    }

    /// Flushes with `reason` and stops the writer. On `FlushReason::UpdateRestart`, pending
    /// rows commit and `-wal` syncs durably without a full `TRUNCATE` checkpoint so the file
    /// lock releases immediately for the replacement process.
    pub fn close_with(&self, reason: FlushReason) -> FlushReport {
        let report = self.inner.backend.close_with(reason);
        self.cache().loading_state.clear();
        report
    }

    /// Non-blocking approximate heap bytes held in the in-memory read cache (`0` if contended).
    pub fn cache_estimated_bytes(&self) -> usize {
        self.inner.cache.try_lock().map_or(0, |c| c.estimated_bytes())
    }

    /// Evicts clean, delivered `Doc::Present` entries back to `Doc::Stored`, clean lazy plugin
    /// `StateVal::Present` entries (e.g. `plugin.terminal`), and clean boot-only
    /// `rune.dev`/`plugins.contributions` rows back to `StateVal::Stored` (window namespaces stay
    /// resident so window-close snapshots never block on SQLite), drops empty forgotten window
    /// namespaces, shrinks over-allocated maps, and asynchronously asks a running SQLite writer
    /// thread to release idle page-cache memory. Never downgrades loaded state namespaces to
    /// `Unloaded` and never blocks on SQLite or cache contention.
    pub fn trim_cold(&self) -> usize {
        let evict_docs = self.inner.backend.evictable_docs();
        let evict_state = self.inner.backend.evictable_state();
        let freed = self.inner.cache.try_lock().map_or(0, |mut c| {
            let mut n = c.trim_cold(evict_docs, evict_state);
            if evict_state {
                n = n.saturating_add(c.trim_cold_global_boot_rows());
            }
            n
        });
        if evict_docs {
            self.inner.backend.shrink_memory();
        }
        freed
    }

    /// Evicts one clean cold boot row (`name`, `key`) from the in-memory read cache back to
    /// `StateVal::Stored`, preserving its key and backing storage copy for future launches.
    pub fn evict_cold_state(&self, name: &str, key: &str) -> usize {
        if !self.inner.backend.evictable_state() {
            return 0;
        }
        self.inner.cache.try_lock().map_or(0, |mut c| c.evict_cold_row(name, key))
    }

    pub(crate) fn tracks_dirty_docs(&self) -> bool {
        self.inner.backend.tracks_dirty_docs()
    }

    pub(crate) fn tracks_dirty_state(&self) -> bool {
        self.inner.backend.tracks_dirty_state()
    }

    pub(crate) fn read_state_cold(&self, name: &str, key: &str) -> ColdRead {
        self.inner.backend.read_state_cold(name, key)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_backing(&self) -> bool {
        self.inner.backend.has_backing()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn claim_state_sync(
        &self,
        name: &str,
        key: &str,
        value: Arc<str>,
        can_claim: Box<dyn FnOnce(Option<&str>) -> bool + Send>,
    ) -> StateClaim {
        self.inner.backend.claim_state_sync(name, key, value, can_claim)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn release_state_claim_sync(&self, name: &str, key: &str, expected: &str) -> bool {
        self.inner.backend.release_state_claim_sync(name, key, expected)
    }

    /// Approximate SQLite memory usage in bytes: exact `sqlite3_memory_used()` when
    /// `count_sqlite_memory()` is active on native, otherwise a non-blocking pragma-derived
    /// page-cache estimate (`0` for in-memory or `wasm32` storage).
    pub fn sqlite_memory_bytes(&self) -> usize {
        self.inner.backend.sqlite_memory_bytes()
    }

    pub(crate) fn cache(&self) -> MutexGuard<'_, cache::Cache> {
        self.inner.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn send(&self, cmd: Cmd) {
        self.inner.backend.send(cmd);
    }
}

/// A storage-thread operation executed against the host's [`Storage`] instance (now when open,
/// or queued until storage finishes opening).
pub type StorageOp = Box<dyn FnOnce(&Storage) + Send>;

static RUNNER: std::sync::OnceLock<fn(StorageOp)> = std::sync::OnceLock::new();

/// Registers the host's process-wide [`Storage`] runner. Call once during startup before feature
/// crates queue direct storage operations; subsequent calls are ignored.
pub fn configure_runner(run: fn(StorageOp)) {
    RUNNER.get_or_init(|| run);
}

/// Runs `op` against the host's [`Storage`] (no-op if [`configure_runner`] was not called).
pub fn with_storage(op: StorageOp) {
    if let Some(run) = RUNNER.get() {
        run(op);
    }
}

/// Evicts cold lazy plugin rows, clean `rune.dev`/`plugins.contributions`, and clean hydrated
/// documents from the host's storage read cache via the registered storage runner (no-op if not
/// configured or in-memory).
pub fn trim_cold() {
    with_storage(Box::new(|s| {
        let _ = s.trim_cold();
    }));
}
