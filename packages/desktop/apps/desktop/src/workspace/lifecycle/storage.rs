//! The app's own state in one SQLite database, as Desktop keeps its (`packages/desktop/AGENTS.md:22`,
//! `src/main/storage/index.ts`): `opencode_storage` opens `opencode.sqlite` on its own thread as
//! the first thing `main` does, hands the first frame its state in one read (the boot packet),
//! and from then on every read comes from memory and every write goes behind, coalesced on the
//! storage thread by `opencode_storage`'s write-behind timers (`STATE_MS`/`DOCS_MS`/`WINDOWS_MS`).
//! Unjournaled drafts, draft hand-offs, and forgotten windows still call `Storage::commit_soon`;
//! hide, close, and quit flush explicitly. Nothing here names a file: the web build backs the
//! same calls with browser storage.
//!
//! The open's two stages meet the windows in [`Phase`]: the first frame is built from the boot
//! packet; once the first window has presented, stage B (SQLite itself, the cache of everything
//! else) is joined off the UI thread, writes made meanwhile are handed to it, and every window is
//! woken to take what the packet didn't hold (closed tabs, the other drafts, prompt history).

#[cfg(not(target_arch = "wasm32"))]
mod json_writer;
mod notice;
mod queued;

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::WindowFrame;
use opencode_storage::{AppStorage, BootPacket, FlushReason, ImportGroup, Lookup, Opening, PluginRecord, Storage, StorageConfig};
use rune::Waker;
use serde_json::Value;

pub use self::notice::{Notice, drafts_replayed, seed_deferred, take_notice};
use self::notice::{BootNoticeEvent, Opened, told};
use self::queued::{Queued, StorageTask};

/// Where the open is.
enum Phase {
    /// Nothing opened: a run that keeps its state in memory (headless, fixtures, stories).
    Memory(Storage),
    /// `main` started the open; stage A hasn't been taken yet.
    Opening { opening: Opening },
    /// The first frames are built from `boot`; stage B still runs on the open's thread.
    Booted { boot: Arc<BootPacket>, opening: Opening, queued: Queued },
    /// The first window presented: a helper thread waits for stage B.
    Joining { boot: Arc<BootPacket>, queued: Queued },
    /// Stage B was done when a read the boot packet couldn't answer needed it, before the first
    /// frame: everything reads from it, and what waits for the first frame (the import's file
    /// moves, the seed) still waits. The boot packet stays until then for what the first frame
    /// draws from it alone (the shown sessions' previews).
    Early { storage: Storage, boot: Arc<BootPacket> },
    Ready(Storage),
}

impl Phase {
    fn storage(&self) -> Option<&Storage> {
        match self { Self::Ready(s) | Self::Early { storage: s, .. } | Self::Memory(s) => Some(s), _ => None }
    }

    fn disk_storage(&self) -> Option<&Storage> {
        match self { Self::Ready(s) | Self::Early { storage: s, .. } => Some(s), _ => None }
    }
}

/// What the phase machine asks for.
enum Effect {
    /// Wait for stage B on a thread of its own, then [`Event::Joined`].
    Join(Opening),
    /// Hand the writes made while booting to the storage; with why the database didn't open, when
    /// it didn't. Once the first frame is up ([`Frame::Presented`]), tell the storage and wake every
    /// window.
    Adopt(Storage, Queued, Opened, Frame),
    /// The first frame is up after an early adoption: tell the storage, wake every window.
    Presented(Storage),
}

/// Whether the first frame was presented when the storage was adopted.
enum Frame { Presented, Pending }

enum Event {
    /// A read or write before the first frame wants the packet.
    TakeBoot,
    /// The first window presented its first frame.
    Presented,
    Joined(Storage, Opened),
    /// The join thread failed to spawn or exited without delivering stage B.
    JoinFailed(String),
    /// The app quits: stage B is needed now.
    Quit,
    /// A read the boot packet can't answer: adopt stage B if it's done (never wait for it here).
    Need,
}

/// The developer tools' own namespace (the storybook's folds and widths), in the boot packet.
pub const DEV: &str = "rune.dev";

static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
static READY: Condvar = Condvar::new();

/// Each window's waker, woken once the storage is ready.
static WAKERS: Mutex<Vec<Waker>> = Mutex::new(Vec::new());
/// The boot packet's size and, of it, the plugin values', for the launch trace.
#[cfg(not(target_arch = "wasm32"))]
static BOOT_BYTES: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
/// Set with `Release` once `Effect::Adopt` finishes applying every queued boot write to storage.
#[cfg(not(target_arch = "wasm32"))]
static BOOT_WRITES_DRAINED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn step(phase: Phase, event: Event) -> (Phase, Option<Effect>) {
    match (phase, event) {
        (Phase::Opening { opening }, Event::TakeBoot | Event::Presented) => {
            let boot = Arc::new(opening.boot());
            // The UI thread holds the boot packet (it waited for it here, if it had to).
            rune::marks::mark("storage.boot");
            if boot.source.held() {
                let notice = match boot.source {
                    opencode_storage::BootSource::Checkpoint | opencode_storage::BootSource::Denied if opencode_storage::held_by_another_copy() => Notice::Waiting,
                    opencode_storage::BootSource::Checkpoint => Notice::Checkpoint,
                    _ => Notice::FirstRun,
                };
                told().boot.step(BootNoticeEvent::Held(notice));
            }
            (Phase::Booted { boot, opening, queued: Queued::default() }, None)
        }
        (Phase::Opening { mut opening }, Event::Quit) => match opening.try_storage() {
            Some((storage, report)) => (Phase::Ready(storage.clone()), Some(Effect::Adopt(storage, Queued::default(), Opened::of(report), Frame::Presented))),
            None => (Phase::Joining { boot: Arc::default(), queued: Queued::default() }, Some(Effect::Join(opening))),
        },
        (Phase::Booted { boot, mut opening, queued }, Event::Presented) => match opening.try_storage() {
            // Stage B is usually done long before the first frame: no thread to wait on it.
            Some((storage, report)) => (Phase::Ready(storage.clone()), Some(Effect::Adopt(storage, queued, Opened::of(report), Frame::Presented))),
            None => (Phase::Joining { boot, queued }, Some(Effect::Join(opening))),
        },
        // Another process holds the file and the windows show its stand-in: nothing this run
        // changed is saved, so the quit doesn't wait for the open (it may wait out the lock).
        (Phase::Booted { boot, .. } | Phase::Joining { boot, .. }, Event::Quit) if boot.source.held() => (Phase::Memory(Storage::memory()), None),
        (Phase::Booted { boot, mut opening, queued }, Event::Quit) => match opening.try_storage() {
            Some((storage, report)) => (Phase::Ready(storage.clone()), Some(Effect::Adopt(storage, queued, Opened::of(report), Frame::Presented))),
            None => (Phase::Joining { boot, queued }, Some(Effect::Join(opening))),
        },
        (Phase::Booted { boot, mut opening, queued }, Event::Need) => match opening.try_storage() {
            Some((storage, report)) => (Phase::Early { storage: storage.clone(), boot }, Some(Effect::Adopt(storage, queued, Opened::of(report), Frame::Pending))),
            None => (Phase::Booted { boot, opening, queued }, None),
        },
        (Phase::Joining { queued, .. }, Event::Joined(storage, opened)) => (Phase::Ready(storage.clone()), Some(Effect::Adopt(storage, queued, opened, Frame::Presented))),
        (Phase::Joining { queued, .. }, Event::JoinFailed(why)) => {
            let storage = Storage::memory();
            (Phase::Ready(storage.clone()), Some(Effect::Adopt(storage, queued, Opened::Memory(why), Frame::Presented)))
        }
        (Phase::Early { storage, .. }, Event::Presented) => (Phase::Ready(storage.clone()), Some(Effect::Presented(storage))),
        (phase, _) => (phase, None),
    }
}

fn lock() -> MutexGuard<'static, Option<Phase>> { PHASE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

fn ready_storage() -> Option<Storage> {
    let guard = lock();
    guard.as_ref().and_then(Phase::disk_storage).cloned()
}

fn notify_presented(storage: Storage) {
    storage.first_frame_presented(Some(Box::new(wake_all)));
    wake_all();
}

/// Runs the machine on `event` and carries out what it asks.
fn send(event: Event) {
    let (effect, left_joining) = {
        let mut guard = lock();
        let Some(phase) = guard.take() else { return };
        let was_joining = matches!(&phase, Phase::Joining { .. });
        let (next, mut effect) = step(phase, event);
        let left_joining = was_joining && !matches!(&next, Phase::Joining { .. });
        // Before the lock goes: a window that sees the storage ready sees why it's in memory too,
        // and all boot-queued rows land in `storage` before `Ready`/`Early` becomes visible to any
        // concurrent writer (including `opencode-storage-json`), preserving strict write ordering.
        if let Some(Effect::Adopt(storage, queued, opened, _)) = &mut effect {
            let was_opened = std::mem::replace(opened, Opened::Saving { drafts_replayed: false, dropped_drafts: None, seed_failed: None });
            let held_by_another_copy = matches!(was_opened, Opened::Memory(_)) && opencode_storage::held_by_another_copy();
            told().boot.step(BootNoticeEvent::Adopted { opened: was_opened, held_by_another_copy });
            queued.apply_rows(storage);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Phase::Booted { boot, .. } = &next { BOOT_BYTES.get_or_init(|| (boot.len(), boot.plugin_bytes())); }
        *guard = Some(next);
        (effect, left_joining)
    };
    if left_joining && !matches!(&effect, Some(Effect::Adopt(..))) {
        READY.notify_all();
    }
    match effect {
        Some(Effect::Join(opening)) => {
            if let Err(e) = std::thread::Builder::new().name("opencode-storage-join".into()).spawn(move || joined(opening)) {
                eprintln!("opencode-storage: couldn't start the join thread: {e}");
                send(Event::JoinFailed(format!("couldn't start the join thread: {e}")));
            }
        }
        Some(Effect::Adopt(storage, queued, _, frame)) => {
            let notify = NotifyReady;
            queued.apply_later(&storage);
            #[cfg(not(target_arch = "wasm32"))]
            BOOT_WRITES_DRAINED.store(true, std::sync::atomic::Ordering::Release);
            drop(notify);
            if matches!(frame, Frame::Presented) { notify_presented(storage); }
        }
        Some(Effect::Presented(storage)) => notify_presented(storage),
        None => {}
    }
}

struct NotifyReady;

impl Drop for NotifyReady {
    fn drop(&mut self) {
        READY.notify_all();
    }
}

struct JoinGuard {
    delivered: bool,
}

impl Drop for JoinGuard {
    fn drop(&mut self) {
        if !self.delivered {
            eprintln!("opencode-storage: join thread exited before delivering storage");
            send(Event::JoinFailed("storage join failed unexpectedly".to_owned()));
            READY.notify_all();
        }
    }
}

fn joined(opening: Opening) {
    let mut guard = JoinGuard { delivered: false };
    let (storage, report) = opening.storage();
    send(Event::Joined(storage, Opened::of(report)));
    guard.delivered = true;
}

/// This process is the app's one instance: the open may take the database's lock now (the
/// record's raw read ran beside the claim).
#[cfg(not(target_arch = "wasm32"))]
pub fn claimed() {
    rune::marks::mark("instance.claimed");
    let guard = lock();
    if let Some(Phase::Opening { opening } | Phase::Booted { opening, .. }) = &*guard { opening.proceed(); }
}

pub(crate) fn wake_all() {
    let wakers = WAKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for w in wakers.iter() { w(); }
}

/// `main`, first thing: opens the database on its own thread, or keeps this run in memory. The
/// boot record's raw read starts now, beside the instance claim that follows; SQLite's open, which
/// locks the file, waits for the claim ([`claimed`]), so a launch that hands off never takes it.
pub fn start() {
    let phase = match config() {
        Some(config) => Phase::Opening { opening: Storage::open_async(config) },
        None => Phase::Memory(Storage::memory()),
    };
    *lock() = Some(phase);
    rune::marks::mark("storage.started");
    rune::marks::mark("instance.claim");
}

/// The database for a run with a person at it (or the harness standing in for one, under a
/// scratch root); none keeps the run in memory.
fn config() -> Option<StorageConfig> {
    if !crate::attended() || crate::arg("--fixture").is_some() || crate::demo::requested() { return None; }
    let mut sidecar = vec![opencode_kit::client::DEFAULT_SERVER.to_owned()];
    sidecar.extend(crate::arg("--server"));
    // Every group of legacy files is cut over: the app reads and writes none of them.
    let groups = ImportGroup::ALL.to_vec();
    let config = StorageConfig::app(AppStorage { data: crate::dirs::data(), updates: crate::dirs::updates(), official: crate::dirs::official(), sidecar, groups, clock: crate::wall_ms })?;
    // SQLite's open waits for the instance claim (`claimed`); the record's raw read doesn't.
    Some(crate::glyph_masks::early(config.after_claim().on_packet(|| rune::marks::mark("storage.packet"))))
}

/// The first window presented its first frame: stage B is joined off the UI thread.
pub fn presented() {
    send(Event::TakeBoot);
    send(Event::Presented);
}

/// Joins stage B synchronously for non-realtime headless runs (which have no `on_ready` hook to
/// call [`presented`]), so `with_storage` tasks (`start_later`) never strand until process exit.
pub fn join_for_headless() {
    presented();
    let guard = lock();
    READY.wait_timeout_while(guard, Duration::from_secs(5), |g| matches!(g, Some(Phase::Joining { .. }))).ok();
}

/// Window `waker` is woken once the storage is ready (at once when it is).
pub fn on_ready(waker: Waker) {
    let ready = is_ready();
    WAKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(waker.clone());
    if ready { waker(); }
}

/// Whether this run keeps its state in the database (not a run in memory).
#[cfg(not(target_arch = "wasm32"))]
pub fn on_disk() -> bool { !in_memory() }

/// Whether every stored value is in memory (stage B joined, or a run in memory).
pub fn is_ready() -> bool {
    let guard = lock();
    guard.as_ref().is_none_or(|p| p.storage().is_some())
}

/// Runs `f` with the storage when it's ready; otherwise with the boot packet and the queue.
fn with<R>(ready: impl FnOnce(&Storage) -> R, booting: impl FnOnce(&BootPacket, &mut Queued) -> R) -> R {
    let mut guard = lock();
    if matches!(&*guard, Some(Phase::Opening { .. })) {
        drop(guard);
        send(Event::TakeBoot);
        guard = lock();
    }
    match &mut *guard {
        Some(Phase::Ready(s) | Phase::Early { storage: s, .. } | Phase::Memory(s)) => {
            let s = s.clone();
            drop(guard);
            ready(&s)
        }
        Some(Phase::Booted { boot, queued, .. } | Phase::Joining { boot, queued }) => {
            let boot = boot.clone();
            booting(&boot, queued)
        }
        Some(Phase::Opening { .. }) => unreachable!("the boot packet was just taken"),
        None => {
            let s = Storage::memory();
            *guard = Some(Phase::Memory(s.clone()));
            drop(guard);
            ready(&s)
        }
    }
}

/// A `state` value (JSON text): `name` is Desktop's storage name (`opencode.global.dat`, a
/// window's `opencode.window.<id>.dat`, `plugin.file`), `key` its key.
pub fn text(name: &str, key: &str) -> Option<Arc<str>> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pending) = json_writer::pending_text(name, key) {
        return Some(pending);
    }
    with(|s| s.state().text(name, key), |boot, queued| queued.current_state(boot, name, key))
}

/// Reads the latest committed backing-storage text directly on `wasm32` (`localStorage`), so
/// concurrent browser tabs merge rather than clobber incremental writes.
#[cfg(target_arch = "wasm32")]
pub fn text_fresh(name: &str, key: &str) -> Option<Arc<str>> {
    with(|s| s.state().text_fresh(name, key), |boot, queued| queued.current_state(boot, name, key))
}

pub fn json(name: &str, key: &str) -> Option<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pending) = json_writer::pending_json(name, key) {
        return Some(pending);
    }
    serde_json::from_str(&text(name, key)?).ok()
}

/// Outcome of reading one JSON state row with cold backing-storage fallback.
pub enum ColdJson {
    Present(Value),
    Absent,
    Unavailable,
}

/// Reads one state row as JSON, falling back to backing storage when a cold lazy plugin row was
/// evicted (`StateVal::Stored`). Distinguishes confirmed absence from timeout/offline failure.
/// For background worker threads only (`terminal-saves`).
pub fn json_cold(name: &str, key: &str) -> ColdJson {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pending) = json_writer::pending_json(name, key) {
        return ColdJson::Present(pending);
    }
    let cold = with(
        |s| s.state().read_cold(name, key),
        |boot, queued| match queued.current_state(boot, name, key) {
            Some(v) => opencode_storage::ColdRead::Present(v),
            None => opencode_storage::ColdRead::Unavailable,
        },
    );
    match cold {
        opencode_storage::ColdRead::Present(raw) => match serde_json::from_str(&raw) {
            Ok(v) => ColdJson::Present(v),
            Err(_) => ColdJson::Absent,
        },
        opencode_storage::ColdRead::Absent => ColdJson::Absent,
        opencode_storage::ColdRead::Unavailable => ColdJson::Unavailable,
    }
}
/// Sets `name`/`key` to `value` (JSON text). An unchanged value writes nothing.
pub fn set(name: &str, key: &str, value: String) { put(name, key, Some(Arc::from(value))); }
pub fn set_json(name: &str, key: &str, value: &Value) { set(name, key, value.to_string()); }
/// Sets `name`/`key` to `value`, serializing JSON off the UI thread on native builds.
pub fn set_json_owned(name: &str, key: &str, value: Value) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        json_writer::enqueue(name, key, value);
    }
    #[cfg(target_arch = "wasm32")]
    {
        set(name, key, value.to_string());
    }
}
pub fn delete(name: &str, key: &str) { put(name, key, None); }

/// Atomically claims `name`/`key` via synchronous SQLite CAS (`BEGIN IMMEDIATE`) when
/// on-disk storage is ready and `can_claim` accepts the committed row. Serializes sibling
/// windows and separate OS processes atomically.
#[cfg(not(target_arch = "wasm32"))]
pub fn try_claim(
    name: &str,
    key: &str,
    value: String,
    can_claim: impl FnOnce(Option<&str>) -> bool + Send + 'static,
) -> opencode_storage::StateClaim {
    let Some(storage) = ready_storage() else {
        return opencode_storage::StateClaim::Unavailable;
    };
    storage.state().try_claim(name, key, value, can_claim)
}

/// Atomically removes `name`/`key` only if its current resident value equals `expected`.
#[cfg(not(target_arch = "wasm32"))]
pub fn release_claim(name: &str, key: &str, expected: &str) -> bool {
    let Some(storage) = ready_storage() else {
        return false;
    };
    storage.state().release_claim(name, key, expected)
}

/// Sets `name`/`key` to `value` and requests an immediate WAL commit on the storage thread.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_and_commit(name: &str, key: &str, value: String) {
    set(name, key, value);
    if let Some(storage) = ready_storage() {
        storage.commit_soon();
    }
}

fn put(name: &str, key: &str, value: Option<Arc<str>>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        json_writer::put_sync(name, key, value);
    }
    #[cfg(target_arch = "wasm32")]
    {
        put_raw(name, key, value);
    }
}

fn put_raw(name: &str, key: &str, value: Option<Arc<str>>) {
    with(
        |s| match &value {
            Some(v) => { s.state().set(name, key, v.clone()); }
            None => { s.state().delete(name, key); }
        },
        |boot, queued| {
            if queued.current_state(boot, name, key) != value {
                queued.state.push((name.to_owned(), key.to_owned(), value.clone()));
            }
        },
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn flush_ready_nonblocking(reason: FlushReason) {
    if let Some(storage) = ready_storage() {
        storage.flush(reason, Duration::ZERO);
    }
}

/// Changes part of a JSON value shared by several owners (`layout`, `server`): `f` edits the
/// stored value (an object when absent), and it's written only when it changed.
pub fn update(name: &str, key: &str, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    let before = json(name, key).filter(Value::is_object).unwrap_or_else(|| Value::Object(Default::default()));
    let mut after = before.clone();
    if let Some(map) = after.as_object_mut() { f(map); }
    if after != before { set_json_owned(name, key, after); }
}

/// A document's JSON text (drafts, prompt history); `None` when absent, `Pending` while it waits
/// on disk ([`load_docs`]).
pub fn doc(key: &str) -> Lookup {
    with(
        |s| s.documents().get(key),
        |boot, queued| match queued.doc(key) {
            Some(v) => Lookup::Ready(v.map(Arc::from)),
            // The packet holds each window's shown draft; any other waits for stage B.
            None => boot.document(key).map_or(Lookup::Pending, |v| Lookup::Ready(Some(Arc::from(v)))),
        },
    )
}

/// Sets or removes a document (unchanged writes nothing). Drafts use the mmap journal first and
/// only `commit_soon` when unjournaled; non-draft docs coalesce under `DOCS_MS` write-behind.
pub fn set_doc(key: &str, value: Option<String>) {
    let (rev, journaled) = opencode_storage::journal::record_journaled(key, value.as_deref());
    put_doc(key, value, rev, opencode_storage::journal::is_draft_key(key) && !journaled);
}

/// A draft whose words a prompt takes (`send_failed`): removed without a journal record, since
/// until the prompt's row is committed the words are only there. Returns the revision the row
/// settles ([`opencode_storage::OutboxPut::clear_documents`]).
pub fn hand_off_doc(key: &str) -> u64 {
    let rev = opencode_storage::journal::latest(key);
    put_doc(key, None, 0, true);
    rev
}

fn put_doc(key: &str, value: Option<String>, rev: u64, commit: bool) {
    with(
        |s| { if s.documents().set_rev(key, value.clone(), rev) && commit { s.commit_soon(); } },
        |boot, queued| {
            let current = queued.doc(key).unwrap_or_else(|| boot.document(key).map(str::to_owned));
            if current != value { queued.docs.push((key.to_owned(), value.clone(), rev)); }
        },
    );
}

/// The documents stored under `prefix`; empty until the storage is ready.
pub fn doc_keys(prefix: &str) -> Vec<String> { with(|s| s.documents().keys(prefix), |_, _| Vec::new()) }

/// Reads documents into memory on the storage thread; `done` runs there once they're in (at
/// once when they are, or when nothing is stored).
pub fn load_docs(keys: &[&str], done: Box<dyn FnOnce() + Send>) { with(|s| s.documents().load(keys, Some(done)), |_, _| {}); }

/// The window ids saved at the last quit, in order; none when no list was ever saved.
pub fn window_ids() -> Option<Vec<String>> {
    let ids: Vec<String> = serde_json::from_str(&text("opencode.settings", "windowIds")?).ok()?;
    Some(ids.into_iter().filter(|id| !id.is_empty()).collect())
}

pub fn save_window_ids(ids: &[String]) { set_json_owned("opencode.settings", "windowIds", serde_json::json!(ids)); }

/// Window `id`'s frame as last saved.
#[cfg(not(target_arch = "wasm32"))]
pub fn frame(id: &str) -> Option<WindowFrame> {
    with(|s| s.windows().frame(id), |boot, queued| queued.frame(boot, id))
}

/// Records window `id`'s frame (coalesced under `WINDOWS_MS`; call when a move or resize settles and on close).
#[cfg(not(target_arch = "wasm32"))]
pub fn set_frame(id: &str, frame: WindowFrame) {
    with(
        |s| { s.windows().set_frame(id, frame); },
        |boot, queued| { if queued.frame(boot, id) != Some(frame) { queued.frames.push((id.to_owned(), frame)); } },
    );
}

/// Every stored key of `name` (including cold evicted lazy plugin rows); none while unloaded.
pub fn keys(name: &str) -> Option<Vec<String>> {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = json_writer::drain();
    with(|s| s.state().keys(name), |_, _| None)
}

/// Every row of a namespace the first frame doesn't draw (`plugin.terminal`); none until it's loaded
/// (`StateStore::load`, through [`with_storage`]).
pub fn items(name: &str) -> Option<Vec<(String, Arc<str>)>> {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = json_writer::drain();
    with(|s| s.state().items(name), |_, _| None)
}

/// Whether this run keeps its state in memory by design (headless, fixtures): everything is there.
pub fn in_memory() -> bool {
    let guard = lock();
    matches!(&*guard, Some(Phase::Memory(_)) | None)
}

/// Whether every row key of namespace `name` is in memory (never before stage B).
pub fn is_loaded(name: &str) -> bool { with(|s| s.state().is_loaded(name), |_, _| false) }

/// Whether `name` is loaded with one or more cold rows evicted to `StateVal::Stored`.
pub fn has_evicted_state(name: &str) -> bool { with(|s| s.state().has_evicted(name), |_, _| false) }

/// Whether a `LoadState` request for `name` is currently in flight.
pub fn is_loading_state(name: &str) -> bool { with(|s| s.state().is_loading(name), |_, _| false) }

/// A plugin's value (a `plugin.<id>` row): from memory, or before stage B from the boot packet;
/// `Pending` when neither has it yet (a namespace not loaded, a value too large for the record).
pub fn plugin_value(name: &str, key: &str) -> Lookup {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pending) = json_writer::pending_text(name, key) {
        return Lookup::Ready(Some(pending));
    }
    with(
        |s| s.state().get(name, key),
        |boot, queued| queued.state(name, key).map_or_else(|| boot.plugin_value(name, key), Lookup::Ready),
    )
}

/// A read the boot packet can't answer wants stage B: adopted now if the open has finished,
/// never waited for. Whether the storage is in memory now.
pub fn need() -> bool {
    if !is_ready() { send(Event::TakeBoot); send(Event::Need); }
    is_ready()
}

/// The boot packet, while the first frames are built from it.
pub fn boot_packet() -> Option<Arc<BootPacket>> {
    let guard = lock();
    match &*guard { Some(Phase::Booted { boot, .. } | Phase::Joining { boot, .. }) => Some(boot.clone()), _ => None }
}

/// The boot packet's bytes and, of them, the plugin values'.
#[cfg(not(target_arch = "wasm32"))]
pub fn boot_bytes() -> Option<(usize, usize)> { BOOT_BYTES.get().copied() }

/// Every plugin's enabled override and trusted files: from memory, or the boot packet when it
/// knows them; none until stage B when it doesn't (the plugin files weren't imported yet).
pub fn plugin_records() -> Option<(BTreeMap<String, bool>, BTreeMap<String, String>)> {
    with(
        |s| Some((s.plugins().overrides().into_iter().collect(), s.plugins().trusted_all().into_iter().collect())),
        |boot, _| boot.plugins_covered().then(|| (boot.plugins().map(|(id, on)| (id.to_owned(), on)).collect(), boot.trusted().map(|(id, sha)| (id.to_owned(), sha.to_owned())).collect())),
    )
}

/// Writes plugin `id`'s enabled override and trust in one durable commit; `done` runs on the
/// storage thread once it is (or with why not).
pub fn plugin_record(id: &str, record: PluginRecord, done: opencode_storage::Done) {
    let id = id.to_owned();
    with_storage(move |s| s.plugins().record(&id, record, Some(done)));
}

/// Loads `names` (lazy namespaces: plugin stores) into memory on the storage thread; `done` runs
/// there once they're in (at once when they are).
pub fn load_state(names: Vec<String>, done: Box<dyn FnOnce() + Send>) {
    with_storage(move |s| {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        s.state().load(&names, Some(done));
    });
}

/// Runs `f` with the storage: now when it's ready, else once it is, after the writes made
/// meanwhile and in the order asked. For the stores that live only in the database (the
/// outbox's rows), never read before the first frame.
pub fn with_storage(f: impl FnOnce(&Storage) + Send + 'static) {
    let f: std::cell::Cell<Option<StorageTask>> = std::cell::Cell::new(Some(Box::new(f)));
    with(|s| { if let Some(f) = f.take() { f(s); } }, |_, queued| queued.later.extend(f.take()));
}

/// Window `id` closed for good: its frame, tabs, panes and drafts go (Desktop's `registry.closed`).
#[cfg(not(target_arch = "wasm32"))]
pub fn forget_window(id: &str) {
    let _ = json_writer::drain();
    with(|s| { s.windows().forget(id); s.commit_soon(); }, |_, queued| queued.forgotten.push(id.to_owned()));
}

/// Window `id`'s own namespace (`opencode.window.<id>.dat`), every row of it: what the packet
/// holds before stage B, everything after.
pub fn window_rows(id: &str) -> BTreeMap<String, Arc<str>> {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = json_writer::drain();
    let name = opencode_storage::window_namespace(id);
    with(
        |s| s.state().items(&name).unwrap_or_default().into_iter().collect(),
        |boot, queued| {
            let mut rows: BTreeMap<String, Arc<str>> = boot.namespace(&name).map(|(k, v)| (k.to_owned(), Arc::from(v))).collect();
            for (n, k, v) in &queued.state {
                if *n == name {
                    match v { Some(v) => { rows.insert(k.clone(), v.clone()); } None => { rows.remove(k); } }
                }
            }
            rows
        },
    )
}

/// The session preview the boot packet holds for `session` on `server` (each window's shown
/// session, before the storage is ready): its `updated_at` and bytes.
pub fn boot_preview(server: &str, session: &str) -> Option<(i64, Vec<u8>)> {
    // Stage B may be in hand before the first frame (`Early`): the packet still answers for it.
    let early = {
        let guard = lock();
        match &*guard { Some(Phase::Early { boot, .. }) => Some(boot.clone()), _ => None }
    };
    if let Some(boot) = early {
        return boot.preview(server, session).map(|(at, b)| (at, b.to_vec()));
    }
    with(|_| None, |boot, _| boot.preview(server, session).map(|(at, b)| (at, b.to_vec())))
}

/// Keeps session `session`'s first-screen preview (written behind; unchanged writes nothing).
pub fn set_preview(server: &str, session: &str, value: Option<(i64, Arc<[u8]>)>) {
    with(|s| s.previews().set(server, session, value.clone()), |_, queued| queued.previews.push((server.to_owned(), session.to_owned(), value.clone())));
}

/// Maximum time `flush` waits for an in-flight stage-B storage join during quit.
const QUIT_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Lands every queued write. `wait`: block until it's durable (close, quit, session end), else
/// ask the writer and go on (a window hidden).
pub fn flush(reason: FlushReason, wait: bool) {
    let is_shutdown = matches!(reason, FlushReason::Quit | FlushReason::SessionEnd | FlushReason::UpdateRestart);
    #[cfg(not(target_arch = "wasm32"))]
    if !wait && !is_shutdown && json_writer::enqueue_flush(reason) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if is_shutdown || wait {
        json_writer::drain_or_flush_sync();
    } else {
        let _ = json_writer::drain();
    }
    if is_shutdown {
        send(Event::Quit);
        let guard = lock();
        let (guard, wait_res) = READY
            .wait_timeout_while(guard, QUIT_JOIN_TIMEOUT, |g| matches!(g, Some(Phase::Joining { .. })))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if wait_res.timed_out() && matches!(&*guard, Some(Phase::Joining { .. })) {
            eprintln!(
                "opencode-storage: timed out after {}s waiting for storage join on quit",
                QUIT_JOIN_TIMEOUT.as_secs()
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        json_writer::drain_or_flush_sync();
    }
    let Some(storage) = ready_storage() else { return };
    storage.flush(reason, if wait { Duration::from_secs(2) } else { Duration::ZERO });
}

/// Whether every write queued during boot has been applied to backing storage (`Effect::Adopt`).
#[cfg(not(target_arch = "wasm32"))]
pub fn boot_writes_drained() -> bool {
    BOOT_WRITES_DRAINED.load(std::sync::atomic::Ordering::Acquire)
}

/// Synchronously flushes queued writes to on-disk storage and returns `true` only when durability
/// is confirmed (off-UI JSON serialization drained, on-disk storage is ready, the flush did not
/// time out, no write trouble occurred, and the writer confirmed either a clean state or committed
/// rows).
#[cfg(not(target_arch = "wasm32"))]
pub fn flush_confirmed(reason: FlushReason) -> bool {
    if !json_writer::drain() {
        return false;
    }
    let Some(storage) = ready_storage() else { return false };
    let report = storage.flush(reason, Duration::from_secs(2));
    !report.timed_out && opencode_storage::write_trouble().is_none() && (report.clean || report.rows > 0)
}

/// The app is ending: every queued row lands, the WAL is checkpointed when it holds writes, and
/// the database closes, so its exclusive lock goes now rather than when the process is gone (an
/// update's helper, the next launch). Later reads and writes stay in memory.
#[cfg(not(target_arch = "wasm32"))]
pub fn close() {
    crate::launch::last_exit::mark_clean();
    let reason = if crate::updater::installs_on_quit() || crate::updater::handoff_quit() {
        FlushReason::UpdateRestart
    } else {
        FlushReason::Quit
    };
    flush(reason, true);
    if let Some(storage) = ready_storage() { storage.close(); }
}

/// Non-blocking approximate bytes in the storage read cache and SQLite (`(0, 0)` if unready/contended).
pub fn memory_bytes() -> (usize, usize) {
    let Ok(g) = PHASE.try_lock() else { return (0, 0) };
    g.as_ref().and_then(Phase::storage).map_or((0, 0), |s| (s.cache_estimated_bytes(), s.sqlite_memory_bytes()))
}
