//! First-run migration from Official Desktop (`drafts.sqlite`, legacy `*.dat`, `opencode.settings`,
//! `window-state-<id>.json`, and optional `oc://renderer` `Local Storage/leveldb`) on a fresh
//! profile, in two halves: [`collect`] reads Desktop's rows before Rune's database exists so
//! Frame 1 builds from them ([`Collected::packet`]), and [`commit`] writes them atomically with
//! `FLAG_SEED_SETTLED`.
//!
//! Subsequent runs inspect `FLAG_SEED_SETTLED` inside `PRAGMA user_version` during Stage A's
//! existing 128 KiB raw read — zero extra Electron migration syscalls or SQL queries once settled.
//!
//! Safety invariants:
//! 1. **Zero writes to Official Desktop's folder:** `drafts.sqlite` is read `immutable` in place
//!    when quiet, overlaid in memory via `image` when WAL-active, or copied into an isolated
//!    scratch dir inside OUR profile (rejecting active rollback journals and oversized files).
//!    Renderer `Local Storage/leveldb` is read into an in-memory `MemEnv` without touching `LOCK`.
//!    Legacy `*.dat` files are read-only and never deleted.
//! 2. **Strict channel isolation:** [`snapshot::pick_dir`] uses deterministic channel priority
//!    from `dirs::official()`. A present-but-unreadable preferred source fails and retries rather
//!    than silently settling from another channel.
//! 3. **Explicit allow-list for seamless cutover:** migrates remote HTTP servers (including
//!    `http.password` so password-protected servers stay connected), saved SSH hosts
//!    (`plugin.ssh/servers`), saved WSL distros (`plugin.wsl/servers`), `plugin.servers`
//!    inventory, pairing (`keepScreenActive`, `address`), browser preferences (incl.
//!    `remoteSignIns`) & `rune.sitePermissions`. Excludes genuinely cross-runtime/incompatible
//!    items (`bundledCliVersion`, `plugin` third-party table, `plugin.updater/ready`,
//!    `plugin.browser/{history,tabs,welcomed}`, and encrypted Chromium partitions).
//! 4. **Reserved budgets + compact boot record:** global, window, plugin, and comment bytes have
//!    independent caps so large globals never displace `windowIds`/`tabs`/`lastActiveUrl`.
//!    Electron's historical `layout.sessionTabs`/`sessionView` bloat (often 170+ KiB) is stripped
//!    after extracting compatible hot session panes (`review:changes`, `terminal:*`, decoded
//!    `file://*`), keeping Rune's page-2 `RNB2` boot record small on every subsequent launch.
//! 5. **Atomic settle + bounded retries:** migrated rows, rebuilt boot record, and settled header
//!    flags commit in one `BEGIN IMMEDIATE` transaction (never swallowing commit errors).

mod commit;
mod drafts;
mod image;
mod json;
mod legacy;
mod leveldb;
mod merge;
mod panels;
mod plugins;
mod server;
mod settings;
mod snapshot;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use opencode_servers::tabs::Tab;
use serde_json::{Map, Value};

use crate::WindowFrame;

use self::drafts::{
    MAX_SEED_DOC_BYTES, MAX_SEED_TOTAL_BLOBS_BYTES, convert_composer_value, convert_prompt_history,
    official_draft_doc_key, parse_legacy_doc_strict, parse_official_doc_strict, read_official_doc,
    read_session_doc_exact,
};
use self::legacy::{LegacyStores, OfficialState};
use self::leveldb::read_renderer_storage;
use self::panels::{
    build_window_side_json, canonicalize_tab_server, normalize_draft_tab_id, remap_tab_key_object,
    remap_tabs_recent, resolve_last_active_url, sanitize_tabs_auto_groups, sanitize_tabs_groups,
    slim_layout,
};
use self::server::{collect_global_rows, strip_url_userinfo};
use self::settings::extract_settings;
use self::snapshot::{
    MAX_SETTINGS_JSON_BYTES, MAX_WINDOW_STATE_BYTES, PickResult, open_snapshot, pick_dir,
    read_capped,
};
use self::plugins::collect_plugin_prefs;
use self::workspace::{
    OpenSessionRef, collect_open_comments, collect_open_model_selection,
    collect_open_review_sessions,
};
pub(crate) use self::commit::{commit, prior_attempts};
use super::boot_record;

/// Maximum windows imported from an Official Desktop profile.
const MAX_SEED_WINDOWS: usize = 32;
/// Maximum value size for any single window `state` row (1 MiB).
const MAX_WINDOW_VALUE_BYTES: usize = 1024 * 1024;
/// Maximum raw `layout` read size before slimming (2 MiB).
const MAX_RAW_LAYOUT_BYTES: usize = 2 * 1024 * 1024;
/// Independent reserved byte budgets so large global/plugin rows never starve windows.
const GLOBAL_BUDGET_BYTES: usize = 2 * 1024 * 1024;
const WINDOW_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const PLUGIN_BUDGET_BYTES: usize = 1024 * 1024;
const COMMENTS_BUDGET_BYTES: usize = 1024 * 1024;
const MAX_MODEL_SELECTION_BYTES: usize = 128 * 1024;

/// Default bounds for maximized/fullscreen windows saved without `width`/`height`
/// (`packages/desktop/src/main/windows/index.ts:172,299`).
const MAIN_DEFAULT_SIZE: (u32, u32) = (1280, 800);
const SETTINGS_DEFAULT_SIZE: (u32, u32) = (980, 720);
pub(super) const SETTINGS_WINDOW_ID: &str = "settings";
/// Marker in `opencode.window.<id>.dat` noting its seeded frame is in Electron logical DIPs.
pub(super) const LOGICAL_FRAME_KEY: &str = "rune.frameLogical";
/// Marker in `opencode.settings` noting the seeded Settings window frame is in logical DIPs.
pub(super) const SETTINGS_LOGICAL_FRAME_KEY: &str = "rune.settingsFrameLogical";

/// Maximum verified content failures; transient I/O and checkpoint races never exhaust retries.
pub(crate) const MAX_SEED_ATTEMPTS: u32 = 5;
/// Internal storage metadata namespace (ignored by fresh-DB checks).
pub(crate) const META_NS: &str = "rune.storage";
pub(crate) const ATTEMPTS_KEY: &str = "official_seed_attempts";

/// Outcome of a first-run seed attempt.
pub(crate) enum SeedOutcome {
    /// No Official Desktop profile existed in any candidate folder.
    /// The empty seed was durably settled.
    NoSource,
    /// Migrated rows + boot record + settled flags committed in one atomic transaction.
    Seeded {
        rows: Vec<(String, String, String)>,
        dropped_drafts: usize,
        source_dir: PathBuf,
        report: Vec<String>,
    },
    /// Official profile existed but could not be read/verified/committed cleanly.
    /// `settled` is `true` only when `exhausted` AND the settle flag commit succeeded.
    Failed { settled: bool, reason: String, report: String },
}

/// Private, exclusively created per reader (recent tabs can run concurrently in two windows).
struct Scratch(PathBuf);

impl Scratch {
    fn create() -> Option<Self> {
        use std::hash::{BuildHasher, RandomState};
        let nonce = RandomState::new().hash_one(std::process::id());
        let path = std::env::temp_dir().join(format!("opencode-rune-seed-{nonce:016x}"));
        snapshot::private_dir(&path).ok()?;
        Some(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

fn recent_tabs_from_snap(dir: &Path, snap: &snapshot::Snapshot) -> Option<(Value, Value)> {
    let mut notes = Vec::new();
    let legacy = LegacyStores::load(dir, &mut notes).ok()?;
    let state = OfficialState::new(snap.conn_opt(), snap.has_table("state").ok()?, &legacy);
    recent_tabs_from_state(&state)
}

/// The tabs (`tabs`, `tabs.info`) of the window Desktop wrote last, obeying the exact same
/// deterministic channel-priority selection and read-only guarantees as first-run [`collect`].
pub fn recent_tabs_in(dirs: &[PathBuf]) -> Option<(Value, Value)> {
    let scratch = Scratch::create()?;
    let res = [true, false].into_iter().find_map(|in_place| {
        let PickResult::Picked(dir, snap) = pick_dir(dirs, &scratch.0, in_place) else { return Some(None) };
        let res = recent_tabs_from_snap(&dir, &snap);
        snap.held().then_some(res)
    });
    res.flatten()
}

/// Legacy single-file helper kept safe via a private read (never writes `-shm` beside `db`).
pub fn recent_tabs(db: &Path) -> Option<(Value, Value)> {
    let dir = db.parent()?;
    let scratch = Scratch::create()?;
    let snap = open_snapshot(dir, &scratch.0).ok()?;
    let res = recent_tabs_from_snap(dir, &snap);
    drop(snap);
    res
}

fn recent_tabs_from_state(state: &OfficialState<'_>) -> Option<(Value, Value)> {
    let name = state.newest_window_namespace().ok()??;
    let get = |key: &str| -> Value {
        state
            .get(&name, key, MAX_WINDOW_VALUE_BYTES)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    };
    let tabs = get("tabs");
    if tabs.is_null() {
        return None;
    }
    Some((tabs, get("tabs.info")))
}

fn is_safe_window_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Parses `window-state-<id>.json`, filling sensible default dimensions when Electron saved
/// `isMaximized: true` or `isFullScreen: true` without explicit `width`/`height`.
fn parse_window_frame(v: &Value, default_size: (u32, u32)) -> Option<WindowFrame> {
    if let Some(frame) = WindowFrame::from_json(v) {
        return Some(frame);
    }
    let obj = v.as_object()?;
    let maximized = obj.get("isMaximized").and_then(Value::as_bool).unwrap_or(false);
    let full_screen = obj.get("isFullScreen").and_then(Value::as_bool).unwrap_or(false);
    if !maximized && !full_screen {
        return None;
    }
    let int = |val: &Value| val.as_i64().and_then(|n| i32::try_from(n).ok());
    let d = &v["displayBounds"];
    let display = d.as_object().map(|_| {
        [
            int(&d["x"]).unwrap_or(0),
            int(&d["y"]).unwrap_or(0),
            int(&d["width"]).unwrap_or(0),
            int(&d["height"]).unwrap_or(0),
        ]
    });
    Some(WindowFrame {
        x: int(&v["x"]),
        y: int(&v["y"]),
        width: v["width"].as_i64().and_then(|n| u32::try_from(n).ok()).unwrap_or(default_size.0),
        height: v["height"].as_i64().and_then(|n| u32::try_from(n).ok()).unwrap_or(default_size.1),
        maximized,
        full_screen,
        display,
    })
}

pub(crate) struct SeedBundle {
    pub(super) global_rows: Vec<(String, String, String)>,
    pub(super) window_rows: Vec<(String, String, String)>,
    pub(super) global_docs: Vec<(String, String)>,
    pub(super) window_docs: Vec<(String, String)>,
    pub(super) window_blobs: Vec<(String, Vec<u8>)>,
    pub(super) frames: Vec<(String, WindowFrame)>,
    pub(super) settings_frame: Option<WindowFrame>,
    pub(super) window_count: usize,
    pub(super) dropped_drafts: usize,
    pub(super) notes: Vec<String>,
}

fn parse_doc_strict(raw: &str, conn: Option<&rusqlite::Connection>, has_blobs: bool) -> Result<Value, String> {
    match conn {
        Some(c) => parse_official_doc_strict(raw, c, has_blobs),
        None => parse_legacy_doc_strict(raw),
    }
}

fn read_window_frame(
    dir: &Path,
    file: &str,
    default_size: (u32, u32),
    notes: &mut Vec<String>,
) -> Result<Option<WindowFrame>, String> {
    match read_capped(&dir.join(file), MAX_WINDOW_STATE_BYTES) {
        Ok(Some(raw)) => Ok(serde_json::from_str::<Value>(&raw).ok().and_then(|v| parse_window_frame(&v, default_size))),
        Ok(None) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            notes.push(format!("skipped {file}: {e}"));
            Ok(None)
        }
        Err(e) => Err(format!("read {file}: {e}")),
    }
}

fn push_budgeted(dst: &mut Vec<(String, String, String)>, budget: &mut usize, max_single: usize, name: String, key: String, val: String, notes: &mut Vec<String>) {
    if val.len() <= max_single && val.len() <= *budget {
        *budget -= val.len();
        dst.push((name, key, val));
    } else {
        notes.push(format!("omitted {name}/{key} ({} B; budget remaining {} B)", val.len(), *budget));
    }
}

fn collect_bundle(dir: &Path, snap: &snapshot::Snapshot, now_ms: i64) -> Result<SeedBundle, String> {
    let conn = snap.conn_opt();
    let has_state = snap.has_table("state").map_err(|e| e.to_string())?;
    let has_doc = snap.has_table("document").map_err(|e| e.to_string())?;
    let has_blobs = snap.has_table("blob").map_err(|e| e.to_string())?;

    let mut notes = Vec::new();
    let legacy = LegacyStores::load(dir, &mut notes)?;
    let state = OfficialState::new(conn, has_state, &legacy);

    let native_settings: Value = match read_capped(&dir.join("opencode.settings"), MAX_SETTINGS_JSON_BYTES) {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or(Value::Null),
        Ok(None) => Value::Null,
        Err(e) if e.kind() != std::io::ErrorKind::InvalidData => return Err(format!("read opencode.settings: {e}")),
        Err(e) => {
            notes.push(format!("skipped opencode.settings: {e}"));
            Value::Null
        }
    };

    // Optional read-only in-memory snapshot of Electron's packaged renderer Local Storage.
    let renderer = read_renderer_storage(dir, &mut notes);

    let mut global_rows: Vec<(String, String, String)> = Vec::new();
    let mut window_rows: Vec<(String, String, String)> = Vec::new();
    let mut global_budget = GLOBAL_BUDGET_BYTES;
    let mut window_budget = WINDOW_BUDGET_BYTES;
    let mut plugin_budget = PLUGIN_BUDGET_BYTES;
    let mut comments_budget = COMMENTS_BUDGET_BYTES;

    // 1. Settings (`settings.v3`, `rune.settings`, `language`, `zoom`, onboarding flag).
    let ext = extract_settings(dir, &state, &native_settings, &renderer, &mut notes)?;
    for (max, ns, key, val) in [
        (MAX_WINDOW_VALUE_BYTES, "opencode.global.dat", "settings.v3", ext.v3_json),
        (MAX_WINDOW_VALUE_BYTES, "opencode.global.dat", "rune.settings", ext.rune_settings_json),
        (1024, "opencode.global.dat", "language", ext.language_json),
        (64, "opencode.global.dat", "zoom", ext.zoom_json),
        (
            16,
            "opencode.settings",
            "firstLaunchOnboardingComplete",
            Some(if ext.onboarding_complete { "true" } else { "false" }.to_owned()),
        ),
    ] {
        if let Some(val) = val {
            push_budgeted(&mut global_rows, &mut global_budget, max, ns.into(), key.into(), val, &mut notes);
        }
    }

    // 2. Raw `layout` (read once to extract panes + review fallbacks, then SLIMMED before storing!).
    let raw_layout: Option<Value> = if state.is_oversized("opencode.global.dat", "layout", MAX_RAW_LAYOUT_BYTES) {
        notes.push(format!("skipped oversized opencode.global.dat/layout (> {MAX_RAW_LAYOUT_BYTES} B)"));
        None
    } else {
        state
            .get("opencode.global.dat", "layout", MAX_RAW_LAYOUT_BYTES)?
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object)
    };
    if let Some(slim) = slim_layout(raw_layout.as_ref(), ext.sidebar_open) {
        push_budgeted(&mut global_rows, &mut global_budget, 64 * 1024, "opencode.global.dat".into(), "layout".into(), slim, &mut notes);
    }

    // 3. Validated global rows (`server`, `home.servers`, `model`, `review-panel-v2`, `sidebar.*`,
    //    `session.preferences`, `navigation.*`, `tips.queue`, dismissals, `notification.manual-unread`).
    let globals = collect_global_rows(&state, now_ms, &mut global_budget, &mut notes)?;
    global_rows.extend(globals.rows);
    if let Some(def_url) = native_settings["defaultServerUrl"].as_str().and_then(strip_url_userinfo) {
        let norm = def_url.trim_end_matches('/');
        if globals.imported_server_urls.contains(norm) {
            push_budgeted(&mut global_rows, &mut global_budget, 2048, "opencode.settings".into(), "defaultServerUrl".into(), Value::String(def_url).to_string(), &mut notes);
        }
    }

    // 4. Built-in plugin stores (`ssh`, `wsl`, `plugin.servers`, `pairing`, `file`, `review`,
    //    `updater`, `browser` prefs & site permissions).
    let plugin_rows = collect_plugin_prefs(
        &state,
        &native_settings,
        raw_layout.as_ref(),
        globals.raw_review_panel.as_ref(),
        &mut plugin_budget,
        &mut notes,
    )?;
    global_rows.extend(plugin_rows);

    // 5. Window IDs (main windows only; `"settings"` is migrated separately as a frame only).
    let mut window_ids: Vec<String> = Vec::new();
    for id in native_settings["windowIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if id != SETTINGS_WINDOW_ID && is_safe_window_id(id) && !window_ids.iter().any(|x| x == id) {
            window_ids.push(id.to_owned());
            if window_ids.len() >= MAX_SEED_WINDOWS {
                break;
            }
        }
    }
    if window_ids.is_empty()
        && let Some(name) = state.newest_window_namespace()?
        && let Some(id) = name.strip_prefix("opencode.window.").and_then(|s| s.strip_suffix(".dat"))
        && id != SETTINGS_WINDOW_ID
        && is_safe_window_id(id)
    {
        window_ids.push(id.to_owned());
    }
    if !window_ids.is_empty() {
        push_budgeted(&mut window_rows, &mut window_budget, 16 * 1024, "opencode.settings".into(), "windowIds".into(), json::str_array(&window_ids).to_string(), &mut notes);
    }
    if let Some(snap_json) = globals.list_snapshot {
        // Window-linked: committed only when `import_windows` is true.
        push_budgeted(&mut window_rows, &mut window_budget, MAX_WINDOW_VALUE_BYTES, "opencode.global.dat".into(), "navigation.list-snapshot".into(), snap_json, &mut notes);
    }

    // 6. Per-window tabs, drafts (exact PK workspace lookup), groups, panels, route, frames.
    let mut window_docs: Vec<(String, String)> = Vec::new();
    let mut window_blobs: Vec<(String, Vec<u8>)> = Vec::new();
    let mut blob_budget = MAX_SEED_TOTAL_BLOBS_BYTES;
    let mut frames: Vec<(String, WindowFrame)> = Vec::new();
    let mut open_sessions: Vec<OpenSessionRef> = Vec::new();
    let mut optional_window_rows: Vec<(String, String, String)> = Vec::new();
    let mut dropped_drafts = 0usize;

    // Pre-read `tabs` across all windows once so colliding raw source servers that collapse to
    // the same destination `TabKey` in DIFFERENT windows are also rejected as ambiguous.
    let mut pre_tabs: Vec<Option<String>> = Vec::with_capacity(window_ids.len());
    let mut dest_src_server: HashMap<String, String> = HashMap::new();
    let mut ambig_dest_tk: HashSet<String> = HashSet::new();
    for wid in &window_ids {
        let ns = crate::window_namespace(wid);
        let raw = state.get(&ns, "tabs", MAX_WINDOW_VALUE_BYTES)?;
        if let Some(ref s) = raw
            && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(s)
        {
            for item in &arr {
                if let Some(Tab::Session(orig)) = Tab::from_json(item) {
                    let mut probe = item.clone();
                    drop(canonicalize_tab_server(&mut probe));
                    if let Some(canon_tab) = Tab::from_json(&probe) {
                        let dest_tk = canon_tab.key().encode();
                        if let Some(prev) = dest_src_server.insert(dest_tk.clone(), orig.server.as_str().to_owned())
                            && prev != orig.server.as_str()
                        {
                            ambig_dest_tk.insert(dest_tk);
                        }
                    }
                }
            }
        }
        pre_tabs.push(raw);
    }

    for (wid, tabs_raw) in window_ids.iter().zip(pre_tabs) {
        let ns = crate::window_namespace(wid);
        let tabs_info_raw = state.get(&ns, "tabs.info", MAX_WINDOW_VALUE_BYTES)?;
        let tabs_recent_raw = state.get(&ns, "tabs.recent", MAX_WINDOW_VALUE_BYTES)?;
        let tabs_closed_raw = state.get(&ns, "tabs.closed", MAX_WINDOW_VALUE_BYTES)?;
        let tabs_groups_raw = state.get(&ns, "tabs.groups", MAX_WINDOW_VALUE_BYTES)?;
        let tabs_auto_raw = state.get(&ns, "tabs.autoGroups", MAX_WINDOW_VALUE_BYTES)?;
        let tabs_panes_raw = state.get(&ns, "tabs.panes", MAX_WINDOW_VALUE_BYTES)?;
        let tabs_panes_shared_raw = state.get(&ns, "tabs.panes.shared", 4096)?;
        let stored_url_raw = state.get(&ns, "lastActiveUrl", 4096)?;

        let tabs_info_map: Option<Map<String, Value>> = tabs_info_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_object().cloned());

        let mut surviving_tabs: Vec<Tab> = Vec::new();
        let mut dropped_tab_keys: HashSet<String> = HashSet::new();
        let mut key_renames: HashMap<String, String> = HashMap::new();
        let mut tabs_mutated = false;
        let mut final_tabs_raw = tabs_raw;
        if let Some(ref mut raw) = final_tabs_raw
            && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw)
        {
            let mut kept_raw = Vec::with_capacity(arr.len());
            let mut win_dropped = 0usize;
            for mut raw_tab in arr {
                let raw_orig_tab = Tab::from_json(&raw_tab);
                let raw_orig_tk = raw_orig_tab.as_ref().map(|t| t.key().encode());
                let raw_orig_draft_id = match &raw_orig_tab {
                    Some(Tab::Draft(d)) => Some(d.draft_id.as_str()),
                    _ => None,
                };
                if let Some((old_tk, new_tk)) = canonicalize_tab_server(&mut raw_tab) {
                    key_renames.insert(old_tk, new_tk);
                    tabs_mutated = true;
                }
                if raw_orig_draft_id.is_some()
                    && let Some((old_tk, new_tk)) = normalize_draft_tab_id(&mut raw_tab)
                {
                    key_renames.insert(old_tk, new_tk);
                    tabs_mutated = true;
                }
                let Some(tab) = Tab::from_json(&raw_tab) else {
                    kept_raw.push(raw_tab);
                    continue;
                };
                match &tab {
                    Tab::Draft(draft) => {
                        let official_key = official_draft_doc_key(raw_orig_draft_id.unwrap_or(&draft.draft_id));
                        let mut draft_blobs = Vec::new();
                        let mut draft_budget = blob_budget;
                        let doc_res = (|| -> Result<Option<String>, String> {
                            if let Some(c) = conn
                                && has_doc
                                && let Some(val) = read_official_doc(c, &official_key, has_blobs, &mut notes)?
                            {
                                return convert_composer_value(&val, Some(c), has_blobs, &mut draft_blobs, &mut draft_budget);
                            }
                            // Row-level fallback for transition profiles where `document` table
                            // exists but this draft was still in `state` or a legacy `.dat` file.
                            if let Some((draft_ns, draft_k)) = official_key.split_once(':')
                                && let Some(legacy_raw) = state.get_legacy_draft_state(draft_ns, draft_k, MAX_SEED_DOC_BYTES)
                            {
                                let val = parse_doc_strict(&legacy_raw, conn, has_blobs)?;
                                return convert_composer_value(&val, conn, has_blobs, &mut draft_blobs, &mut draft_budget);
                            }
                            Ok(None)
                        })();
                        match doc_res {
                            Ok(Some(rune_doc)) => {
                                blob_budget = draft_budget;
                                window_blobs.extend(draft_blobs);
                                window_docs.push((crate::draft_document(wid, &tab.key().encode()), rune_doc));
                                surviving_tabs.push(tab);
                                kept_raw.push(raw_tab);
                            }
                            Ok(None) => {
                                surviving_tabs.push(tab);
                                kept_raw.push(raw_tab);
                            }
                            Err(why) => {
                                win_dropped += 1;
                                if let Some(old_tk) = raw_orig_tk.as_ref() {
                                    dropped_tab_keys.insert(old_tk.clone());
                                }
                                dropped_tab_keys.insert(tab.key().encode());
                                notes.push(format!("dropped draft tab {} ({why})", draft.draft_id));
                            }
                        }
                    }
                    Tab::Session(sess) => {
                        let tk = tab.key().encode();
                        let lookup_tk = raw_orig_tk.as_deref().unwrap_or(&tk);
                        let dir_opt = tabs_info_map
                            .as_ref()
                            .and_then(|m| m.get(lookup_tk).or_else(|| m.get(&tk)))
                            .and_then(|i| i.get("directory"))
                            .and_then(Value::as_str)
                            .filter(|d| !d.is_empty())
                            .map(str::to_owned);
                        let source_server = match &raw_orig_tab {
                            Some(Tab::Session(orig)) => orig.server.clone(),
                            _ => sess.server.clone(),
                        };
                        if ambig_dest_tk.contains(&tk) {
                            win_dropped += 1;
                            notes.push(format!("skipped ambiguous unsent draft for colliding session {}", sess.session_id));
                        } else if let Some(ref dir) = dir_opt {
                            let scope = source_server.scope().to_string();
                            match read_session_doc_exact(conn, has_doc, &state, &scope, dir, &sess.session_id, &mut notes) {
                                Ok(Some(raw_doc)) => {
                                    let mut draft_blobs = Vec::new();
                                    let mut draft_budget = blob_budget;
                                    match parse_doc_strict(&raw_doc, conn, has_blobs).and_then(|val| {
                                        convert_composer_value(&val, conn, has_blobs, &mut draft_blobs, &mut draft_budget)
                                    }) {
                                        Ok(Some(rune_doc)) => {
                                            blob_budget = draft_budget;
                                            window_blobs.extend(draft_blobs);
                                            window_docs.push((crate::draft_document(wid, &tk), rune_doc));
                                        }
                                        Ok(None) => {}
                                        Err(why) => {
                                            win_dropped += 1;
                                            notes.push(format!("skipped unsent draft for session {} ({why})", sess.session_id));
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(why) => {
                                    win_dropped += 1;
                                    notes.push(format!("skipped unsent draft for session {} ({why})", sess.session_id));
                                }
                            }
                        }
                        open_sessions.push(OpenSessionRef {
                            source_server,
                            server: sess.server.clone(),
                            session_id: sess.session_id.clone(),
                            directory: dir_opt,
                        });
                        surviving_tabs.push(tab);
                        kept_raw.push(raw_tab);
                    }
                }
            }
            if win_dropped > 0 || tabs_mutated {
                *raw = Value::Array(kept_raw).to_string();
                dropped_drafts += win_dropped;
            }
        }

        // Pass A (critical across ALL windows): tabs, recent, active route, and info reserve budget first.
        if let Some(v) = final_tabs_raw {
            push_budgeted(&mut window_rows, &mut window_budget, MAX_WINDOW_VALUE_BYTES, ns.clone(), "tabs".into(), v, &mut notes);
        }
        let remapped_recent = tabs_recent_raw.as_deref().map(|r| remap_tabs_recent(r, &key_renames));
        if let Some(v) = remapped_recent.as_ref() {
            push_budgeted(&mut window_rows, &mut window_budget, MAX_WINDOW_VALUE_BYTES, ns.clone(), "tabs.recent".into(), v.clone(), &mut notes);
        }
        if let Some(url_json) = resolve_last_active_url(
            renderer.window_routes.get(wid).map(String::as_str),
            stored_url_raw.as_deref(),
            remapped_recent.as_deref(),
            &surviving_tabs,
            &key_renames,
        ) {
            push_budgeted(&mut window_rows, &mut window_budget, 4096, ns.clone(), "lastActiveUrl".into(), url_json, &mut notes);
        }
        let remapped_info = tabs_info_raw.as_deref().map(|r| remap_tab_key_object(r, &key_renames));
        if let Some(v) = remapped_info.as_ref() {
            push_budgeted(&mut window_rows, &mut window_budget, MAX_WINDOW_VALUE_BYTES, ns.clone(), "tabs.info".into(), v.clone(), &mut notes);
        }
        // Pass B (deferred until every window's critical rows are budgeted): groups, panes, closed tabs.
        if let Some(raw) = tabs_groups_raw
            && let Some(clean) = sanitize_tabs_groups(&raw, &dropped_tab_keys)
        {
            optional_window_rows.push((ns.clone(), "tabs.groups".into(), clean));
        }
        if let Some(raw) = tabs_auto_raw
            && let Some(clean) = sanitize_tabs_auto_groups(&raw)
        {
            optional_window_rows.push((ns.clone(), "tabs.autoGroups".into(), clean));
        }
        let panes_remapped = tabs_panes_raw.as_deref().map(|r| remap_tab_key_object(r, &key_renames));
        let panes_val = panes_remapped.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
        let shared_val = tabs_panes_shared_raw.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
        if let Some(side_json) = build_window_side_json(
            &surviving_tabs,
            tabs_info_map.as_ref(),
            panes_val.as_ref(),
            shared_val.as_ref(),
            raw_layout.as_ref(),
        ) {
            optional_window_rows.push((ns.clone(), "side".into(), side_json));
        }
        if let Some(raw) = tabs_closed_raw
            && let Ok(mut closed) = serde_json::from_str::<Vec<Value>>(&raw)
        {
            for entry in &mut closed {
                let tab = if entry.get("tab").is_some() { &mut entry["tab"] } else { entry };
                drop(canonicalize_tab_server(tab));
                drop(normalize_draft_tab_id(tab));
            }
            optional_window_rows.push((ns.clone(), "tabs.closed".into(), Value::Array(closed).to_string()));
        }

        if let Some(frame) = read_window_frame(dir, &format!("window-state-{wid}.json"), MAIN_DEFAULT_SIZE, &mut notes)? {
            frames.push((wid.clone(), frame));
            window_rows.push((ns.clone(), LOGICAL_FRAME_KEY.into(), "true".into()));
        }
    }

    // Pop-out Settings window frame (never appended to `windowIds`).
    let settings_frame = read_window_frame(dir, "window-state-settings.json", SETTINGS_DEFAULT_SIZE, &mut notes)?;

    // Spend remaining window budget on optional per-window rows only after all windows' critical rows fit.
    for (ns, k, v) in optional_window_rows {
        push_budgeted(&mut window_rows, &mut window_budget, MAX_WINDOW_VALUE_BYTES, ns, k, v, &mut notes);
    }

    // 7. Open-session workspace rows (`comments`, `model-selection`, `plugin.review` per-session).
    //    Stored in `window_rows` so on a retry where the user's existing Rune window is retained,
    //    bare-session-ID Electron rows cannot attach to a same-ID Rune session on another server.
    let comment_rows = collect_open_comments(&state, &open_sessions, &mut comments_budget, &mut notes)?;
    window_rows.extend(comment_rows);
    if let Some(ms_json) = collect_open_model_selection(&state, &open_sessions, now_ms, MAX_MODEL_SELECTION_BYTES)? {
        push_budgeted(&mut window_rows, &mut global_budget, MAX_MODEL_SELECTION_BYTES, "opencode.global.dat".into(), "rune.model-selection".into(), ms_json, &mut notes);
    }
    let review_sess_rows = collect_open_review_sessions(&state, &open_sessions, raw_layout.as_ref(), &mut plugin_budget)?;
    window_rows.extend(review_sess_rows);

    // 8. Global prompt history (`prompt-history` + `prompt-history-shell` -> `prompt-history.v1`).
    let mut global_docs: Vec<(String, String)> = Vec::new();
    if let Some(c) = conn
        && has_doc
        && let Some(hist) = convert_prompt_history(c, has_blobs, &mut notes)
    {
        global_docs.push((crate::PROMPT_HISTORY_DOCUMENT.into(), hist));
    }

    state.report_skips(&mut notes);
    Ok(SeedBundle {
        global_rows,
        window_rows,
        global_docs,
        window_docs,
        window_blobs,
        frames,
        settings_frame,
        window_count: window_ids.len(),
        dropped_drafts,
        notes,
    })
}

pub(crate) enum SeedFailure {
    Transient(String),
    Invalid(String),
}

impl SeedFailure {
    fn sqlite(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) => Self::Invalid(error.to_string()),
            _ => Self::Transient(error.to_string()),
        }
    }
}

/// What the seed read from Official Desktop, before any of it is written.
pub(crate) enum Collected {
    /// No Official Desktop profile in any candidate folder.
    NoSource,
    /// One was there and couldn't be read or verified cleanly.
    Failed(SeedFailure),
    Bundle { dir: PathBuf, bundle: Box<SeedBundle> },
}

impl Collected {
    /// Builds the first-frame `BootPacket` from collected rows (matching `boot_record::rebuild`).
    pub(crate) fn packet(&self) -> Option<crate::BootPacket> {
        let Collected::Bundle { bundle, .. } = self else { return None };
        let mut cache = crate::cache::Cache { complete: true, ..Default::default() };
        for (name, key, value) in bundle.global_rows.iter().chain(&bundle.window_rows) {
            if matches!(cache.get(name, key), crate::Lookup::Ready(None)) {
                cache.set(name, key.clone(), Some(value.as_str().into()));
            }
        }
        for (key, value) in bundle.global_docs.iter().chain(&bundle.window_docs) {
            cache.docs.entry(key.clone()).or_insert_with(|| crate::cache::Doc::Present(value.as_str().into()));
        }
        for (id, frame) in &bundle.frames {
            cache.windows.entry(id.clone()).or_insert(*frame);
        }
        if let Some(sf) = bundle.settings_frame {
            cache.windows.entry(SETTINGS_WINDOW_ID.to_owned()).or_insert(sf);
            cache.set("opencode.settings", SETTINGS_LOGICAL_FRAME_KEY.to_owned(), Some("true".into()));
        }
        Some(boot_record::from_cache(&cache))
    }
}

/// Reads Official Desktop's preferred channel profile in `dirs` (in place when quiet, else from
/// an in-memory WAL overlay or verified scratch copy under `scratch_parent`).
pub(crate) fn collect(dirs: &[PathBuf], scratch_parent: &Path, now_ms: i64) -> Collected {
    let mut failed = String::new();
    for in_place in [true, false] {
        let (dir, snap) = match pick_dir(dirs, scratch_parent, in_place) {
            PickResult::None => return Collected::NoSource,
            PickResult::Failed(why) => return Collected::Failed(why),
            PickResult::Picked(d, s) => (d, s),
        };
        let bundle = collect_bundle(&dir, &snap, now_ms);
        let held = snap.held();
        drop(snap);
        match bundle {
            Ok(bundle) if held => return Collected::Bundle { dir, bundle: Box::new(bundle) },
            Err(why) if held => return Collected::Failed(SeedFailure::Transient(why)),
            _ => failed = format!("{}: drafts.sqlite was written to while it was read", dir.display()),
        }
    }
    Collected::Failed(SeedFailure::Transient(failed))
}

