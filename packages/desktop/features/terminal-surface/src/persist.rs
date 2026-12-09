//! Per-workspace terminal persistence, one row per workspace in the app's database (`plugin.terminal`),
//! matching OpenCode Desktop's `packages/gui-extensions/src/terminal/state.ts` & `model.ts`:
//! `active`, `all` tabs (`id`, `title`, `titleNumber`, `customTitle`, `cols`, `rows`, `scrollY`,
//! `cursor`, and 2,000-row serialized VT `buffer`), lazy workspace hydration, and saves captured and
//! written on a thread of their own, a second after the first change. The UI thread reads and writes
//! nothing.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use serde_json::{Value, json};
use terminal::{RestoreState, SessionPersistHandle, TerminalConfig, TerminalSession};

use crate::{
    HoverLink, MAX_TERMINAL_WORKSPACES, TabBackend, TerminalSurfaceHost, TerminalTab, TerminalWorkspace, calls, mount,
    ops, workspace_key,
};

/// The storage namespace the workspaces live in (Desktop's terminal plugin's), one row each.
pub const NAMESPACE: &str = "plugin.terminal";

/// Background-thread callback that replaces every row of `namespace` starting with `prefix`:
/// keys omitted from `rows` are deleted (evicted workspaces), `Some(v)` sets, and `None` deletes.
pub type StorageBatchWriter = fn(namespace: &'static str, prefix: String, rows: Vec<(String, Option<String>)>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPty {
    pub id: String,
    pub title: String,
    pub title_number: usize,
    pub custom_title: bool,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub scroll_y: Option<usize>,
    pub cursor: Option<i64>,
    pub buffer: Option<String>,
}

impl StoredPty {
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("title".into(), json!(self.title));
        obj.insert("titleNumber".into(), json!(self.title_number));
        if self.custom_title {
            obj.insert("customTitle".into(), json!(true));
        }
        if let Some(c) = self.cols {
            obj.insert("cols".into(), json!(c));
        }
        if let Some(r) = self.rows {
            obj.insert("rows".into(), json!(r));
        }
        if let Some(y) = self.scroll_y {
            obj.insert("scrollY".into(), json!(y));
        }
        if let Some(cur) = self.cursor {
            obj.insert("cursor".into(), json!(cur));
        }
        if let Some(buf) = &self.buffer
            && !buf.is_empty()
        {
            obj.insert("buffer".into(), json!(buf));
        }
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let id = v["id"].as_str()?.trim();
        if id.is_empty() {
            return None;
        }
        let title = v["title"].as_str().unwrap_or("").to_owned();
        let raw_num = v["titleNumber"].as_u64().unwrap_or(0) as usize;
        let title_number = if raw_num > 0 {
            raw_num
        } else {
            number_from_title(&title).unwrap_or(0)
        };
        let custom_title = v["customTitle"].as_bool().unwrap_or(false);
        let cols = v["cols"].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
        let rows = v["rows"].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
        let scroll_y = v["scrollY"].as_u64().map(|n| n as usize);
        let cursor = v["cursor"].as_i64();
        let buffer = v["buffer"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        Some(Self {
            id: id.to_owned(),
            title,
            title_number,
            custom_title,
            cols,
            rows,
            scroll_y,
            cursor,
            buffer,
        })
    }

    pub fn to_restore_state(&self) -> RestoreState {
        RestoreState {
            buffer: self.buffer.as_deref().unwrap_or("").as_bytes().to_vec(),
            cols: self.cols,
            rows: self.rows,
            scroll_y: self.scroll_y,
            cursor: self.cursor,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredWorkspace {
    pub active: Option<String>,
    pub all: Vec<StoredPty>,
}

impl StoredWorkspace {
    pub fn to_json(&self) -> Value {
        let all: Vec<Value> = self.all.iter().map(StoredPty::to_json).collect();
        json!({
            "active": self.active,
            "all": all,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let mut seen = HashSet::new();
        let mut all = Vec::new();
        if let Some(arr) = v["all"].as_array() {
            for item in arr {
                if let Some(pty) = StoredPty::from_json(item)
                    && seen.insert(pty.id.clone())
                {
                    all.push(pty);
                }
            }
        }
        let active = v["active"]
            .as_str()
            .filter(|id| seen.contains(*id))
            .map(str::to_owned)
            .or_else(|| all.first().map(|p| p.id.clone()));
        Self { active, all }
    }
}

pub fn number_from_title(title: &str) -> Option<usize> {
    let rest = title.strip_prefix("Terminal ")?;
    let n: usize = rest.parse().ok()?;
    (1..=MAX_TERMINAL_WORKSPACES).contains(&n).then_some(n)
}

/// A workspace's row, `workspace:<server>:<base64url(directory)>`, as the importer keyed the
/// old `terminals.json`'s.
fn row_key(server_base: &str, dir: &str) -> String {
    format!("workspace:{server_base}:{}", base64url_encode(dir.as_bytes()))
}

fn row_dir(key: &str, server_base: &str) -> Option<String> {
    let encoded = key.strip_prefix("workspace:")?.strip_prefix(server_base)?.strip_prefix(':')?;
    String::from_utf8(base64url_decode(encoded)?).ok()
}

fn base64url_encode(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(char::from(ABC[(n >> 18) as usize & 63]));
        out.push(char::from(ABC[(n >> 12) as usize & 63]));
        if chunk.len() > 1 {
            out.push(char::from(ABC[(n >> 6) as usize & 63]));
        }
        if chunk.len() > 2 {
            out.push(char::from(ABC[n as usize & 63]));
        }
    }
    out
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 4 == 1 {
        return None;
    }
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(u32::from(c - b'A')),
        b'a'..=b'z' => Some(u32::from(c - b'a' + 26)),
        b'0'..=b'9' => Some(u32::from(c - b'0' + 52)),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for chunk in b.chunks(4) {
        let v0 = val(chunk[0])?;
        let v1 = val(chunk[1])?;
        match chunk.len() {
            2 => {
                let n = (v0 << 18) | (v1 << 12);
                out.push((n >> 16) as u8);
            }
            3 => {
                let v2 = val(chunk[2])?;
                let n = (v0 << 18) | (v1 << 12) | (v2 << 6);
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
            }
            _ => {
                let v2 = val(chunk[2])?;
                let v3 = val(chunk[3])?;
                let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
                out.push(n as u8);
            }
        }
    }
    Some(out)
}

#[derive(Clone)]
struct PendingTabCapture {
    id: String,
    title: String,
    title_number: usize,
    custom_title: bool,
    handle: SessionPersistHandle,
}

#[derive(Clone)]
struct PendingWorkspaceCapture {
    directory: String,
    active: Option<String>,
    tabs: Vec<PendingTabCapture>,
}

/// `(id, title, title_number, custom_title)` — lightweight metadata fingerprint without VT buffers.
type TabMeta = (String, String, usize, bool);

#[derive(Clone, PartialEq, Eq)]
struct WorkspaceMeta {
    active: Option<String>,
    tabs: Vec<TabMeta>,
}

impl WorkspaceMeta {
    fn from_iter<'a>(active: Option<&str>, tabs: impl Iterator<Item = (&'a str, &'a str, usize, bool)>) -> Self {
        let tabs: Vec<TabMeta> = tabs.map(|(id, t, n, c)| (id.to_owned(), t.to_owned(), n, c)).collect();
        let active = active
            .filter(|id| tabs.iter().any(|t| t.0 == *id))
            .map(str::to_owned)
            .or_else(|| tabs.first().map(|t| t.0.clone()));
        Self { active, tabs }
    }

    fn from_stored(sw: &StoredWorkspace) -> Self {
        Self::from_iter(sw.active.as_deref(), sw.all.iter().map(|t| (t.id.as_str(), t.title.as_str(), t.title_number, t.custom_title)))
    }

    fn from_pending(ws: &PendingWorkspaceCapture) -> Self {
        Self::from_iter(ws.active.as_deref(), ws.tabs.iter().map(|t| (t.id.as_str(), t.title.as_str(), t.title_number, t.custom_title)))
    }

    /// True when tab IDs, order, and active selection match (only tab titles/flags changed).
    fn is_title_only_diff(&self, other: &Self) -> bool {
        self.active == other.active && self.tabs.len() == other.tabs.len() && self.tabs.iter().zip(&other.tabs).all(|(a, b)| a.0 == b.0)
    }
}

struct CachedRow {
    meta: WorkspaceMeta,
    json: String,
    incomplete: bool,
}

#[derive(Default)]
struct ServerCache {
    rows: BTreeMap<String, CachedRow>,
    synced: bool,
    had_skipped_rows: bool,
    last_writer: Option<StorageBatchWriter>,
}

/// Last known `plugin.terminal` rows per server so mid-session saves only capture dirty
/// workspaces, title-only updates reuse cached VT scrollback, and unchanged batches skip writes.
static CACHE: std::sync::Mutex<Option<HashMap<String, ServerCache>>> = std::sync::Mutex::new(None);

fn with_cache<R>(f: impl FnOnce(&mut HashMap<String, ServerCache>) -> R) -> R {
    let mut guard = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(HashMap::new))
}

fn load_cached_tabs(server: &str, key: &str) -> HashMap<String, StoredPty> {
    let json = with_cache(|m| m.get(server).and_then(|s| s.rows.get(key)).map(|r| r.json.clone()));
    json.and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .map(|v| StoredWorkspace::from_json(&v).all.into_iter().map(|p| (p.id.clone(), p)).collect())
        .unwrap_or_default()
}

fn patch_tab(mut p: StoredPty, t: &PendingTabCapture) -> StoredPty {
    (p.title, p.title_number, p.custom_title) = (t.title.clone(), t.title_number, t.custom_title);
    p
}

/// Builds a `StoredWorkspace` and reports whether any native live capture timed out.
/// When `patch_only` is `true`, cached VT buffers are reused without calling `capture()`.
/// On a live capture timeout (`None`), any previously cached VT buffer is preserved lazily.
fn materialize_workspace(
    server: &str,
    key: &str,
    ws: &PendingWorkspaceCapture,
    patch_only: bool,
    timeout: Duration,
) -> (StoredWorkspace, bool) {
    let mut prev: Option<HashMap<String, StoredPty>> = patch_only.then(|| load_cached_tabs(server, key));
    let mut had_timeout = false;
    let all: Vec<StoredPty> = ws.tabs.iter().map(|t| {
        if patch_only && let Some(p) = prev.as_mut().and_then(|m| m.remove(&t.id)) {
            return patch_tab(p, t);
        }
        let snap = t.handle.capture(timeout);
        if snap.is_none() {
            had_timeout |= cfg!(not(target_arch = "wasm32"));
            if let Some(p) = prev.get_or_insert_with(|| load_cached_tabs(server, key)).remove(&t.id) {
                return patch_tab(p, t);
            }
        }
        StoredPty {
            id: t.id.clone(),
            title: t.title.clone(),
            title_number: t.title_number,
            custom_title: t.custom_title,
            cols: snap.as_ref().map(|p| p.cols),
            rows: snap.as_ref().map(|p| p.rows),
            scroll_y: snap.as_ref().map(|p| p.scroll_y as usize),
            cursor: snap.as_ref().map(|p| p.cursor),
            buffer: snap.as_ref().filter(|p| !p.buffer.is_empty()).map(|p| String::from_utf8_lossy(&p.buffer).into_owned()),
        }
    }).collect();
    let active = ws.active.as_ref().filter(|id| all.iter().any(|p| &p.id == *id)).cloned().or_else(|| all.first().map(|p| p.id.clone()));
    (StoredWorkspace { active, all }, had_timeout)
}

/// One server's workspaces as a save found them: the ones not opened this run as they were
/// read, the open ones to capture from their terminals, and the folders whose last tab closed.
struct Snapshot {
    server: String,
    unhydrated: Vec<(String, StoredWorkspace)>,
    live: Vec<PendingWorkspaceCapture>,
    empty: Vec<String>,
    writer: StorageBatchWriter,
    urgency: SaveUrgency,
    storage_ready: bool,
}

impl Snapshot {
    /// Captures dirty open terminals (or all on explicit close/quit `full_capture`) and writes
    /// only when serialized bytes or the row set changed. Returns `true` when `writer` ran.
    fn write(&self, full_capture: bool) -> bool {
        let timeout = Duration::from_millis(100);
        let mut deleted: HashSet<String> = self.empty.iter().map(|d| row_key(&self.server, d)).collect();
        let live_keys: HashSet<String> =
            self.live.iter().map(|p| row_key(&self.server, &p.directory)).filter(|k| !deleted.contains(k)).collect();
        let (mut reused, mut stale, mut plan) = (Vec::new(), Vec::new(), Vec::new());

        with_cache(|map| {
            let prev = map.get(&self.server);
            for (dir, sw) in &self.unhydrated {
                let key = row_key(&self.server, dir);
                if deleted.contains(&key) || live_keys.contains(&key) { continue; }
                let meta = WorkspaceMeta::from_stored(sw);
                if prev.and_then(|c| c.rows.get(&key)).is_some_and(|r| r.meta == meta) { reused.push(key); } else { stale.push((key, meta, sw)); }
            }
            for pending in &self.live {
                let key = row_key(&self.server, &pending.directory);
                if deleted.contains(&key) { continue; }
                let meta = WorkspaceMeta::from_pending(pending);
                if !full_capture && let Some(c) = prev.and_then(|s| s.rows.get(&key)) {
                    if c.meta == meta && (!c.incomplete || self.urgency == SaveUrgency::Title) { reused.push(key); continue; }
                    if self.urgency == SaveUrgency::Title || (!c.incomplete && c.meta.is_title_only_diff(&meta)) {
                        plan.push((key, true, c.incomplete, pending));
                        continue;
                    }
                }
                plan.push((key, false, false, pending));
            }
        });

        let mut updated: BTreeMap<String, Option<CachedRow>> = stale
            .into_iter()
            .map(|(k, meta, sw)| (k, Some(CachedRow { meta, json: sw.to_json().to_string(), incomplete: false })))
            .collect();
        for (key, patch_only, was_incomplete, pending) in plan {
            let (sw, had_timeout) = materialize_workspace(&self.server, &key, pending, patch_only, timeout);
            let incomplete = had_timeout || (patch_only && was_incomplete);
            let row = (!sw.all.is_empty()).then(|| CachedRow { meta: WorkspaceMeta::from_stored(&sw), json: sw.to_json().to_string(), incomplete });
            updated.insert(key, row);
        }

        let rows_to_write = with_cache(|map| {
            let entry = map.entry(self.server.clone()).or_default();
            let mut kept: HashSet<String> = reused.into_iter().filter(|k| entry.rows.contains_key(k)).collect();
            kept.extend(updated.iter().filter_map(|(k, v)| v.as_ref().map(|_| k.clone())));
            let changed = !entry.synced
                || entry.had_skipped_rows
                || entry.last_writer.is_some_and(|w| !std::ptr::fn_addr_eq(w, self.writer))
                || entry.rows.len() != kept.len()
                || entry.rows.keys().any(|k| !kept.contains(k))
                || updated.iter().any(|(k, opt)| match (opt, entry.rows.get(k)) {
                    (Some(r), Some(p)) => r.json != p.json,
                    (Some(_), None) | (None, Some(_)) => true,
                    (None, None) => false,
                });
            if !changed {
                for (k, opt) in updated {
                    if let (Some(r), Some(p)) = (opt, entry.rows.get_mut(&k)) { p.incomplete = r.incomplete; }
                }
                return None;
            }
            entry.rows.retain(|k, _| kept.contains(k));
            for (k, opt) in updated {
                if let Some(row) = opt { entry.rows.insert(k, row); } else { deleted.insert(k); }
            }
            entry.last_writer = Some(self.writer);
            if self.storage_ready { (entry.synced, entry.had_skipped_rows) = (true, false); }
            // Keep non-evicted keys (`StorageBatchWriter` deletes omitted ones); identical JSON skips SQLite writes.
            let mut rows: Vec<_> = entry.rows.iter().map(|(k, r)| (k.clone(), Some(r.json.clone()))).collect();
            rows.extend(deleted.into_iter().map(|k| (k, None)));
            Some(rows)
        });

        let Some(rows) = rows_to_write else { return false };
        (self.writer)(NAMESPACE, format!("workspace:{}:", self.server), rows);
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
enum SaveUrgency {
    Normal,
    Title,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SaveTimer {
    #[default]
    Idle,
    Armed { urgency: SaveUrgency, generation: u64 },
}

struct PendingSaves {
    snapshots: Vec<Snapshot>,
    timer: SaveTimer,
    next_gen: u64,
    last_write: Option<rune::time::Instant>,
    in_flight: bool,
    flush_requested: bool,
}

impl PendingSaves {
    const fn new() -> Self {
        Self { snapshots: Vec::new(), timer: SaveTimer::Idle, next_gen: 0, last_write: None, in_flight: false, flush_requested: false }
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
    let delay = match (p.timer, merged_urgency) {
        (SaveTimer::Armed { urgency: SaveUrgency::Normal, .. }, _) => return,
        (SaveTimer::Armed { urgency: SaveUrgency::Title, .. }, SaveUrgency::Title) => return,
        (_, SaveUrgency::Normal) => SAVE_DELAY,
        (SaveTimer::Idle, SaveUrgency::Title) => {
            let now = rune::time::Instant::now();
            p.last_write
                .map(|at| (at + TITLE_SAVE_COOLDOWN).saturating_duration_since(now).max(TITLE_SAVE_DELAY))
                .unwrap_or(TITLE_SAVE_DELAY)
        }
    };
    p.next_gen = p.next_gen.wrapping_add(1);
    let generation = p.next_gen;
    p.timer = SaveTimer::Armed { urgency: merged_urgency, generation };
    drop(p);
    // No task thread: the next save tries again, and a flush writes it.
    if rune::task::spawn_after("terminal-saves", delay, move || write_pending(Some(generation))).is_err() {
        let mut p = pending();
        if matches!(p.timer, SaveTimer::Armed { generation: cur, .. } if cur == generation) {
            p.timer = SaveTimer::Idle;
        }
    }
}

fn write_pending(expected: Option<u64>) {
    let _writing = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (waiting, full_capture) = {
        let mut p = pending();
        if let Some(want) = expected
            && !matches!(p.timer, SaveTimer::Armed { generation, .. } if generation == want)
        {
            return;
        }
        p.timer = SaveTimer::Idle;
        let full = expected.is_none() || p.flush_requested;
        if full { p.flush_requested = false; }
        let waiting = std::mem::take(&mut p.snapshots);
        if waiting.is_empty() { return; }
        p.in_flight = true;
        (waiting, full)
    };
    let mut wrote_any = false;
    for snap in &waiting { wrote_any |= snap.write(full_capture); }
    // If `flush()` entered during a partial timer save, upgrade non-superseded snapshots before releasing `WRITING`.
    if !full_capture && std::mem::replace(&mut pending().flush_requested, false) {
        for snap in &waiting {
            if !pending().snapshots.iter().any(|s| s.server == snap.server) {
                wrote_any |= snap.write(true);
            }
        }
    }
    let mut p = pending();
    p.in_flight = false;
    if wrote_any { p.last_write = Some(rune::time::Instant::now()); }
}

/// A window closes or the app quits: the saves waiting (or currently in flight) land in storage
/// with full VT scrollback capture (up to a second), before the storage's own flush.
pub fn flush() {
    {
        let mut p = pending();
        if p.snapshots.is_empty() && !p.in_flight { return; }
        (p.flush_requested, p.timer) = (true, SaveTimer::Idle);
    }
    #[cfg(target_arch = "wasm32")]
    write_pending(None);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        if rune::task::spawn("terminal-saves", move || { write_pending(None); done.send(()).ok(); }).is_ok() {
            wait.recv_timeout(Duration::from_secs(1)).ok();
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
    if !host.persists() {
        return;
    }
    host.terminal_mut().saved = Saved::Waiting { server: server_base.to_owned() };
    host.load_storage_namespace(NAMESPACE);
}

/// The stored workspaces, once their rows are in memory.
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
        let sw = StoredWorkspace::from_json(&v);
        if sw.all.is_empty() { had_skipped = true; continue; }
        seeded.push((key, WorkspaceMeta::from_stored(&sw), value));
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
        for (key, meta, json) in seeded { entry.rows.entry(key).or_insert(CachedRow { meta, json, incomplete: false }); }
        (entry.had_skipped_rows, entry.synced) = (entry.had_skipped_rows || had_skipped, true);
    });
}

/// Hands what the window's terminals hold for its server to the saver thread, which captures
/// the open ones (their 2,000-row buffers) and writes their rows a second later.
pub fn queue_terminal_save(host: &mut dyn TerminalSurfaceHost) {
    queue_terminal_save_with(host, SaveUrgency::Normal);
}

/// Passive OSC title updates coalesce over a longer cooldown so animated terminal titles never
/// rewrite every open workspace's 2,000-row VT buffers every second.
pub fn queue_terminal_title_save(host: &mut dyn TerminalSurfaceHost) {
    queue_terminal_save_with(host, SaveUrgency::Title);
}

fn queue_terminal_save_with(host: &mut dyn TerminalSurfaceHost, urgency: SaveUrgency) {
    if !host.persists() {
        return;
    }
    take_stored_terminals(host);
    let Some(server) = host.live_server() else {
        return;
    };
    let Some(writer) = host.terminal_storage_writer() else {
        return;
    };
    let server_base = server.base.clone();
    let prefix = format!("{server_base}\0");
    let pane = host.terminal();
    let unhydrated = pane
        .stored
        .iter()
        .filter_map(|(k, sw)| Some((k.strip_prefix(&prefix)?.to_owned(), sw.clone())).filter(|(_, sw)| !sw.all.is_empty()))
        .collect();
    let mut live = Vec::new();
    let mut empty = Vec::new();
    for (k, ws) in &pane.workspaces {
        let Some(dir) = k.strip_prefix(&prefix) else {
            continue;
        };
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
                    id: t.id.clone(),
                    title: t.title.clone(),
                    title_number: t.title_number,
                    custom_title: t.custom_title,
                    handle: t.session.persist_handle(),
                })
                .collect(),
        });
    }
    let storage_ready = !matches!(pane.saved, Saved::Waiting { .. });
    save(Snapshot { server: server_base, unhydrated, live, empty, writer, urgency, storage_ready }, urgency);
}

/// Loads a workspace on first dock access: on a live server, the session's running
/// terminals in the order this window last kept them (others the server has join at the
/// end, as in Desktop's strip); elsewhere, the stored recordings.
pub fn ensure_terminal_workspace_hydrated(host: &mut dyn TerminalSurfaceHost, ws_key: &str) -> bool {
    if host.terminal().workspaces.contains_key(ws_key) {
        return false;
    }
    take_stored_terminals(host);
    if ops::live_terminals(host).is_some() {
        return hydrate_from_server(host, ws_key);
    }
    let Some(stored) = host.terminal_mut().stored.remove(ws_key) else {
        return false;
    };
    if stored.all.is_empty() {
        return false;
    }

    let theme = host.terminal_theme(ops::terminal_dark(host));
    let (_, directory) = ops::terminal_session_dir(host, ws_key);
    let waker = ops::terminal_waker(host);
    host.terminal_mut().touch_lru(ws_key);

    let tabs: Vec<TerminalTab> = stored
        .all
        .into_iter()
        .filter_map(|item| {
            let cfg = TerminalConfig {
                cols: item.cols.unwrap_or(80),
                rows: item.rows.unwrap_or(24),
                theme: theme.clone(),
                ..TerminalConfig::default()
            };
            let (session, handle) =
                TerminalSession::spawn_stream(cfg, Some(item.to_restore_state()), waker.clone()).ok()?;
            Some(TerminalTab {
                id: item.id,
                title: item.title,
                title_number: item.title_number,
                custom_title: item.custom_title,
                session,
                backend: TabBackend::Stream(handle),
                scroll_px_accum: 0.0,
                drag: mount::TextDrag::Idle,
                edge_scroll: None,
                mount: mount::Mount::Live { connection: 0 },
                fit: Cell::new(mount::Fit::Unmeasured),
                preedit: None,
                cwd: directory.clone(),
                find: None,
                focused: Cell::new(false),
                hover: HoverLink::None,
                quote_source: Cell::new(None),
            })
        })
        .collect();

    if tabs.is_empty() {
        return false;
    }
    let active = stored
        .active
        .filter(|id| tabs.iter().any(|t| &t.id == id))
        .or_else(|| tabs.first().map(|t| t.id.clone()));
    host.terminal_mut()
        .workspaces
        .insert(ws_key.to_owned(), TerminalWorkspace { directory, active, tabs, ..TerminalWorkspace::default() });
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
