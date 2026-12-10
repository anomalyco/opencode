//! Per-workspace terminal persistence, one row per workspace in the app's database (`plugin.terminal`),
//! matching OpenCode Desktop's `packages/gui-extensions/src/terminal/state.ts` & `model.ts`:
//! `active`, `all` tabs (`id`, `title`, `titleNumber`, `customTitle`, `cols`, `rows`, `scrollY`,
//! `cursor`, and 2,000-row serialized VT `buffer`), lazy workspace hydration, and saves captured and
//! written on a thread of their own, a second after the first change. The UI thread reads and writes
//! nothing.

mod codec;

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use rustc_hash::FxHashSet;
use serde_json::Value;
use terminal::{SessionPersistHandle, TerminalConfig, TerminalSession};

pub use self::codec::{StoredPty, StoredWorkspace, number_from_title};
use self::codec::{RowDigest, WorkspaceMeta, fill_missing_buffers, resolve_active, row_dir, row_key};
use crate::{
    HoverLink, TabBackend, TabSession, TerminalSurfaceHost, TerminalTab, TerminalWorkspace, calls, mount, ops,
    workspace_key,
};

/// The storage namespace the workspaces live in (Desktop's terminal plugin's), one row each.
pub const NAMESPACE: &str = "plugin.terminal";

/// Per-row action in a `plugin.terminal` batch save: `Keep` preserves an unchanged workspace row
/// on disk without rewriting or evicting it, `Set` writes new JSON, and `Delete` removes the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchRow {
    Keep,
    Set(String),
    Delete,
}

/// Background-thread callback that updates every row of `namespace` starting with `prefix`:
/// when `prune_omitted` is true (snapshot taken after stored workspaces loaded), keys omitted
/// from `rows` are deleted (evicted workspaces); [`BatchRow::Keep`] leaves the existing row
/// untouched, [`BatchRow::Set`] writes new JSON, and [`BatchRow::Delete`] deletes.
pub type StorageBatchWriter = fn(namespace: &'static str, prefix: String, rows: Vec<(String, BatchRow)>, prune_omitted: bool);

/// Outcome of a single-row background storage read ([`StorageRowReader`]).
pub enum StorageRowRead {
    Present(Value),
    Absent,
    Unavailable,
}

/// Background-thread callback that reads one existing JSON row from `namespace` on demand
/// (used only to preserve surviving VT buffers on unhydrated edits, title-only patches, or live
/// `capture()` timeouts / `wasm32`).
pub type StorageRowReader = fn(namespace: &'static str, key: &str) -> StorageRowRead;

#[derive(Clone)]
struct PendingTabCapture {
    id: String,
    title: String,
    title_number: usize,
    custom_title: bool,
    detached_size: Option<(u16, u16)>,
    handle: Option<SessionPersistHandle>,
}

#[derive(Clone)]
struct PendingWorkspaceCapture {
    directory: String,
    active: Option<String>,
    tabs: Vec<PendingTabCapture>,
}

impl PendingWorkspaceCapture {
    fn meta(&self) -> WorkspaceMeta {
        WorkspaceMeta::from_iter(self.active.as_deref(), self.tabs.iter().map(|t| (t.id.as_str(), t.title.as_str(), t.title_number, t.custom_title)))
    }
}

struct CachedRow {
    meta: WorkspaceMeta,
    digest: RowDigest,
    incomplete: bool,
}

#[derive(Default)]
struct ServerCache {
    rows: BTreeMap<String, CachedRow>,
    synced: bool,
    had_skipped_rows: bool,
    last_writer: Option<StorageBatchWriter>,
}

/// Hash-only `plugin.terminal` row index per server so mid-session saves skip unchanged batches
/// without retaining duplicate 2,000-row VT JSON strings in memory.
static CACHE: std::sync::Mutex<Option<HashMap<String, ServerCache>>> = std::sync::Mutex::new(None);

fn with_cache<R>(f: impl FnOnce(&mut HashMap<String, ServerCache>) -> R) -> R {
    let mut guard = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(HashMap::new))
}

/// Approximate heap bytes retained by `persist::CACHE` and any queued `PENDING` save snapshots.
pub(crate) fn cache_estimated_bytes() -> usize {
    let cache_bytes = CACHE.try_lock().ok().map_or(0, |guard| {
        let Some(map) = guard.as_ref() else { return 0 };
        let mut total = map
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, ServerCache)>() + 8);
        for (server, sc) in map {
            total = total.saturating_add(server.capacity());
            for (k, row) in &sc.rows {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(std::mem::size_of::<(String, CachedRow)>() + 32)
                    .saturating_add(row.meta.estimated_bytes());
            }
        }
        total
    });
    let pending_bytes = PENDING.try_lock().ok().map_or(0, |p| {
        p.snapshots
            .iter()
            .map(Snapshot::estimated_bytes)
            .fold(p.snapshots.capacity().saturating_mul(std::mem::size_of::<Snapshot>()), usize::saturating_add)
    });
    cache_bytes.saturating_add(pending_bytes)
}

enum PrevTabs {
    Present(HashMap<String, StoredPty>),
    Absent,
    Unavailable,
}

fn read_prev_tabs(reader: Option<StorageRowReader>, key: &str) -> PrevTabs {
    let Some(read) = reader else { return PrevTabs::Absent };
    match read(NAMESPACE, key) {
        StorageRowRead::Present(v) => PrevTabs::Present(
            StoredWorkspace::from_json(&v).all.into_iter().map(|p| (p.id.clone(), p)).collect(),
        ),
        StorageRowRead::Absent => PrevTabs::Absent,
        StorageRowRead::Unavailable => PrevTabs::Unavailable,
    }
}

fn patch_tab(mut p: StoredPty, t: &PendingTabCapture) -> StoredPty {
    (p.title, p.title_number, p.custom_title) = (t.title.clone(), t.title_number, t.custom_title);
    p
}

/// Preserves persisted VT buffers on surviving tabs when writing a mutated unhydrated workspace
/// (for example after `remove_exited_pty` removes a single exited tab from `pane.stored`).
/// Returns `None` when backing storage is temporarily unavailable so the caller emits
/// `BatchRow::Keep` instead of erasing surviving scrollback buffers.
fn hydrate_unhydrated_buffers(reader: Option<StorageRowReader>, key: &str, sw: &StoredWorkspace) -> Option<StoredWorkspace> {
    let mut merged = sw.clone();
    if merged.all.iter().any(|p| p.buffer.is_none()) {
        let Some(read) = reader else { return Some(merged) };
        match read(NAMESPACE, key) {
            StorageRowRead::Present(raw) => fill_missing_buffers(&mut merged.all, &raw),
            StorageRowRead::Absent => {}
            StorageRowRead::Unavailable => return None,
        }
    }
    Some(merged)
}

/// Builds a `StoredWorkspace` from live terminal tabs and reports whether any native capture timed out.
/// Returns `None` when a workspace with detached/timed-out tabs cannot read its prior row via `reader`,
/// signaling the caller to emit `BatchRow::Keep` instead of overwriting on-disk VT buffers.
fn materialize_workspace(
    reader: Option<StorageRowReader>,
    key: &str,
    ws: &PendingWorkspaceCapture,
    patch_only: bool,
    timeout: Duration,
) -> Option<(StoredWorkspace, bool)> {
    let mut prev: Option<PrevTabs> = patch_only.then(|| read_prev_tabs(reader, key));
    let mut had_timeout = false;
    let mut all = Vec::with_capacity(ws.tabs.len());
    for t in &ws.tabs {
        if patch_only
            && let Some(PrevTabs::Present(m)) = prev.as_mut()
            && let Some(p) = m.remove(&t.id)
        {
            all.push(patch_tab(p, t));
            continue;
        }
        let snap = match &t.handle {
            Some(handle) => {
                let snap = handle.capture(timeout);
                if snap.is_none() {
                    had_timeout |= cfg!(not(target_arch = "wasm32"));
                }
                snap
            }
            None => None,
        };
        if snap.is_none() {
            let loaded = prev.get_or_insert_with(|| read_prev_tabs(reader, key));
            match loaded {
                PrevTabs::Present(m) => {
                    if let Some(p) = m.remove(&t.id) {
                        all.push(patch_tab(p, t));
                        continue;
                    }
                }
                PrevTabs::Unavailable => return None,
                PrevTabs::Absent => {
                    if t.handle.is_none() {
                        return None;
                    }
                }
            }
        }
        all.push(StoredPty {
            id: t.id.clone(),
            title: t.title.clone(),
            title_number: t.title_number,
            custom_title: t.custom_title,
            cols: snap.as_ref().map(|p| p.cols).or_else(|| t.detached_size.map(|s| s.0)),
            rows: snap.as_ref().map(|p| p.rows).or_else(|| t.detached_size.map(|s| s.1)),
            scroll_y: snap.as_ref().map(|p| p.scroll_y as usize),
            cursor: snap.as_ref().map(|p| p.cursor),
            buffer: snap
                .as_ref()
                .filter(|p| !p.buffer.is_empty())
                .map(|p| String::from_utf8_lossy(&p.buffer).into_owned()),
        });
    }
    let active = resolve_active(ws.active.as_deref(), all.iter().map(|p| p.id.as_str()));
    Some((StoredWorkspace { active, all }, had_timeout))
}

/// One server's workspaces as a save found them: the ones not opened this run as they were
/// read, the open ones to capture from their terminals, and the folders whose last tab closed.
struct Snapshot {
    server: String,
    unhydrated: Vec<(String, StoredWorkspace)>,
    live: Vec<PendingWorkspaceCapture>,
    empty: Vec<String>,
    writer: StorageBatchWriter,
    reader: Option<StorageRowReader>,
    urgency: SaveUrgency,
    storage_ready: bool,
}

impl Snapshot {
    fn estimated_bytes(&self) -> usize {
        let unh: usize = self
            .unhydrated
            .iter()
            .map(|(d, sw)| d.capacity().saturating_add(sw.estimated_bytes()))
            .fold(0, usize::saturating_add);
        let live: usize = self
            .live
            .iter()
            .map(|w| {
                w.directory.capacity()
                    + w.active.as_ref().map_or(0, String::capacity)
                    + w.tabs.iter().map(|t| t.id.capacity() + t.title.capacity()).sum::<usize>()
            })
            .fold(0, usize::saturating_add);
        let empty: usize = self.empty.iter().map(String::capacity).sum();
        self.server.capacity().saturating_add(unh).saturating_add(live).saturating_add(empty)
    }

    /// Captures dirty open terminals (or all on explicit close/quit `full_capture`) and writes
    /// only when serialized row digests or the row set changed. Unchanged workspaces emit
    /// [`BatchRow::Keep`] so their on-disk VT buffers stay untouched without re-capture.
    fn write(&self, full_capture: bool) -> bool {
        let timeout = Duration::from_millis(100);
        // Row keys are this app's own `workspace:<server>:<dir>` keys (trusted), so Fx hashing.
        let mut deleted: FxHashSet<String> = self.empty.iter().map(|d| row_key(&self.server, d)).collect();
        let live_keys: FxHashSet<String> =
            self.live.iter().map(|p| row_key(&self.server, &p.directory)).filter(|k| !deleted.contains(k)).collect();
        let (mut reused, mut stale, mut plan) = (Vec::new(), Vec::new(), Vec::new());

        with_cache(|map| {
            let prev = map.get(&self.server);
            for (dir, sw) in &self.unhydrated {
                let key = row_key(&self.server, dir);
                if deleted.contains(&key) || live_keys.contains(&key) { continue; }
                let meta = WorkspaceMeta::from_stored(sw);
                if prev.and_then(|c| c.rows.get(&key)).is_some_and(|r| r.meta == meta) {
                    reused.push(key);
                } else {
                    stale.push((key, meta, sw));
                }
            }
            for pending in &self.live {
                let key = row_key(&self.server, &pending.directory);
                if deleted.contains(&key) { continue; }
                let meta = pending.meta();
                let all_detached = pending.tabs.iter().all(|t| t.handle.is_none());
                if let Some(c) = prev.and_then(|s| s.rows.get(&key)) {
                    if c.meta == meta
                        && (all_detached || (!full_capture && (!c.incomplete || self.urgency == SaveUrgency::Title)))
                    {
                        reused.push(key);
                        continue;
                    }
                    if all_detached
                        || (!full_capture
                            && (self.urgency == SaveUrgency::Title
                                || (!c.incomplete && c.meta.is_title_only_diff(&meta))))
                    {
                        plan.push((key, true, c.incomplete, pending));
                        continue;
                    }
                }
                plan.push((key, all_detached, false, pending));
            }
        });

        let encode_row = |meta, sw: &StoredWorkspace, incomplete| {
            let json = sw.to_json().to_string();
            let digest = RowDigest::of(&json);
            (CachedRow { meta, digest, incomplete }, json)
        };
        let mut preserved = Vec::new();
        let mut updated: BTreeMap<String, Option<(CachedRow, String)>> = BTreeMap::new();
        for (k, meta, sw) in stale {
            let Some(hydrated) = hydrate_unhydrated_buffers(self.reader, &k, sw) else {
                preserved.push(k);
                continue;
            };
            updated.insert(k, Some(encode_row(meta, &hydrated, false)));
        }
        for (key, patch_only, was_incomplete, pending) in plan {
            let Some((sw, had_timeout)) = materialize_workspace(self.reader, &key, pending, patch_only, timeout) else {
                preserved.push(key);
                continue;
            };
            let incomplete = had_timeout || (patch_only && was_incomplete);
            let row = (!sw.all.is_empty()).then(|| encode_row(WorkspaceMeta::from_stored(&sw), &sw, incomplete));
            updated.insert(key, row);
        }

        let rows_to_write = with_cache(|map| {
            let entry = map.entry(self.server.clone()).or_default();
            let mut reused_kept: Vec<String> = reused.into_iter().filter(|k| entry.rows.contains_key(k)).collect();
            for k in preserved {
                if !reused_kept.contains(&k) {
                    reused_kept.push(k);
                }
            }
            // Borrowed keys: `kept` is done before `reused_kept` and `updated` are consumed below.
            let mut kept: FxHashSet<&str> = reused_kept.iter().map(String::as_str).collect();
            kept.extend(updated.iter().filter_map(|(k, v)| v.as_ref().map(|_| k.as_str())));
            let changed = !entry.synced
                || entry.had_skipped_rows
                || entry.last_writer.is_some_and(|w| !std::ptr::fn_addr_eq(w, self.writer))
                || entry.rows.keys().any(|k| !kept.contains(k.as_str()))
                || updated.iter().any(|(k, opt)| match (opt, entry.rows.get(k)) {
                    (Some((r, _)), Some(p)) => r.digest != p.digest,
                    (Some(_), None) | (None, Some(_)) => true,
                    (None, None) => false,
                });
            if !changed {
                for (k, opt) in &updated {
                    if let (Some((r, _)), Some(p)) = (opt, entry.rows.get_mut(k)) { p.incomplete = r.incomplete; }
                }
                return None;
            }
            entry.rows.retain(|k, _| kept.contains(k.as_str()));
            let mut rows = Vec::with_capacity(reused_kept.len() + updated.len() + deleted.len());
            for k in reused_kept {
                rows.push((k, BatchRow::Keep));
            }
            for (k, opt) in updated {
                if let Some((row, json)) = opt {
                    entry.rows.insert(k.clone(), row);
                    rows.push((k, BatchRow::Set(json)));
                } else {
                    deleted.insert(k);
                }
            }
            entry.last_writer = Some(self.writer);
            if self.storage_ready { (entry.synced, entry.had_skipped_rows) = (true, false); }
            rows.extend(deleted.into_iter().map(|k| (k, BatchRow::Delete)));
            Some(rows)
        });

        let Some(rows) = rows_to_write else { return false };
        (self.writer)(NAMESPACE, format!("workspace:{}:", self.server), rows, self.storage_ready);
        true
    }
}

const SAVE_DELAY: Duration = Duration::from_millis(1000);
/// Delay and minimum gap for passive OSC title-only saves so shells/spinners updating their
/// window title repeatedly do not re-capture and rewrite 2,000-row VT buffers continuously
/// (structural changes still save in 1 s, and window close / app quit flush immediately).
const TITLE_SAVE_DELAY: Duration = Duration::from_secs(60);
const TITLE_SAVE_COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveUrgency { Normal, Title }

#[derive(Clone, Copy, PartialEq, Eq)]
struct Armed { urgency: SaveUrgency, generation: u64 }

/// Explicit persistence scheduler state machine (replaces `timer`/`in_flight`/`flush_requested`).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SavePhase {
    #[default]
    Idle,
    Armed(Armed),
    Flushing,
    Writing { full: bool, upgrade: bool, next: Option<Armed> },
}

enum SaveEvent {
    Queued { urgency: SaveUrgency, now: rune::time::Instant },
    SpawnFailed(u64),
    Begin { expected: Option<u64>, has_snapshots: bool },
    CheckUpgrade,
    Finish { wrote_any: bool, now: rune::time::Instant },
    Flush { has_snapshots: bool },
    #[cfg(not(target_arch = "wasm32"))]
    FlushSpawnFailed,
}

enum SaveEffect { None, SpawnTimer(Duration, u64), Write(bool), Upgrade, SpawnFlush }

struct PendingSaves {
    snapshots: Vec<Snapshot>,
    phase: SavePhase,
    next_gen: u64,
    last_write: Option<rune::time::Instant>,
}

impl PendingSaves {
    const fn new() -> Self { Self { snapshots: Vec::new(), phase: SavePhase::Idle, next_gen: 0, last_write: None } }

    fn step(&mut self, event: SaveEvent) -> SaveEffect {
        match event {
            SaveEvent::Queued { urgency, now } => {
                let cur = match self.phase {
                    SavePhase::Idle => None,
                    SavePhase::Armed(a) => Some(a),
                    SavePhase::Writing { next, .. } => next,
                    SavePhase::Flushing => return SaveEffect::None,
                };
                let delay = match (cur, urgency) {
                    (Some(Armed { urgency: SaveUrgency::Normal, .. }), _)
                    | (Some(Armed { urgency: SaveUrgency::Title, .. }), SaveUrgency::Title) => return SaveEffect::None,
                    (_, SaveUrgency::Normal) => SAVE_DELAY,
                    (None, SaveUrgency::Title) => self
                        .last_write
                        .map_or(TITLE_SAVE_DELAY, |at| (at + TITLE_SAVE_COOLDOWN).saturating_duration_since(now).max(TITLE_SAVE_DELAY)),
                };
                self.next_gen = self.next_gen.wrapping_add(1);
                let armed = Armed { urgency, generation: self.next_gen };
                match &mut self.phase {
                    SavePhase::Writing { next, .. } => *next = Some(armed),
                    phase => *phase = SavePhase::Armed(armed),
                }
                SaveEffect::SpawnTimer(delay, armed.generation)
            }
            SaveEvent::SpawnFailed(g) => {
                match &mut self.phase {
                    SavePhase::Armed(a) if a.generation == g => self.phase = SavePhase::Idle,
                    SavePhase::Writing { next, .. } if next.is_some_and(|a| a.generation == g) => *next = None,
                    _ => {}
                }
                SaveEffect::None
            }
            SaveEvent::Begin { expected, has_snapshots } => {
                if let Some(want) = expected
                    && !matches!(self.phase, SavePhase::Armed(a) if a.generation == want)
                {
                    return SaveEffect::None;
                }
                if !has_snapshots {
                    self.phase = SavePhase::Idle;
                    return SaveEffect::None;
                }
                let full = expected.is_none();
                self.phase = SavePhase::Writing { full, upgrade: false, next: None };
                SaveEffect::Write(full)
            }
            SaveEvent::CheckUpgrade => match &mut self.phase {
                SavePhase::Writing { full: false, upgrade, .. } if *upgrade => {
                    *upgrade = false;
                    SaveEffect::Upgrade
                }
                _ => SaveEffect::None,
            },
            SaveEvent::Finish { wrote_any, now } => {
                if wrote_any { self.last_write = Some(now); }
                self.phase = match self.phase {
                    SavePhase::Writing { next: Some(a), .. } => SavePhase::Armed(a),
                    _ => SavePhase::Idle,
                };
                SaveEffect::None
            }
            SaveEvent::Flush { has_snapshots } => match self.phase {
                SavePhase::Idle if !has_snapshots => SaveEffect::None,
                SavePhase::Writing { full, .. } => {
                    self.phase = SavePhase::Writing { full, upgrade: !full, next: None };
                    SaveEffect::SpawnFlush
                }
                SavePhase::Idle | SavePhase::Armed(_) | SavePhase::Flushing => {
                    self.phase = SavePhase::Flushing;
                    SaveEffect::SpawnFlush
                }
            },
            #[cfg(not(target_arch = "wasm32"))]
            SaveEvent::FlushSpawnFailed => {
                if self.phase == SavePhase::Flushing { self.phase = SavePhase::Idle; }
                SaveEffect::None
            }
        }
    }
}

/// The newest snapshot of each server waiting to be written, and its debounce schedule. Structural
/// changes wait 1 s; passive OSC title updates coalesce over 60–300 s (close/quit flushes at once).
static PENDING: std::sync::Mutex<PendingSaves> = std::sync::Mutex::new(PendingSaves::new());
/// Held across a take and its writes, so an older capture never lands after a newer one.
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pending() -> std::sync::MutexGuard<'static, PendingSaves> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn save(mut snapshot: Snapshot, urgency: SaveUrgency) {
    let effect = {
        let mut p = pending();
        let mut merged_urgency = urgency;
        p.snapshots.retain(|s| {
            if s.server == snapshot.server {
                if s.urgency == SaveUrgency::Normal { merged_urgency = SaveUrgency::Normal; }
                false
            } else {
                true
            }
        });
        snapshot.urgency = merged_urgency;
        p.snapshots.push(snapshot);
        p.step(SaveEvent::Queued { urgency: merged_urgency, now: rune::time::Instant::now() })
    };
    if let SaveEffect::SpawnTimer(delay, g) = effect
        // No task thread: the next save tries again, and a flush writes it.
        && rune::task::spawn_after("terminal-saves", delay, move || write_pending(Some(g))).is_err()
    {
        pending().step(SaveEvent::SpawnFailed(g));
    }
}

fn write_pending(expected: Option<u64>) {
    let _writing = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (waiting, full_capture) = {
        let mut p = pending();
        let has_snapshots = !p.snapshots.is_empty();
        let SaveEffect::Write(full) = p.step(SaveEvent::Begin { expected, has_snapshots }) else { return };
        (std::mem::take(&mut p.snapshots), full)
    };
    let mut wrote_any = false;
    for snap in &waiting { wrote_any |= snap.write(full_capture); }
    // If `flush()` entered during a partial timer save, upgrade non-superseded snapshots before releasing `WRITING`.
    let upgrade = matches!(pending().step(SaveEvent::CheckUpgrade), SaveEffect::Upgrade);
    if upgrade {
        for snap in &waiting {
            let superseded = pending().snapshots.iter().any(|s| s.server == snap.server);
            if !superseded { wrote_any |= snap.write(true); }
        }
    }
    pending().step(SaveEvent::Finish { wrote_any, now: rune::time::Instant::now() });
}

/// A window closes or the app quits: the saves waiting (or currently in flight) land in storage
/// with full VT scrollback capture (up to a second), before the storage's own flush.
pub fn flush() {
    let should_flush = {
        let mut p = pending();
        let has_snapshots = !p.snapshots.is_empty();
        matches!(p.step(SaveEvent::Flush { has_snapshots }), SaveEffect::SpawnFlush)
    };
    if !should_flush { return; }
    #[cfg(target_arch = "wasm32")]
    write_pending(None);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        if rune::task::spawn("terminal-saves", move || { write_pending(None); done.send(()).ok(); }).is_ok() {
            wait.recv_timeout(Duration::from_secs(1)).ok();
        } else {
            pending().step(SaveEvent::FlushSpawnFailed);
        }
    }
}

/// Whether the stored workspaces have been taken in (`plugin.terminal` loads after the first frame).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Saved {
    /// A run that keeps nothing.
    #[default]
    Off,
    /// Server `server`'s rows are wanted; they come in when the dock first needs a workspace.
    Waiting { server: String },
    Taken,
}

/// Asks for the saved terminal workspaces of `server_base`: their rows load on the storage
/// thread after the first frame, and come in when a dock first needs one. Nothing is read here.
pub fn load_persisted_terminals(host: &mut dyn TerminalSurfaceHost, server_base: &str) {
    if !host.persists() { return; }
    host.terminal_mut().saved = Saved::Waiting { server: server_base.to_owned() };
    host.load_storage_namespace(NAMESPACE);
}

/// The stored workspaces, once their rows are in memory.
/// Retains only hash digests in `CACHE` and metadata-only `StoredWorkspace`s in `pane.stored`
/// (live `PersistentPty` scrollback lives on the server; offline hydration reads buffers lazily).
fn take_stored_terminals(host: &mut dyn TerminalSurfaceHost) {
    let Saved::Waiting { server } = &host.terminal().saved else { return };
    let Some(rows) = host.storage_items(NAMESPACE) else { return };
    let server = server.clone();
    host.terminal_mut().saved = Saved::Taken;
    let prefix = format!("workspace:{server}:");
    let mut seeded = Vec::new();
    let mut had_skipped = false;
    for (key, value) in rows {
        if !key.starts_with(&prefix) { continue; }
        let Some(dir) = row_dir(&key, &server) else { had_skipped = true; continue; };
        let Ok(v) = serde_json::from_str::<Value>(&value) else { had_skipped = true; continue; };
        let sw = StoredWorkspace::from_json_meta(&v);
        if sw.all.is_empty() { had_skipped = true; continue; }
        seeded.push((key, WorkspaceMeta::from_stored(&sw), RowDigest::of(&value)));
        let ws_key = workspace_key(&server, &dir);
        if host.terminal().workspaces.contains_key(&ws_key) {
            continue;
        }
        let pane = host.terminal_mut();
        pane.touch_lru(&ws_key);
        pane.stored.entry(ws_key).or_insert(sw);
    }
    with_cache(|map| {
        let entry = map.entry(server).or_default();
        if entry.synced { return; }
        for (key, meta, digest) in seeded { entry.rows.entry(key).or_insert(CachedRow { meta, digest, incomplete: false }); }
        (entry.had_skipped_rows, entry.synced) = (entry.had_skipped_rows || had_skipped, true);
    });
}

/// Returns `true` when `ws_key` has unsaved metadata relative to `CACHE` on a persisting host.
pub(crate) fn workspace_needs_save(host: &dyn TerminalSurfaceHost, ws_key: &str) -> bool {
    if !host.persists() || host.terminal_storage_writer().is_none() { return false; }
    let Some(server) = host.live_server() else { return false };
    let Some((srv, dir)) = ws_key.split_once('\0').filter(|(s, _)| *s == server.base) else { return false };
    let Some(ws) = host.terminal().workspaces.get(ws_key).filter(|w| !w.tabs.is_empty()) else { return false };
    let key = row_key(srv, dir);
    let meta = WorkspaceMeta::from_iter(ws.active.as_deref(), ws.tabs.iter().map(|t| (t.id.as_str(), t.title.as_str(), t.title_number, t.custom_title)));
    let Ok(guard) = CACHE.try_lock() else { return true };
    let cached = guard.as_ref().and_then(|m| m.get(srv)).and_then(|sc| sc.rows.get(&key));
    !cached.is_some_and(|row| row.meta == meta && !row.incomplete)
}

/// Hands what the window's terminals hold for its server to the saver thread, which captures
/// the open ones (their 2,000-row buffers) and writes their rows a second later.
pub fn queue_terminal_save(host: &mut dyn TerminalSurfaceHost) { queue_terminal_save_with(host, SaveUrgency::Normal); }

/// Passive OSC title updates coalesce over a longer cooldown so animated terminal titles never
/// rewrite every open workspace's 2,000-row VT buffers every second.
pub fn queue_terminal_title_save(host: &mut dyn TerminalSurfaceHost) { queue_terminal_save_with(host, SaveUrgency::Title); }

fn queue_terminal_save_with(host: &mut dyn TerminalSurfaceHost, urgency: SaveUrgency) {
    if !host.persists() { return; }
    take_stored_terminals(host);
    let (Some(server), Some(writer)) = (host.live_server(), host.terminal_storage_writer()) else { return };
    let (reader, server_base) = (host.terminal_storage_reader(), server.base.clone());
    let prefix = format!("{server_base}\0");
    let pane = host.terminal();
    let unhydrated = pane
        .stored
        .iter()
        .filter_map(|(k, sw)| Some((k.strip_prefix(&prefix)?.to_owned(), sw.clone())).filter(|(_, sw)| !sw.all.is_empty()))
        .collect();
    let (mut live, mut empty) = (Vec::new(), Vec::new());
    for (k, ws) in &pane.workspaces {
        let Some(dir) = k.strip_prefix(&prefix) else { continue };
        if ws.tabs.is_empty() {
            empty.push(dir.to_owned());
            continue;
        }
        live.push(PendingWorkspaceCapture {
            directory: dir.to_owned(),
            active: ws.active.clone(),
            tabs: ws
                .tabs
                .iter()
                .map(|t| PendingTabCapture {
                    id: t.id.clone(), title: t.title.clone(), title_number: t.title_number, custom_title: t.custom_title,
                    detached_size: t.session.detached_grid_size(), handle: t.session.persist_handle(),
                })
                .collect(),
        });
    }
    let storage_ready = matches!(pane.saved, Saved::Taken);
    save(Snapshot { server: server_base, unhydrated, live, empty, writer, reader, urgency, storage_ready }, urgency);
}

/// Loads a workspace on first dock access: on a live server, the session's running
/// terminals in the order this window last kept them (others the server has join at the
/// end, as in Desktop's strip); elsewhere, the stored recordings.
pub fn ensure_terminal_workspace_hydrated(host: &mut dyn TerminalSurfaceHost, ws_key: &str) -> bool {
    if host.terminal().workspaces.contains_key(ws_key) { return false; }
    take_stored_terminals(host);
    if host.persists()
        && matches!(host.terminal().saved, Saved::Waiting { .. })
        && host.storage_namespace_pending(NAMESPACE)
    {
        host.load_storage_namespace(NAMESPACE);
        return false;
    }
    if ops::live_terminals(host).is_some() { return hydrate_from_server(host, ws_key); }
    let needs_buffers = match host.terminal().stored.get(ws_key) {
        Some(s) if !s.all.is_empty() => s.all.iter().any(|p| p.buffer.is_none()),
        Some(_) => {
            host.terminal_mut().stored.remove(ws_key);
            return false;
        }
        None => return false,
    };
    // Offline/recording restore: fetch persisted VT buffers lazily; if cold rows were evicted,
    // wait for deduplicated async rehydration instead of opening with empty buffers.
    let raw = if host.persists() && needs_buffers {
        let found = ws_key.split_once('\0').and_then(|(server, dir)| host.read_json(NAMESPACE, &row_key(server, dir)));
        if found.is_none() && host.storage_namespace_pending(NAMESPACE) {
            host.load_storage_namespace(NAMESPACE);
            return false;
        }
        found
    } else {
        None
    };
    let Some(mut stored) = host.terminal_mut().stored.remove(ws_key).filter(|s| !s.all.is_empty()) else { return false };
    if let Some(raw) = raw {
        fill_missing_buffers(&mut stored.all, &raw);
    }

    let theme = host.terminal_theme(ops::terminal_dark(host));
    let (_, directory) = ops::terminal_session_dir(host, ws_key);
    let waker = ops::terminal_waker(host);
    host.terminal_mut().touch_lru(ws_key);

    let tabs: Vec<TerminalTab> = stored
        .all
        .into_iter()
        .filter_map(|item| {
            let cfg = TerminalConfig { cols: item.cols.unwrap_or(80), rows: item.rows.unwrap_or(24), theme: theme.clone(), ..TerminalConfig::default() };
            let (session, handle) = TerminalSession::spawn_stream(cfg, Some(item.to_restore_state()), waker.clone()).ok()?;
            Some(TerminalTab {
                id: item.id, title: item.title, title_number: item.title_number, custom_title: item.custom_title,
                session: TabSession::attached(session), backend: TabBackend::Stream(handle),
                scroll_px_accum: 0.0, drag: mount::TextDrag::Idle, edge_scroll: None,
                mount: mount::Mount::Live { connection: 0 }, fit: Cell::new(mount::Fit::Unmeasured),
                preedit: None, cwd: directory.clone(), find: None, focused: Cell::new(false),
                hover: HoverLink::None, quote_source: Cell::new(None), retained: crate::retained::TabRetained::default(),
            })
        })
        .collect();

    if tabs.is_empty() { return false; }
    let active = resolve_active(stored.active.as_deref(), tabs.iter().map(|t| t.id.as_str()));
    host.terminal_mut().workspaces.insert(ws_key.to_owned(), TerminalWorkspace { directory, active, tabs, ..TerminalWorkspace::default() });
    true
}

fn hydrate_from_server(host: &mut dyn TerminalSurfaceHost, ws_key: &str) -> bool {
    let stored = host.terminal_mut().stored.remove(ws_key).unwrap_or_default();
    let (session_id, directory) = ops::terminal_session_dir(host, ws_key);
    host.terminal_mut().touch_lru(ws_key);
    // The server lists them off this thread (`calls::listed` takes the answer): none shows yet.
    let ws = TerminalWorkspace { directory, call: calls::Call::Listing, ..TerminalWorkspace::default() };
    host.terminal_mut().workspaces.insert(ws_key.to_owned(), ws);
    calls::list(host, ws_key, session_id, stored);
    false
}
