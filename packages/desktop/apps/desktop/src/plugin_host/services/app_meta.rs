//! Host-level metadata and state for Contract 1.15 `App` & `Workspace` features:
//! - Window visibility state machine (`App.VisibilityChanged`) stored in an `opencode_kernel::Slot`
//! - Memoized per-plugin `PluginDataDir` (`<data>/plugin-data/<id>`) and random-suffixed `0700` `TempDir`
//! - Cached `App:PluginOptions()` from `/api/config` + local `opencode.json` / `opencode.jsonc`
//! - `App:SetBadge(count?)` keyed per `(half_token, vm)` feeding `windows::taskbar`
//! - Process-wide `App.HostWindowClosed` and `Workspace.Removed` event rings

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use opencode_kernel::Slot;
#[cfg(not(target_arch = "wasm32"))]
use rustc_hash::FxHashMap;
use serde_json::{Map, Value};

use crate::App;

/// Explicit visibility state machine for one host window (`App.VisibilityChanged`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowVisibility {
    #[default]
    Visible,
    Hidden,
    Minimized,
    HiddenMinimized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityEvent {
    OsShown(bool),
    Hidden(bool),
    Minimized(bool),
}

impl WindowVisibility {
    pub fn is_visible(self) -> bool {
        matches!(self, WindowVisibility::Visible)
    }

    pub fn step(self, event: VisibilityEvent) -> (Self, bool) {
        let (hidden, minimized) = match self {
            WindowVisibility::Visible => (false, false),
            WindowVisibility::Hidden => (true, false),
            WindowVisibility::Minimized => (false, true),
            WindowVisibility::HiddenMinimized => (true, true),
        };
        let (next_h, next_m) = match event {
            VisibilityEvent::OsShown(true) => (false, false),
            VisibilityEvent::OsShown(false) => (true, minimized),
            VisibilityEvent::Hidden(h) => (h, minimized),
            VisibilityEvent::Minimized(m) => (hidden, m),
        };
        let next = match (next_h, next_m) {
            (false, false) => WindowVisibility::Visible,
            (true, false) => WindowVisibility::Hidden,
            (false, true) => WindowVisibility::Minimized,
            (true, true) => WindowVisibility::HiddenMinimized,
        };
        (next, self.is_visible() != next.is_visible())
    }
}

/// Per-window visibility slot registered in `PluginHostFeature::register`.
pub static WINDOW_VISIBILITY: Slot<WindowVisibility> = Slot::new();

/// Updates window visibility and returns true when effective visibility toggled.
pub fn step_visibility(app: &mut App, event: VisibilityEvent) -> bool {
    let cur = *app.kernel.slots.get(&WINDOW_VISIBILITY);
    let (next, changed) = cur.step(event);
    if next != cur {
        *app.kernel.slots.get_mut(&WINDOW_VISIBILITY) = next;
    }
    changed
}

/// Current effective visibility of `app`'s host window.
pub fn window_visible(app: &App) -> bool {
    app.kernel.slots.get(&WINDOW_VISIBILITY).is_visible()
}

// ── Per-plugin data & scratch temp directories ───────────────────────────────────────────────────

#[cfg(not(target_arch = "wasm32"))]
static DATA_DIRS: OnceLock<Mutex<FxHashMap<String, PathBuf>>> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static TEMP_ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static TEMP_DIRS: OnceLock<Mutex<FxHashMap<String, PathBuf>>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_plugin_id(plugin_id: &str) -> Option<&str> {
    if plugin_id.is_empty()
        || plugin_id.len() > 128
        || plugin_id.starts_with('-')
        || !plugin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || plugin_id.contains("..")
    {
        return None;
    }
    Some(plugin_id)
}

#[cfg(not(target_arch = "wasm32"))]
fn create_dir_private(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn process_temp_root() -> Option<&'static PathBuf> {
    TEMP_ROOT
        .get_or_init(|| {
            let mut rnd = [0u8; 8];
            getrandom::fill(&mut rnd).ok()?;
            // Nibble LUT into one 16-byte buffer (no per-byte `format!` String).
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut suffix = String::with_capacity(rnd.len() * 2);
            for b in rnd {
                suffix.push(char::from(HEX[usize::from(b >> 4)]));
                suffix.push(char::from(HEX[usize::from(b & 0x0f)]));
            }
            let dir = std::env::temp_dir().join(format!("opencode-plugin-{}-{suffix}", std::process::id()));
            create_dir_private(&dir).ok()?;
            Some(dir)
        })
        .as_ref()
}

/// Per-plugin persistent data directory: `<data>/plugin-data/<id>` (memoized after creation).
pub fn plugin_data_dir(plugin_id: &str) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let safe = sanitize_plugin_id(plugin_id)?;
        let cache = DATA_DIRS.get_or_init(|| Mutex::new(FxHashMap::default()));
        let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(safe) {
            return Some(existing.to_string_lossy().into_owned());
        }
        let dir = crate::dirs::data()?.join("plugin-data").join(safe);
        create_dir_private(&dir).ok()?;
        let out = dir.to_string_lossy().into_owned();
        guard.insert(safe.to_owned(), dir);
        Some(out)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = plugin_id;
        None
    }
}

/// Per-plugin scratch temporary directory, strictly scoped with `0700` permissions and cleaned on exit.
pub fn plugin_temp_dir(plugin_id: &str) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let safe = sanitize_plugin_id(plugin_id)?;
        let cache = TEMP_DIRS.get_or_init(|| Mutex::new(FxHashMap::default()));
        let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(safe) {
            return Some(existing.to_string_lossy().into_owned());
        }
        let dir = process_temp_root()?.join(safe);
        create_dir_private(&dir).ok()?;
        let out = dir.to_string_lossy().into_owned();
        guard.insert(safe.to_owned(), dir);
        Some(out)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = plugin_id;
        None
    }
}

/// Allowed local roots for `System:OpenPath` belonging to `plugin_id` (data dir + temp dir).
#[cfg(not(target_arch = "wasm32"))]
pub fn plugin_owned_roots(plugin_id: &str) -> Vec<PathBuf> {
    let Some(safe) = sanitize_plugin_id(plugin_id) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    if let Some(p) = cached_dir(&DATA_DIRS, safe) {
        roots.push(p);
    } else if let Some(data) = crate::dirs::data() {
        let p = data.join("plugin-data").join(safe);
        if p.exists() {
            roots.push(p);
        }
    }
    if let Some(p) = cached_dir(&TEMP_DIRS, safe) {
        roots.push(p);
    }
    roots
}

/// The memoized directory for `safe`, cloned under a standalone guard binding so the lock is
/// released before the caller touches the filesystem (never held across an `if let` body).
#[cfg(not(target_arch = "wasm32"))]
fn cached_dir(cache: &OnceLock<Mutex<FxHashMap<String, PathBuf>>>, safe: &str) -> Option<PathBuf> {
    let guard = cache.get()?.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get(safe).cloned()
}

/// Removes all per-plugin scratch temp directories created during this process run.
#[cfg(not(target_arch = "wasm32"))]
pub fn cleanup_temp_dirs() {
    let is_real_dir = |p: &std::path::Path| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    };
    if let Some(cache) = TEMP_DIRS.get() {
        let taken = {
            let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        let dirs: Vec<PathBuf> = taken.into_values().collect();
        for dir in &dirs {
            if is_real_dir(dir) {
                std::fs::remove_dir_all(dir).ok();
            }
        }
    }
    if let Some(Some(parent)) = TEMP_ROOT.get()
        && is_real_dir(parent)
    {
        std::fs::remove_dir(parent).ok();
    }
}

// ── Dock / Taskbar badge override ────────────────────────────────────────────────────────────────

thread_local! {
    /// Per-(half_token, vm) badge counts paired with owning plugin ID, set via `App:SetBadge(count?)`.
    static BADGES: RefCell<BTreeMap<(usize, u64), (Rc<str>, u32)>> = const { RefCell::new(BTreeMap::new()) };
    /// Process-wide sequence + history of `App.HostWindowClosed` events: `(seq, remaining_count)`.
    static CLOSED_EVENTS: RefCell<(u64, Vec<(u64, usize)>)> = const { RefCell::new((0, Vec::new())) };
    /// Process-wide sequence + history of `Workspace.Removed` events: `(seq, server, directory)`.
    static REMOVED_EVENTS: RefCell<(u64, Vec<(u64, String, String)>)> = const { RefCell::new((0, Vec::new())) };
}

const MAX_BROADCAST_HISTORY: usize = 64;

/// Sets or clears a plugin half VM's dock/taskbar badge count and wakes open windows to apply it.
pub fn set_plugin_badge(token: usize, vm: u64, plugin: Rc<str>, count: Option<i64>) {
    let next = count.filter(|&n| n > 0).map(|n| u32::try_from(n.min(9999)).unwrap_or(9999));
    let changed = BADGES.with_borrow_mut(|map| match next {
        Some(n) => map.insert((token, vm), (plugin, n)).map(|(_, c)| c) != Some(n),
        None => map.remove(&(token, vm)).is_some(),
    });
    if changed {
        crate::windows::wake_all_windows();
    }
}

/// Reaps badge entries owned by `token` for VMs other than `keep_vm`.
pub fn reap_plugin_badge(token: usize, keep_vm: Option<u64>) {
    let changed = BADGES.with_borrow_mut(|map| {
        let before = map.len();
        map.retain(|&(tok, vm), _| tok != token || Some(vm) == keep_vm);
        map.len() != before
    });
    if changed {
        crate::windows::wake_all_windows();
    }
}

/// Combined plugin badge count across unique plugins (max across each plugin's halves so multi-window
/// halves do not multiply the badge), added onto the host's own waiting/unread count in `taskbar.rs`.
#[cfg(not(target_arch = "wasm32"))]
pub fn plugin_badge_count() -> u32 {
    BADGES.with_borrow(|map| {
        let mut by_plugin: BTreeMap<&str, u32> = BTreeMap::new();
        for (plugin, count) in map.values() {
            let entry = by_plugin.entry(plugin.as_ref()).or_insert(0);
            *entry = (*entry).max(*count);
        }
        by_plugin.values().copied().fold(0u32, u32::saturating_add)
    })
}

/// Records a host window closing event with `remaining` open host windows.
#[cfg(not(target_arch = "wasm32"))]
pub fn push_host_window_closed(remaining: usize) -> u64 {
    let seq = CLOSED_EVENTS.with_borrow_mut(|(seq, list)| {
        *seq += 1;
        list.push((*seq, remaining));
        if list.len() > MAX_BROADCAST_HISTORY {
            let drop_n = list.len() - MAX_BROADCAST_HISTORY;
            list.drain(..drop_n);
        }
        *seq
    });
    crate::windows::wake_all_windows();
    seq
}

/// Current `HostWindowClosed` sequence watermark.
pub fn host_window_closed_seq() -> u64 {
    CLOSED_EVENTS.with_borrow(|(seq, _)| *seq)
}

/// Returns `HostWindowClosed` remaining counts strictly newer than `after_seq`, plus new seq.
pub fn host_window_closed_since(after_seq: u64) -> (u64, Vec<usize>) {
    CLOSED_EVENTS.with_borrow(|(seq, list)| {
        if *seq <= after_seq {
            return (*seq, Vec::new());
        }
        let items = list.iter().filter(|(s, _)| *s > after_seq).map(|(_, n)| *n).collect();
        (*seq, items)
    })
}

/// Records a workspace/project removal event for `Workspace.Removed`.
pub fn push_workspace_removed(server: String, directory: String) -> u64 {
    let seq = REMOVED_EVENTS.with_borrow_mut(|(seq, list)| {
        *seq += 1;
        list.push((*seq, server, directory));
        if list.len() > MAX_BROADCAST_HISTORY {
            let drop_n = list.len() - MAX_BROADCAST_HISTORY;
            list.drain(..drop_n);
        }
        *seq
    });
    crate::windows::wake_all_windows();
    seq
}

/// Current `Workspace.Removed` sequence watermark.
pub fn workspace_removed_seq() -> u64 {
    REMOVED_EVENTS.with_borrow(|(seq, _)| *seq)
}

/// Returns `Workspace.Removed` events strictly newer than `after_seq`, plus new seq.
pub fn workspace_removed_since(after_seq: u64) -> (u64, Vec<(String, String)>) {
    REMOVED_EVENTS.with_borrow(|(seq, list)| {
        if *seq <= after_seq {
            return (*seq, Vec::new());
        }
        let items = list
            .iter()
            .filter(|(s, _, _)| *s > after_seq)
            .map(|(_, srv, dir)| (srv.clone(), dir.clone()))
            .collect();
        (*seq, items)
    })
}

// ── Plugin options from opencode.json / /api/config ──────────────────────────────────────────────

#[derive(Default)]
struct ServerOptions {
    content_id: u64,
    values: BTreeMap<String, Value>,
}

static SERVER_OPTIONS: OnceLock<Mutex<ServerOptions>> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct CachedLocalOptions {
    stamp: u64,
    rev: u64,
    values: BTreeMap<String, Value>,
    dirty: bool,
}

#[cfg(not(target_arch = "wasm32"))]
static LOCAL_OPTIONS_REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
#[cfg(not(target_arch = "wasm32"))]
static LOCAL_OPTIONS: Mutex<Option<CachedLocalOptions>> = Mutex::new(None);

/// Marks cached local `opencode.json` plugin options stale so the next read re-checks file mtimes.
pub fn invalidate_local_options() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        LOCAL_OPTIONS_REV.fetch_add(1, std::sync::atomic::Ordering::Release);
        let mut guard = LOCAL_OPTIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = guard.as_mut() {
            cached.dirty = true;
        }
    }
}

fn collect_config_options(config: &Value) -> BTreeMap<String, Value> {
    let docs = config.as_array().or_else(|| config["data"].as_array());
    let mut merged: BTreeMap<String, Value> = BTreeMap::new();
    for entry in docs.into_iter().flatten() {
        let info = if entry["type"] == "document" { &entry["info"] } else { entry };
        extract_plugin_options(info, &mut merged);
    }
    merged
}

/// Extracts per-plugin options from `/api/config` documents (called when config loads).
pub fn update_from_config(config: &Value) {
    update_from_config_cached(0, config);
}

/// Extracts per-plugin options from `/api/config` documents and tags them with `content_id`
/// so subsequent server switches can detect when process-global plugin options match.
pub fn update_from_config_cached(content_id: u64, config: &Value) {
    let merged = collect_config_options(config);
    let store = SERVER_OPTIONS.get_or_init(|| Mutex::new(ServerOptions::default()));
    let mut guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.content_id = content_id;
    guard.values = merged;
}

/// Whether cached server plugin options already reflect `content_id`.
pub fn has_config_content_id(content_id: u64) -> bool {
    if content_id == 0 {
        return false;
    }
    let Some(store) = SERVER_OPTIONS.get() else {
        return false;
    };
    let guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.content_id == content_id
}

/// Updates cached server plugin options directly from a compact `/api/config` JSON string,
/// returning in O(1) with zero allocations when `content_id` matches the last applied config
/// or when `raw` contains no plugin option keys.
pub fn update_from_config_str(content_id: u64, raw: &str) {
    let store = SERVER_OPTIONS.get_or_init(|| Mutex::new(ServerOptions::default()));
    {
        let mut guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if content_id != 0 && guard.content_id == content_id {
            return;
        }
        if !raw.contains("plugin") && !raw.contains("\\u") {
            guard.values.clear();
            guard.content_id = content_id;
            return;
        }
    }
    let merged = serde_json::from_str::<Value>(raw)
        .map(|val| collect_config_options(&val))
        .unwrap_or_default();
    let mut guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.values = merged;
    guard.content_id = content_id;
}

/// Returns the user-configured options object for `plugin_id` from cached `opencode.json` +
/// `/api/config`, or an empty JSON object `{}` when none are configured (zero disk I/O after
/// first read).
pub fn plugin_options(plugin_id: &str) -> Value {
    let mut merged = Map::new();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (need_check, prev_stamp, rev) = {
            let guard = LOCAL_OPTIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                guard.as_ref().is_none_or(|c| c.dirty),
                guard.as_ref().map(|c| c.stamp),
                LOCAL_OPTIONS_REV.load(std::sync::atomic::Ordering::Acquire),
            )
        };
        if need_check {
            // Compute filesystem mtimes and parse JSON strictly off-lock.
            let stamp = local_options_stamp();
            let reloaded = if prev_stamp != Some(stamp) { Some(load_all_local_options()) } else { None };
            let cur_rev = LOCAL_OPTIONS_REV.load(std::sync::atomic::Ordering::Acquire);
            let mut guard = LOCAL_OPTIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let still_fresh = cur_rev == rev && guard.as_ref().is_none_or(|c| c.rev <= rev);
            if still_fresh {
                match reloaded {
                    Some(values) => *guard = Some(CachedLocalOptions { stamp, rev, values, dirty: false }),
                    None => if let Some(c) = guard.as_mut() { c.rev = rev; c.dirty = false; },
                }
            }
        }
        let guard = LOCAL_OPTIONS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(obj) = guard.as_ref().and_then(|c| c.values.get(plugin_id)).and_then(Value::as_object) {
            merged.clone_from(obj);
        }
    }
    if let Some(store) = SERVER_OPTIONS.get() {
        let guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(obj) = guard.values.get(plugin_id).and_then(Value::as_object) {
            // Overrides keep a local key's slot (`IndexMap::insert`), new keys append.
            for (k, v) in obj {
                merged.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(merged)
}

fn extract_plugin_options(doc: &Value, out: &mut BTreeMap<String, Value>) {
    let Some(root) = doc.as_object() else { return };
    for map_key in ["plugin_options", "pluginOptions"] {
        if let Some(opts) = root.get(map_key).and_then(Value::as_object) {
            for (id, val) in opts {
                merge_into(out, id, val);
            }
        }
    }
    for list_key in ["plugin", "plugins"] {
        match root.get(list_key) {
            Some(Value::Object(map)) => {
                for (id, val) in map {
                    merge_into(out, id, val);
                }
            }
            Some(Value::Array(items)) => {
                for item in items {
                    if let Some(arr) = item.as_array()
                        && arr.len() >= 2
                        && let Some(id) = arr[0].as_str()
                    {
                        merge_into(out, id, &arr[1]);
                    } else if let Some(obj) = item.as_object()
                        // v2 plugin entries identify the plugin by `"package"` (`packages/schema/src/config/plugin.ts:6-14`).
                        && let Some(id) = obj.get("package").or_else(|| obj.get("id")).or_else(|| obj.get("name")).and_then(Value::as_str)
                        && let Some(opts) = obj.get("options")
                    {
                        merge_into(out, id, opts);
                    }
                }
            }
            _ => {}
        }
    }
}

fn merge_into(out: &mut BTreeMap<String, Value>, id: &str, val: &Value) {
    let Some(src) = val.as_object() else { return };
    let entry = out.entry(id.to_owned()).or_insert_with(|| Value::Object(Map::new()));
    if let Some(dst) = entry.as_object_mut() {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn local_option_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::with_capacity(3);
    // Keep the last occurrence of any duplicate path because `load_all_local_options`
    // merges entries in order with later directories overriding earlier ones.
    let mut push_last = |p: PathBuf| {
        dirs.retain(|d| d.as_path() != p.as_path());
        dirs.push(p);
    };
    if let Some(cfg_dir) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        push_last(PathBuf::from(cfg_dir));
    }
    let home = crate::dirs::home();
    if !home.is_empty() {
        push_last(PathBuf::from(&home).join(".config").join("opencode"));
    }
    if let Some(cfg) = crate::dirs::config() {
        push_last(cfg);
    }
    dirs
}

#[cfg(not(target_arch = "wasm32"))]
fn local_options_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    for dir in local_option_dirs() {
        for name in ["opencode.json", "opencode.jsonc"] {
            let path = dir.join(name);
            path.hash(&mut h);
            if let Ok(meta) = std::fs::metadata(&path) {
                true.hash(&mut h);
                meta.len().hash(&mut h);
                if let Ok(mtime) = meta.modified()
                    && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
                {
                    (dur.as_secs(), dur.subsec_nanos()).hash(&mut h);
                }
            } else {
                false.hash(&mut h);
            }
        }
    }
    h.finish()
}

#[cfg(not(target_arch = "wasm32"))]
fn load_all_local_options() -> BTreeMap<String, Value> {
    let mut merged: BTreeMap<String, Value> = BTreeMap::new();
    for dir in local_option_dirs() {
        for name in ["opencode.json", "opencode.jsonc"] {
            let path = dir.join(name);
            let Ok(raw) = std::fs::read_to_string(&path) else { continue };
            // All four keys read by `extract_plugin_options` (`plugin_options`, `pluginOptions`,
            // `plugin`, `plugins`) share the lowercase ASCII prefix `"plugin"`, and parse errors
            // are ignored below, so only `\uXXXX` escapes can match without that literal substring.
            if !raw.contains("plugin") && !raw.contains("\\u") {
                continue;
            }
            let stripped = strip_jsonc(&raw);
            if let Ok(doc) = serde_json::from_str::<Value>(&stripped) {
                extract_plugin_options(&doc, &mut merged);
            }
        }
    }
    merged
}

/// Strips `//` & `/* ... */` comments and trailing commas before `}` or `]` outside string literals.
#[cfg(not(target_arch = "wasm32"))]
fn strip_jsonc(input: &str) -> String {
    let mut no_comments = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_str = false;
    let mut escape = false;
    while let Some(c) = chars.next() {
        if in_str {
            no_comments.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
            no_comments.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            chars.next();
            while let Some(&n) = chars.peek() {
                chars.next();
                if n == '\n' {
                    no_comments.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(n) = chars.next() {
                if n == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            no_comments.push(c);
        }
    }
    // Second pass: drop trailing commas immediately followed by whitespace and `}` or `]`.
    let bytes = no_comments.as_bytes();
    let mut out = String::with_capacity(no_comments.len());
    in_str = false;
    escape = false;
    let mut i = 0;
    while i < bytes.len() {
        let ch = no_comments[i..].chars().next().unwrap_or('\0');
        let step = ch.len_utf8();
        if in_str {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += step;
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
        } else if ch == ',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= bytes.len() || !matches!(bytes[j], b'}' | b']') {
                out.push(',');
            }
        } else {
            out.push(ch);
        }
        i += step;
    }
    out
}
