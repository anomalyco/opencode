//! Per-workspace terminal persistence, one row per workspace in the app's database (`plugin.terminal`),
//! matching OpenCode Desktop's `packages/gui-extensions/src/terminal/state.ts` & `model.ts`:
//! `active`, `all` tabs (`id`, `title`, `titleNumber`, `customTitle`, `cols`, `rows`, `scrollY`,
//! `cursor`, and 2,000-row serialized VT `buffer`), lazy workspace hydration, and saves captured and
//! written on a thread of their own, a second after the first change. The UI thread reads and writes
//! nothing.

mod codec;
mod schedule;

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use terminal::{SessionPersistHandle, TerminalConfig, TerminalSession};

pub use self::codec::{StoredPty, StoredWorkspace, number_from_title, split_workspace_row_key};
pub use self::schedule::flush;
use self::codec::{RowDigest, WorkspaceMeta, decode_encoded_dir, fill_missing_buffers, resolve_active, row_key};
use self::schedule::{SaveUrgency, save};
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

/// Background-thread callback that updates every workspace row of `namespace` belonging to exact
/// `server` (matched via [`split_workspace_row_key`], so `https://host` never prunes a sibling
/// port such as `https://host:4096`): when `prune_omitted` is true (snapshot taken after stored
/// workspaces loaded), omitted keys for `server` are deleted (evicted or skipped corrupt rows);
/// [`BatchRow::Keep`] leaves the existing row untouched, [`BatchRow::Set`] writes new JSON, and
/// [`BatchRow::Delete`] deletes.
pub type StorageBatchWriter = fn(namespace: &'static str, server: String, rows: Vec<(String, BatchRow)>, prune_omitted: bool);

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
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_cache_bytes() }
    #[cfg(not(target_arch = "wasm32"))] { cache_estimated_bytes_impl() }
}

pub(crate) fn cache_estimated_bytes_impl() -> usize {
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
    cache_bytes.saturating_add(schedule::pending_estimated_bytes())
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
            let json = serde_json::to_string(sw).unwrap_or_default();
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
            if !preserved.is_empty() {
                let total = reused_kept.len() + preserved.len();
                if total <= 16 {
                    for k in preserved {
                        if !reused_kept.contains(&k) {
                            reused_kept.push(k);
                        }
                    }
                } else {
                    let keep: Vec<bool> = {
                        let mut seen = FxHashSet::with_capacity_and_hasher(total, Default::default());
                        seen.extend(reused_kept.iter().map(String::as_str));
                        preserved.iter().map(|k| seen.insert(k.as_str())).collect()
                    };
                    reused_kept.extend(
                        preserved
                            .into_iter()
                            .zip(keep)
                            .filter_map(|(k, include)| include.then_some(k)),
                    );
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
        (self.writer)(NAMESPACE, self.server.clone(), rows, self.storage_ready);
        true
    }
}

/// Whether the stored workspaces have been taken in (`plugin.terminal` loads after the first frame).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Saved {
    /// A run that keeps nothing.
    #[default]
    Off,
    /// `plugin.terminal` has not been ingested yet; all servers' rows come in together when a
    /// dock first needs a workspace, and `server` is marked synced even when it has no rows.
    Waiting { server: String },
    Taken,
}

/// Asks for the saved terminal workspaces (`plugin.terminal`): their rows load on the storage
/// thread after the first frame, and come in for every server when a dock first needs one.
/// Nothing is read here. Already-ingested panes stay [`Saved::Taken`] across subsequent calls.
pub fn load_persisted_terminals(host: &mut dyn TerminalSurfaceHost, server_base: &str) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_load_persisted(host, server_base); }
    #[cfg(not(target_arch = "wasm32"))] { load_persisted_terminals_impl(host, server_base); }
}

pub(crate) fn load_persisted_terminals_impl(host: &mut dyn TerminalSurfaceHost, server_base: &str) {
    if !host.persists() { return; }
    if !matches!(host.terminal().saved, Saved::Taken) {
        host.terminal_mut().saved = Saved::Waiting { server: server_base.to_owned() };
    }
    host.load_storage_namespace(NAMESPACE);
}

/// The stored workspaces across every server, once their rows are in memory.
/// Retains only hash digests in `CACHE` and metadata-only `StoredWorkspace`s in `pane.stored`
/// (live `PersistentPty` scrollback lives on the server; offline hydration reads buffers lazily).
/// Cold unhydrated rows are capped per server at [`crate::MAX_TERMINAL_WORKSPACES`] and never
/// enter `pane.lru_order`, so slow async hydration cannot evict a newly opened live workspace.
fn take_stored_terminals(host: &mut dyn TerminalSurfaceHost) {
    let Saved::Waiting { server } = &host.terminal().saved else { return };
    let Some(rows) = host.storage_items(NAMESPACE) else { return };
    let boot_server = server.clone();
    let pane = host.terminal_mut();
    pane.saved = Saved::Taken;
    // Server bases come from this app's own persisted row/workspace keys (trusted), so Fx hashing.
    let mut counts: FxHashMap<String, usize> = FxHashMap::default();
    for (k, ws) in &pane.workspaces {
        if !ws.tabs.is_empty()
            && let Some((srv, _)) = k.split_once('\0')
        {
            *counts.entry(srv.to_owned()).or_default() += 1;
        }
    }
    for (k, sw) in &pane.stored {
        if !sw.all.is_empty()
            && !pane.workspaces.contains_key(k)
            && let Some((srv, _)) = k.split_once('\0')
        {
            *counts.entry(srv.to_owned()).or_default() += 1;
        }
    }
    let mut seeded_by_server: FxHashMap<String, Vec<(String, WorkspaceMeta, RowDigest)>> = FxHashMap::default();
    let mut skipped_servers: FxHashSet<String> = FxHashSet::default();
    for (key, value) in rows {
        let Some((row_server, encoded)) = split_workspace_row_key(&key) else { continue };
        let Some(dir) = decode_encoded_dir(encoded) else {
            skipped_servers.insert(row_server.to_owned());
            continue;
        };
        let Ok(sw) = StoredWorkspace::parse_meta_str(&value) else {
            skipped_servers.insert(row_server.to_owned());
            continue;
        };
        if sw.all.is_empty() {
            skipped_servers.insert(row_server.to_owned());
            continue;
        }
        let srv = row_server.to_owned();
        let ws_key = workspace_key(&srv, &dir);
        seeded_by_server.entry(srv.clone()).or_default().push((
            key,
            WorkspaceMeta::from_stored(&sw),
            RowDigest::of(&value),
        ));
        if pane.workspaces.contains_key(&ws_key) || pane.stored.contains_key(&ws_key) {
            continue;
        }
        let count = counts.entry(srv).or_default();
        if *count >= crate::MAX_TERMINAL_WORKSPACES {
            continue;
        }
        *count += 1;
        pane.stored.insert(ws_key, sw);
    }
    with_cache(|map| {
        for (srv, seeded) in seeded_by_server {
            let entry = map.entry(srv).or_default();
            if entry.synced { continue; }
            for (key, meta, digest) in seeded {
                entry.rows.entry(key).or_insert(CachedRow { meta, digest, incomplete: false });
            }
            entry.synced = true;
        }
        for srv in skipped_servers {
            let entry = map.entry(srv).or_default();
            entry.had_skipped_rows = true;
            entry.synced = true;
        }
        map.entry(boot_server).or_default().synced = true;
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
pub fn queue_terminal_save(host: &mut dyn TerminalSurfaceHost) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_queue_save(host, false); }
    #[cfg(not(target_arch = "wasm32"))] { queue_terminal_save_impl(host); }
}

pub(crate) fn queue_terminal_save_impl(host: &mut dyn TerminalSurfaceHost) { queue_terminal_save_with(host, SaveUrgency::Normal); }

/// Passive OSC title updates coalesce over a longer cooldown so animated terminal titles never
/// rewrite every open workspace's 2,000-row VT buffers every second.
pub fn queue_terminal_title_save(host: &mut dyn TerminalSurfaceHost) {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_queue_save(host, true); }
    #[cfg(not(target_arch = "wasm32"))] { queue_terminal_save_with(host, SaveUrgency::Title); }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn queue_save_flag_impl(host: &mut dyn TerminalSurfaceHost, title_only: bool) {
    queue_terminal_save_with(host, if title_only { SaveUrgency::Title } else { SaveUrgency::Normal });
}

fn prune_excess_stored(host: &mut dyn TerminalSurfaceHost, prefix: &str) {
    let victims = {
        let pane = host.terminal();
        let live_count = pane
            .workspaces
            .iter()
            .filter(|(k, ws)| k.starts_with(prefix) && !ws.tabs.is_empty())
            .count();
        let is_unhydrated = |k: &str, sw: &StoredWorkspace| {
            k.starts_with(prefix) && !sw.all.is_empty() && !pane.workspaces.contains_key(k)
        };
        let stored_count = pane.stored.iter().filter(|(k, sw)| is_unhydrated(k.as_str(), sw)).count();
        let excess = live_count.saturating_add(stored_count).saturating_sub(crate::MAX_TERMINAL_WORKSPACES);
        if excess == 0 {
            return;
        }
        let mut keys: Vec<String> = pane
            .stored
            .iter()
            .filter(|(k, sw)| is_unhydrated(k.as_str(), sw))
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        keys.truncate(excess);
        keys
    };
    if victims.is_empty() {
        return;
    }
    let pane = host.terminal_mut();
    for k in &victims {
        pane.stored.remove(k);
    }
    pane.lru_order.retain(|k| !victims.contains(k));
}

fn queue_terminal_save_with(host: &mut dyn TerminalSurfaceHost, urgency: SaveUrgency) {
    if !host.persists() { return; }
    take_stored_terminals(host);
    let (Some(server), Some(writer)) = (host.live_server(), host.terminal_storage_writer()) else { return };
    let (reader, server_base) = (host.terminal_storage_reader(), server.base.clone());
    let prefix = format!("{server_base}\0");
    prune_excess_stored(host, &prefix);
    let pane = host.terminal();
    let unhydrated = pane
        .stored
        .iter()
        .filter_map(|(k, sw)| {
            let dir = k.strip_prefix(prefix.as_str())?;
            (!sw.all.is_empty() && !pane.workspaces.contains_key(k)).then(|| (dir.to_owned(), sw.clone()))
        })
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
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_ensure_hydrated(host, ws_key) }
    #[cfg(not(target_arch = "wasm32"))] { ensure_terminal_workspace_hydrated_impl(host, ws_key) }
}

pub(crate) fn ensure_terminal_workspace_hydrated_impl(host: &mut dyn TerminalSurfaceHost, ws_key: &str) -> bool {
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
                scroll_px_accum: Cell::new(0.0), drag: Cell::new(mount::TextDrag::Idle), edge_scroll: Cell::new(None),
                mount: mount::Mount::Live { connection: 0 }, fit: Cell::new(mount::Fit::Unmeasured),
                preedit: None, cwd: directory.clone(), find: None, focused: Cell::new(false),
                hover: Cell::new(HoverLink::None), quote_source: Cell::new(None), retained: crate::retained::TabRetained::default(),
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
