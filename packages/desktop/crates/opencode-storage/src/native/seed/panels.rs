//! Layout slimming, per-window side/split/bottom panel conversion, `file://` panel key decoding,
//! `tabs.groups` / `tabs.autoGroups` validation, and `lastActiveUrl` normalization.
//!
//! Official references:
//! - `packages/app/src/shell/state/layout.tsx:122-191` (`layout`, `sessionTabs`, `sessionView`)
//! - `packages/app/src/shell/tabs/schema.ts:52-66` (`tabs.panes` encodes `side` as `"review"`)
//! - `packages/gui-plugins/src/file/path.ts:4-13` (percent-encoded `file://` panel keys)
//! - `packages/desktop/src/renderer/window/route-storage.ts:19-33` (`last-active-url`)

use std::collections::{HashMap, HashSet};

use opencode_kit::servers::{Route, TabKey};
use opencode_servers::tabs::Tab;
use serde_json::{Map, Value};

use super::json;
use super::server::{
    VALID_GROUP_COLORS, arr_slice, clean_bool_map, clean_group_list, clean_nonempty_str_array,
    copy_enum_str, nonempty_str, obj_entries, scrub_server_key,
};
use super::workspace::session_state_key;

const MAX_CLOSED_SIDE_TABS: usize = 30;

/// Builds Rune's slim `opencode.global.dat / layout` row from Electron's full `layout` object
/// plus `settings.v3 -> appearance.sidebarOpen`.
///
/// Drops Electron's historical `sessionTabs` and `sessionView` scroll maps (often 170+ KiB, which
/// Rune never reads from `layout`) so Rune's page-2 `RNB2` boot record stays compact on every
/// future launch.
///
/// For `sidebar.opened`: Electron's `shell.tsx:161,210` uses `settings.v3 -> appearance.sidebarOpen`
/// (default **`true`**, `settings/model.tsx:671`), while `layout.sidebar.opened` defaults to
/// **`false`** (`layout.tsx:249`). Always prefer explicit `appearance.sidebarOpen` or default
/// `true` — never fall back to the stale `false` inside `layout.sidebar.opened`.
pub(super) fn slim_layout(raw_layout: Option<&Value>, sidebar_open: Option<bool>) -> Option<String> {
    if raw_layout.is_none() && sidebar_open.is_none() {
        return None;
    }
    let mut out = Map::new();
    let mut sidebar = Map::new();
    sidebar.insert("opened".into(), Value::Bool(sidebar_open.unwrap_or(true)));
    if let Some(w) = raw_layout
        .and_then(|l| l.get("sidebar")?.get("width")?.as_f64())
        .filter(|n| n.is_finite() && *n > 0.0)
    {
        // Preserved untouched per `features/restore/src/persist.rs:252` (vertical strip uses `tabsSidebarWidth`).
        sidebar.insert("width".into(), Value::from(w));
    }
    out.insert("sidebar".into(), Value::Object(sidebar));

    if let Some(w) = raw_layout
        .and_then(|l| l.get("tabsSidebarWidth")?.as_f64())
        .filter(|n| n.is_finite() && *n > 0.0)
    {
        out.insert("tabsSidebarWidth".into(), Value::from(w.clamp(136.0, 640.0)));
    }

    if let Some(sel) = raw_layout.and_then(|l| l.get("home")?.get("selection")?.as_object()) {
        let srv = sel.get("server").and_then(Value::as_str).and_then(scrub_server_key);
        let dir = sel.get("directory").and_then(nonempty_str);
        if srv.is_some() || dir.is_some() {
            out.insert(
                "home".into(),
                json::pair("selection", json::obj(&mut [("server", Value::from(srv)), ("directory", Value::from(dir))])),
            );
        }
    }

    Some(Value::Object(out).to_string())
}

/// Converts a single Electron side-panel tab key into Rune's canonical panel key.
/// Returns `None` for incompatible panel types (notably `browser:tab_<uuid>`, whose string UUIDs
/// cannot map to Rune's live `u64` browser tab IDs, `apps/desktop/src/plugin_host/native/browser.rs:134`).
pub(super) fn convert_panel_key(raw: &str) -> Option<String> {
    if raw == "review:changes" {
        return Some(raw.to_owned());
    }
    if let Some(pty) = raw.strip_prefix("terminal:") {
        return (!pty.is_empty() && pty.len() <= 256).then(|| raw.to_owned());
    }
    if let Some(encoded) = raw.strip_prefix("file://") {
        let decoded = decode_electron_file_panel_path(encoded)?;
        return Some(format!("file://{decoded}"));
    }
    None
}

/// Single-decodes an Electron `file://` panel path (`packages/gui-plugins/src/file/path.ts:4-13`,
/// `packages/util/src/path.ts:115-131`): percent-decodes UTF-8 segments **exactly once** (so a
/// filename containing literal `%20`, encoded as `%2520`, decodes back to `%20`) and strips the
/// leading `/` Electron prepends to Windows drive paths (`/C:/foo` -> `C:/foo`).
fn decode_electron_file_panel_path(encoded: &str) -> Option<String> {
    if encoded.is_empty() || encoded.len() > 4096 {
        return None;
    }
    let hex = |b: u8| (b as char).to_digit(16);
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.is_empty() || decoded.contains('\0') {
        return None;
    }
    // Strip leading `/` before a Windows drive letter (`/C:/repo/a.ts` -> `C:/repo/a.ts`).
    let db = decoded.as_bytes();
    if db.len() >= 3 && db[0] == b'/' && db[1].is_ascii_alphabetic() && db[2] == b':' {
        Some(decoded[1..].to_owned())
    } else {
        Some(decoded)
    }
}

/// Joins Electron's per-window `tabs.panes` + `tabs.panes.shared` with global `layout.sessionTabs`
/// and `layout.sessionView[*].closed` into Rune's hot `opencode.window.<id>.dat / side` JSON
/// (`features/panels/src/persist.rs:52-87,193-224`) for **open session tabs in this window only**.
pub(super) fn build_window_side_json(
    tabs: &[Tab],
    tabs_info: Option<&Map<String, Value>>,
    tabs_panes: Option<&Value>,
    tabs_panes_shared: Option<&Value>,
    raw_layout: Option<&Value>,
) -> Option<String> {
    let panes_map = tabs_panes.and_then(Value::as_object);
    let shared_open = tabs_panes_shared.and_then(|v| v.get("opened")?.as_bool());
    let st_map = raw_layout.and_then(|l| l.get("sessionTabs")?.as_object());
    let sv_map = raw_layout.and_then(|l| l.get("sessionView")?.as_object());

    // Count distinct servers per session_id inside this window so bare session_id keys never collide.
    let mut sid_server: HashMap<&str, &str> = HashMap::new();
    let mut ambiguous: HashSet<&str> = HashSet::new();
    for tab in tabs {
        if let Tab::Session(sess) = tab
            && let Some(prev) = sid_server.insert(sess.session_id.as_str(), sess.server.as_str())
            && prev != sess.server.as_str()
        {
            ambiguous.insert(sess.session_id.as_str());
        }
    }

    let mut sessions = Map::new();
    for tab in tabs {
        let Tab::Session(sess) = tab else { continue };
        if ambiguous.contains(sess.session_id.as_str()) || sessions.contains_key(&sess.session_id) {
            continue;
        }
        let encoded_tk = tab.key().encode();
        let pane_obj = panes_map.and_then(|m| m.get(&encoded_tk)?.as_object());
        let dir = tabs_info.and_then(|m| nonempty_str(m.get(&encoded_tk)?.get("directory")?));
        let sk = dir.map(|d| session_state_key(&sess.server, d, &sess.session_id));
        let st_obj = sk.as_deref().and_then(|k| st_map?.get(k)?.as_object());
        let sv_obj = sk.as_deref().and_then(|k| sv_map?.get(k)?.as_object());
        if pane_obj.is_none() && st_obj.is_none() && sv_obj.is_none() {
            continue;
        }

        let mut all = Vec::<String>::new();
        let mut all_set = HashSet::<String>::new();
        let mut key_map = HashMap::<String, String>::new();
        for raw_k in arr_slice(st_obj.and_then(|o| o.get("all"))).iter().filter_map(Value::as_str).take(64) {
            if let Some(conv) = convert_panel_key(raw_k) {
                key_map.insert(raw_k.to_owned(), conv.clone());
                if all_set.insert(conv.clone()) {
                    all.push(conv);
                }
            }
        }

        let panes_out: Map<String, Value> = obj_entries(st_obj.and_then(|o| o.get("panes")))
            .filter_map(|(raw_k, pval)| {
                let conv = key_map.get(raw_k)?;
                let p = pval.as_str().filter(|p| matches!(*p, "side" | "split" | "bottom"))?;
                Some((conv.clone(), Value::from(p)))
            })
            .collect();

        let selected_out: Map<String, Value> = obj_entries(st_obj.and_then(|o| o.get("selected")))
            .filter(|(pane_name, _)| matches!(pane_name.as_str(), "side" | "split" | "bottom"))
            .filter_map(|(pane_name, raw_k)| Some((pane_name.clone(), Value::from(key_map.get(raw_k.as_str()?)?.as_str()))))
            .collect();

        let active = st_obj
            .and_then(|o| key_map.get(o.get("active")?.as_str()?).cloned())
            .or_else(|| all.first().cloned());

        let closed_out: Vec<Value> = arr_slice(sv_obj.and_then(|o| o.get("closed")))
            .iter()
            .take(MAX_CLOSED_SIDE_TABS)
            .filter_map(|c| {
                let cm = c.as_object()?;
                let conv_k = convert_panel_key(cm.get("key")?.as_str()?)?;
                let title = cm.get("title")?.as_str()?;
                let closed_ms = cm
                    .get("closed")
                    .and_then(|v| v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)))
                    .unwrap_or(0);
                // Omit opaque plugin `data` to avoid injecting incompatible payloads.
                Some(json::obj(&mut [
                    ("key", Value::String(conv_k)),
                    ("title", Value::from(title)),
                    ("iconName", Value::from(cm.get("icon").and_then(Value::as_str))),
                    ("file", Value::from(cm.get("file").and_then(Value::as_str))),
                    ("detail", Value::from(cm.get("detail").and_then(Value::as_str))),
                    ("data", Value::Null),
                    ("closedMs", Value::from(closed_ms)),
                ]))
            })
            .collect();

        let open_flag = pane_obj.and_then(|o| o.get("review")?.as_bool()).unwrap_or(false);
        let has_side_tab = all.iter().any(|k| panes_out.get(k).and_then(Value::as_str) != Some("bottom"));
        // Don't leave the side pane forced open if its only tab was an incompatible browser tab.
        let open = open_flag && (has_side_tab || arr_slice(st_obj.and_then(|o| o.get("all"))).is_empty());
        let bottom_open = pane_obj.and_then(|o| o.get("bottom")?.as_bool()).unwrap_or(true);
        let finite = |k: &str| pane_obj.and_then(|o| o.get(k)?.as_f64()).filter(|n| n.is_finite() && *n > 0.0);
        let session_width = finite("sessionWidth");
        let split_ratio = finite("splitRatio");
        let bottom_height = finite("bottomHeight");

        if !open
            && bottom_open
            && all.is_empty()
            && closed_out.is_empty()
            && session_width.is_none()
            && split_ratio.is_none()
            && bottom_height.is_none()
        {
            continue;
        }
        sessions.insert(
            sess.session_id.clone(),
            json::obj(&mut [
                ("open", Value::Bool(open)),
                ("bottomOpen", Value::Bool(bottom_open)),
                (
                    "tabState",
                    json::obj(&mut [
                        (
                            "tabs",
                            json::obj(&mut [
                                ("active", Value::from(active)),
                                ("all", json::str_array(&all)),
                                ("panes", Value::Object(panes_out)),
                                ("selected", Value::Object(selected_out)),
                            ]),
                        ),
                        ("preview", Value::Null),
                    ]),
                ),
                ("closed", Value::Array(closed_out)),
                ("sessionWidth", Value::from(session_width)),
                ("splitRatio", Value::from(split_ratio)),
                ("bottomHeight", Value::from(bottom_height)),
            ]),
        );
    }

    if sessions.is_empty() && shared_open.is_none() {
        return None;
    }
    let mut out = Map::new();
    if let Some(so) = shared_open {
        out.insert("sharedOpen".into(), Value::Bool(so));
    }
    out.insert("sessions".into(), Value::Object(sessions));
    Some(Value::Object(out).to_string())
}

/// Validates Electron's `opencode.window.<id>.dat / tabs.groups` and strips any
/// `manualAssignments` entries pointing to dropped draft tabs.
pub(super) fn sanitize_tabs_groups(raw: &str, dropped_tab_keys: &HashSet<String>) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "none" | "server" | "project"))
        .unwrap_or("none");
    let group_order = clean_nonempty_str_array(obj.get("groupOrder"), usize::MAX, 256);
    let collapsed: Map<String, Value> = obj_entries(obj.get("collapsed"))
        .take(512)
        .filter_map(|(k, b)| Some((k.clone(), Value::Bool(b.as_bool()?))))
        .collect();
    let overrides: Map<String, Value> = obj_entries(obj.get("overrides"))
        .take(256)
        .filter_map(|(k, ov)| {
            let om = ov.as_object()?;
            let mut clean = Map::new();
            if let Some(name) = om.get("name").and_then(Value::as_str) {
                clean.insert("name".into(), Value::from(name));
            }
            copy_enum_str(om, &mut clean, "color", VALID_GROUP_COLORS);
            (!clean.is_empty()).then(|| (k.clone(), Value::Object(clean)))
        })
        .collect();
    let manual_groups = clean_group_list(obj.get("manualGroups"), 200);
    let manual_assignments: Map<String, Value> = obj_entries(obj.get("manualAssignments"))
        .take(2000)
        .filter(|(tk, _)| !dropped_tab_keys.contains(tk.as_str()))
        .filter_map(|(tk, gid)| Some((tk.clone(), Value::from(nonempty_str(gid)?))))
        .collect();
    let colors: Map<String, Value> = obj_entries(obj.get("colors"))
        .take(256)
        .filter_map(|(k, c)| Some((k.clone(), Value::from(c.as_str().filter(|x| VALID_GROUP_COLORS.contains(x))?))))
        .collect();
    Some(
        json::obj(&mut [
            ("mode", Value::from(mode)),
            ("groupOrder", Value::Array(group_order)),
            ("collapsed", Value::Object(collapsed)),
            ("overrides", Value::Object(overrides)),
            ("manualGroups", Value::Array(manual_groups)),
            ("manualAssignments", Value::Object(manual_assignments)),
            ("colors", Value::Object(colors)),
        ])
        .to_string(),
    )
}

/// Canonicalizes a `Tab` JSON object's `server` field through `scrub_server_key` so window
/// tabs, `tabs.info`, `tabs.recent`, and `settings.v3` auto-approve scopes share one identity.
/// Returns `Some((old_key, new_key))` when a session tab's encoded `TabKey` changed.
pub(super) fn canonicalize_tab_server(raw_tab: &mut Value) -> Option<(String, String)> {
    let obj = raw_tab.as_object_mut()?;
    let old_srv = obj.get("server")?.as_str()?.to_owned();
    let new_srv = scrub_server_key(&old_srv)?;
    if new_srv == old_srv {
        return None;
    }
    let old_tk = Tab::from_json(&Value::Object(obj.clone())).map(|t| t.key().encode());
    obj.insert("server".into(), Value::String(new_srv));
    let new_tk = Tab::from_json(&Value::Object(obj.clone())).map(|t| t.key().encode());
    old_tk.zip(new_tk).filter(|(a, b)| a != b)
}

/// Prefixes legacy Electron draft tab IDs (raw UUIDs) with `draft_` so Rune's
/// `starts_with("draft_")` draft-vs-session checks match after cutover. Returns
/// `Some((old_encoded_tab_key, new_encoded_tab_key))` when renamed.
pub(super) fn normalize_draft_tab_id(raw_tab: &mut Value) -> Option<(String, String)> {
    let obj = raw_tab.as_object_mut()?;
    if obj.get("type").and_then(Value::as_str) != Some("draft") {
        return None;
    }
    let old_id = obj.get("draftID").and_then(Value::as_str)?.to_owned();
    if old_id.is_empty() || old_id.starts_with("draft_") {
        return None;
    }
    let new_id = format!("draft_{old_id}");
    obj.insert("draftID".into(), Value::from(new_id.as_str()));
    Some((format!("draft:{old_id}"), format!("draft:{new_id}")))
}

/// Applies `key_renames` (`old_encoded_tab_key -> new_encoded_tab_key`) across a JSON object map
/// (`tabs.info`, `tabs.panes`, `tabs.groups.manualAssignments`).
pub(super) fn remap_tab_key_object(raw: &str, renames: &HashMap<String, String>) -> String {
    if renames.is_empty() {
        return raw.to_owned();
    }
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return raw.to_owned();
    };
    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        let nk = renames.get(&k).cloned().unwrap_or(k);
        out.entry(nk).or_insert(v);
    }
    Value::Object(out).to_string()
}

/// Applies `key_renames` and `scrub_server_key` to `tabs.recent`.
pub(super) fn remap_tabs_recent(raw: &str, renames: &HashMap<String, String>) -> String {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(raw) else {
        return raw.to_owned();
    };
    let mut changed = false;
    if let Some(k) = map.get("key").and_then(Value::as_str).and_then(|k| renames.get(k)).cloned() {
        map.insert("key".into(), Value::String(k));
        changed = true;
    }
    if let Some(target) = map.get_mut("target").and_then(Value::as_object_mut)
        && let Some(srv) = target.get("server").and_then(Value::as_str)
        && let Some(clean) = scrub_server_key(srv)
        && clean != srv
    {
        target.insert("server".into(), Value::String(clean));
        changed = true;
    }
    if changed { Value::Object(map).to_string() } else { raw.to_owned() }
}

/// Validates Electron's `opencode.window.<id>.dat / tabs.autoGroups`.
pub(super) fn sanitize_tabs_auto_groups(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let clean = clean_bool_map(v.get("collapsed")?.as_object()?, 512);
    (!clean.is_empty()).then(|| json::pair("collapsed", Value::Object(clean)).to_string())
}

/// Resolves a window's normalized `lastActiveUrl` JSON string:
/// 1. Explicit renderer `Local Storage` route (`opencode.desktop.window.<id>.last-active-url`),
///    where an explicit `"/"` WINS even if `tabs.recent` names a session.
/// 2. Valid stored SQLite `lastActiveUrl` row (if any).
/// 3. Fallback derived from `tabs.recent` against `surviving_tabs` (an invalid stored route never
///    suppresses derivation).
pub(super) fn resolve_last_active_url(
    leveldb_route: Option<&str>,
    stored_url_json: Option<&str>,
    tabs_recent_json: Option<&str>,
    surviving_tabs: &[Tab],
    key_renames: &HashMap<String, String>,
) -> Option<String> {
    if let Some(href) = leveldb_route.and_then(|raw| normalize_route(raw, surviving_tabs, key_renames)) {
        return Some(Value::String(href).to_string());
    }
    if let Some(raw_json) = stored_url_json
        && let Ok(Value::String(raw)) = serde_json::from_str::<Value>(raw_json)
        && let Some(href) = normalize_route(&raw, surviving_tabs, key_renames)
    {
        return Some(Value::String(href).to_string());
    }
    let recent_key = serde_json::from_str::<Value>(tabs_recent_json?)
        .ok()?
        .get("key")?
        .as_str()
        .and_then(TabKey::parse)?;
    if !surviving_tabs.iter().any(|t| t.key() == recent_key) {
        return None;
    }
    let href = match recent_key {
        TabKey::Session { server, session_id } => Route::Session { server, session_id }.href(),
        TabKey::Draft(id) => Route::Draft(id).href(),
    };
    Some(Value::String(href).to_string())
}

/// Parses and validates an Electron route string, stripping any `#fragment` and verifying that
/// referenced session/draft targets match a surviving tab (checking BOTH server and ID, including
/// a routed child session).
fn normalize_route(raw: &str, surviving_tabs: &[Tab], key_renames: &HashMap<String, String>) -> Option<String> {
    let trimmed = raw.trim();
    let without_hash = trimmed.split('#').next().unwrap_or(trimmed);
    let parsed = Route::parse(without_hash)?;
    match &parsed {
        Route::Home => Some(Route::Home.href()),
        // `features/restore/src/lib.rs:86` maps bare `/settings` to Home; only accept explicit tab.
        Route::Settings(Some(_)) => Some(parsed.href()),
        Route::Settings(None) => None,
        Route::Draft(id) => {
            let target = key_renames
                .get(&format!("draft:{id}"))
                .and_then(|tk| tk.strip_prefix("draft:"))
                .unwrap_or(id.as_str());
            surviving_tabs
                .iter()
                .any(|t| matches!(t, Tab::Draft(d) if d.draft_id == target))
                .then(|| Route::Draft(target.to_owned()).href())
        }
        // `features/restore/src/lib.rs:141` checks `tabs.iter().any(|t| t.id == *id)` on the root tab ID.
        Route::Session { server, session_id } => surviving_tabs
            .iter()
            .any(|t| matches!(t, Tab::Session(s) if s.server == *server && s.session_id == *session_id))
            .then(|| parsed.href()),
    }
}
