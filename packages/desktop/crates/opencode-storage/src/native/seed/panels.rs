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
use serde_json::{Map, Value, json};

use super::server::scrub_server_key;
use super::workspace::session_state_key;

const MAX_CLOSED_SIDE_TABS: usize = 30;
const VALID_GROUP_COLORS: &[&str] = &["blue", "green", "orange", "purple", "pink", "cyan", "gray"];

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
    sidebar.insert("opened".into(), json!(sidebar_open.unwrap_or(true)));
    if let Some(w) = raw_layout
        .and_then(|l| l.get("sidebar"))
        .and_then(|s| s.get("width"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
    {
        // Preserved untouched per `features/restore/src/persist.rs:252` (vertical strip uses `tabsSidebarWidth`).
        sidebar.insert("width".into(), json!(w));
    }
    out.insert("sidebar".into(), Value::Object(sidebar));

    if let Some(w) = raw_layout
        .and_then(|l| l.get("tabsSidebarWidth"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
    {
        out.insert("tabsSidebarWidth".into(), json!(w.clamp(136.0, 640.0)));
    }

    if let Some(sel) = raw_layout
        .and_then(|l| l.get("home"))
        .and_then(|h| h.get("selection"))
        .and_then(Value::as_object)
    {
        let srv = sel.get("server").and_then(Value::as_str).and_then(scrub_server_key);
        let dir = sel.get("directory").and_then(Value::as_str).filter(|s| !s.is_empty());
        if srv.is_some() || dir.is_some() {
            out.insert("home".into(), json!({ "selection": { "server": srv, "directory": dir } }));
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
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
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
    let shared_open = tabs_panes_shared
        .and_then(|v| v.get("opened"))
        .and_then(Value::as_bool);
    let st_map = raw_layout.and_then(|l| l.get("sessionTabs")).and_then(Value::as_object);
    let sv_map = raw_layout.and_then(|l| l.get("sessionView")).and_then(Value::as_object);

    // Count distinct servers per session_id inside this window so bare session_id keys never collide.
    let mut sid_server: HashMap<&str, &str> = HashMap::new();
    let mut ambiguous: HashSet<&str> = HashSet::new();
    for tab in tabs {
        if let Tab::Session(sess) = tab {
            match sid_server.get(sess.session_id.as_str()) {
                None => {
                    sid_server.insert(sess.session_id.as_str(), sess.server.as_str());
                }
                Some(&prev) if prev != sess.server.as_str() => {
                    ambiguous.insert(sess.session_id.as_str());
                }
                Some(_) => {}
            }
        }
    }

    let mut sessions = Map::new();
    for tab in tabs {
        let Tab::Session(sess) = tab else { continue };
        if ambiguous.contains(sess.session_id.as_str()) || sessions.contains_key(&sess.session_id) {
            continue;
        }
        let encoded_tk = tab.key().encode();
        let pane_obj = panes_map.and_then(|m| m.get(&encoded_tk)).and_then(Value::as_object);
        let dir = tabs_info
            .and_then(|m| m.get(&encoded_tk))
            .and_then(|i| i.get("directory"))
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty());
        let sk = dir.map(|d| session_state_key(&sess.server, d, &sess.session_id));
        let st_obj = sk.as_deref().and_then(|k| st_map.and_then(|m| m.get(k))).and_then(Value::as_object);
        let sv_obj = sk.as_deref().and_then(|k| sv_map.and_then(|m| m.get(k))).and_then(Value::as_object);

        if pane_obj.is_none() && st_obj.is_none() && sv_obj.is_none() {
            continue;
        }

        let mut all = Vec::<String>::new();
        let mut all_set = HashSet::<String>::new();
        let mut key_map = HashMap::<String, String>::new();
        for raw_k in st_obj
            .and_then(|o| o.get("all"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(64)
        {
            if let Some(conv) = convert_panel_key(raw_k) {
                key_map.insert(raw_k.to_owned(), conv.clone());
                if all_set.insert(conv.clone()) {
                    all.push(conv);
                }
            }
        }

        let mut panes_out = Map::new();
        for (raw_k, pval) in st_obj
            .and_then(|o| o.get("panes"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if let Some(conv) = key_map.get(raw_k)
                && let Some(p) = pval.as_str().filter(|p| matches!(*p, "side" | "split" | "bottom"))
            {
                panes_out.insert(conv.clone(), json!(p));
            }
        }

        let mut selected_out = Map::new();
        for (pane_name, raw_k) in st_obj
            .and_then(|o| o.get("selected"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if matches!(pane_name.as_str(), "side" | "split" | "bottom")
                && let Some(rk) = raw_k.as_str()
                && let Some(conv) = key_map.get(rk)
            {
                selected_out.insert(pane_name.clone(), json!(conv));
            }
        }

        let active = st_obj
            .and_then(|o| o.get("active"))
            .and_then(Value::as_str)
            .and_then(|rk| key_map.get(rk).cloned())
            .or_else(|| all.first().cloned());

        let mut closed_out = Vec::new();
        for c in sv_obj
            .and_then(|o| o.get("closed"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(MAX_CLOSED_SIDE_TABS)
        {
            let Some(cm) = c.as_object() else { continue };
            let Some(raw_k) = cm.get("key").and_then(Value::as_str) else { continue };
            let Some(conv_k) = convert_panel_key(raw_k) else { continue };
            let Some(title) = cm.get("title").and_then(Value::as_str) else { continue };
            let closed_ms = cm
                .get("closed")
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)))
                .unwrap_or(0);
            // Omit opaque plugin `data` to avoid injecting incompatible payloads.
            closed_out.push(json!({
                "key": conv_k,
                "title": title,
                "iconName": cm.get("icon").and_then(Value::as_str),
                "file": cm.get("file").and_then(Value::as_str),
                "detail": cm.get("detail").and_then(Value::as_str),
                "data": Value::Null,
                "closedMs": closed_ms,
            }));
        }

        let open_flag = pane_obj.and_then(|o| o.get("review")).and_then(Value::as_bool).unwrap_or(false);
        let has_side_tab = all.iter().any(|k| panes_out.get(k).and_then(Value::as_str) != Some("bottom"));
        // Don't leave the side pane forced open if its only tab was an incompatible browser tab.
        let open = open_flag && (has_side_tab || st_obj.and_then(|o| o.get("all")).and_then(Value::as_array).is_none_or(Vec::is_empty));
        let bottom_open = pane_obj.and_then(|o| o.get("bottom")).and_then(Value::as_bool).unwrap_or(true);
        let finite = |k: &str| pane_obj.and_then(|o| o.get(k)).and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0);
        let session_width = finite("sessionWidth");
        let split_ratio = finite("splitRatio");
        let bottom_height = finite("bottomHeight");

        if !open && bottom_open && all.is_empty() && closed_out.is_empty() && session_width.is_none() && split_ratio.is_none() && bottom_height.is_none() {
            continue;
        }
        sessions.insert(
            sess.session_id.clone(),
            json!({
                "open": open,
                "bottomOpen": bottom_open,
                "tabState": {
                    "tabs": {
                        "active": active,
                        "all": all,
                        "panes": panes_out,
                        "selected": selected_out,
                    },
                    "preview": Value::Null,
                },
                "closed": closed_out,
                "sessionWidth": session_width,
                "splitRatio": split_ratio,
                "bottomHeight": bottom_height,
            }),
        );
    }

    if sessions.is_empty() && shared_open.is_none() {
        return None;
    }
    let mut out = Map::new();
    if let Some(so) = shared_open {
        out.insert("sharedOpen".into(), json!(so));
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
    let group_order: Vec<Value> = obj
        .get("groupOrder")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .take(256)
        .map(|s| json!(s))
        .collect();
    let collapsed: Map<String, Value> = obj
        .get("collapsed")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .take(512)
        .filter_map(|(k, b)| Some((k.clone(), json!(b.as_bool()?))))
        .collect();
    let mut overrides = Map::new();
    for (k, ov) in obj.get("overrides").and_then(Value::as_object).into_iter().flatten().take(256) {
        let Some(om) = ov.as_object() else { continue };
        let mut clean = Map::new();
        if let Some(name) = om.get("name").and_then(Value::as_str) {
            clean.insert("name".into(), json!(name));
        }
        if let Some(color) = om.get("color").and_then(Value::as_str).filter(|c| VALID_GROUP_COLORS.contains(c)) {
            clean.insert("color".into(), json!(color));
        }
        if !clean.is_empty() {
            overrides.insert(k.clone(), Value::Object(clean));
        }
    }
    let mut manual_groups = Vec::new();
    for g in obj.get("manualGroups").and_then(Value::as_array).into_iter().flatten().take(200) {
        let (Some(id), Some(name), Some(color)) = (
            g.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()),
            g.get("name").and_then(Value::as_str),
            g.get("color").and_then(Value::as_str).filter(|c| VALID_GROUP_COLORS.contains(c)),
        ) else {
            continue;
        };
        manual_groups.push(json!({ "id": id, "name": name, "color": color }));
    }
    let mut manual_assignments = Map::new();
    for (tk, gid) in obj.get("manualAssignments").and_then(Value::as_object).into_iter().flatten().take(2000) {
        if !dropped_tab_keys.contains(tk)
            && let Some(g) = gid.as_str().filter(|s| !s.is_empty())
        {
            manual_assignments.insert(tk.clone(), json!(g));
        }
    }
    let colors: Map<String, Value> = obj
        .get("colors")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .take(256)
        .filter_map(|(k, c)| {
            let cs = c.as_str().filter(|x| VALID_GROUP_COLORS.contains(x))?;
            Some((k.clone(), json!(cs)))
        })
        .collect();
    Some(
        json!({
            "mode": mode,
            "groupOrder": group_order,
            "collapsed": collapsed,
            "overrides": overrides,
            "manualGroups": manual_groups,
            "manualAssignments": manual_assignments,
            "colors": colors,
        })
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
    obj.insert("server".into(), json!(new_srv));
    let new_tk = Tab::from_json(&Value::Object(obj.clone())).map(|t| t.key().encode());
    old_tk.zip(new_tk).filter(|(a, b)| a != b)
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
        map.insert("key".into(), json!(k));
        changed = true;
    }
    if let Some(target) = map.get_mut("target").and_then(Value::as_object_mut)
        && let Some(srv) = target.get("server").and_then(Value::as_str)
        && let Some(clean) = scrub_server_key(srv)
        && clean != srv
    {
        target.insert("server".into(), json!(clean));
        changed = true;
    }
    if changed { Value::Object(map).to_string() } else { raw.to_owned() }
}

/// Validates Electron's `opencode.window.<id>.dat / tabs.autoGroups`.
pub(super) fn sanitize_tabs_auto_groups(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let col = v.get("collapsed")?.as_object()?;
    let clean: Map<String, Value> = col
        .iter()
        .take(512)
        .filter_map(|(k, b)| (!k.is_empty()).then(|| Some((k.clone(), json!(b.as_bool()?)))).flatten())
        .collect();
    (!clean.is_empty()).then(|| json!({ "collapsed": clean }).to_string())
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
) -> Option<String> {
    if let Some(raw) = leveldb_route
        && let Some(href) = normalize_route(raw, surviving_tabs)
    {
        return Some(json!(href).to_string());
    }
    if let Some(raw_json) = stored_url_json
        && let Ok(Value::String(raw)) = serde_json::from_str::<Value>(raw_json)
        && let Some(href) = normalize_route(&raw, surviving_tabs)
    {
        return Some(json!(href).to_string());
    }
    let recent_raw = tabs_recent_json?;
    let recent_key = serde_json::from_str::<Value>(recent_raw)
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
    Some(json!(href).to_string())
}

/// Parses and validates an Electron route string, stripping any `#fragment` and verifying that
/// referenced session/draft targets match a surviving tab (checking BOTH server and ID, including
/// a routed child session).
fn normalize_route(raw: &str, surviving_tabs: &[Tab]) -> Option<String> {
    let trimmed = raw.trim();
    let without_hash = trimmed.split('#').next().unwrap_or(trimmed);
    let parsed = Route::parse(without_hash)?;
    match &parsed {
        Route::Home => Some(Route::Home.href()),
        // `features/restore/src/lib.rs:86` maps bare `/settings` to Home; only accept explicit tab.
        Route::Settings(Some(_)) => Some(parsed.href()),
        Route::Settings(None) => None,
        Route::Draft(id) => surviving_tabs
            .iter()
            .any(|t| matches!(t, Tab::Draft(d) if d.draft_id == *id))
            .then(|| parsed.href()),
        // `features/restore/src/lib.rs:141` checks `tabs.iter().any(|t| t.id == *id)` on the root tab ID.
        Route::Session { server, session_id } => surviving_tabs
            .iter()
            .any(|t| matches!(t, Tab::Session(s) if s.server == *server && s.session_id == *session_id))
            .then(|| parsed.href()),
    }
}