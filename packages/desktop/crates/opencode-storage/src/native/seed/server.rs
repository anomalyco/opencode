//! Validated global `opencode.global.dat` migration: remote HTTP servers (scrubbed), added/used
//! projects & ordering, homepage collapsed servers, model favorites/recents/visibility/variants,
//! sidebar/navigation/inbox state, session preferences, manual unread marks, tips, and dismissals.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::{Map, Value, json};

use super::legacy::OfficialState;

const MAX_GLOBAL_ROW_BYTES: usize = 512 * 1024;
const MAX_MODEL_ITEMS: usize = 2000;
const MAX_MODEL_RECENTS: usize = 20;
const MAX_PINS: usize = 500;
const MAX_SESSIONS_LIST: usize = 2000;
const MAX_GROUPS: usize = 200;
/// Reject wildly future `free-limit.resetAt` values (> 30 days ahead) so corrupted timestamps
/// cannot lock out the composer (`features/session-menu` / `free_limit.rs:141-166`).
const MAX_FREE_LIMIT_AHEAD_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const VALID_GROUP_COLORS: &[&str] = &["blue", "green", "orange", "purple", "pink", "cyan", "gray"];

/// Parses and normalizes an `http://` or `https://` server URL using WHATWG `url::Url`
/// (matching Chromium/Electron), rejecting backslashes (which browsers treat as path separators),
/// control/whitespace chars, empty hosts, and stripping userinfo, `?query`, and `#fragment`.
pub(super) fn strip_url_userinfo(raw: &str) -> Option<String> {
    parse_clean_http_url(raw).map(|(s, _)| s)
}

/// Returns `(cleaned_url, same_origin)` where `same_origin` confirms the cleaned URL matches the
/// parsed source origin verbatim (and carried no embedded userinfo) before attaching a password.
fn parse_clean_http_url(raw: &str) -> Option<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let orig = url::Url::parse(trimmed).ok()?;
    if !matches!(orig.scheme(), "http" | "https") || orig.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let orig_origin = orig.origin().ascii_serialization();
    let mut clean = orig.clone();
    clean.set_username("").ok()?;
    clean.set_password(None).ok()?;
    clean.set_query(None);
    clean.set_fragment(None);
    let same_origin = clean.origin().ascii_serialization() == orig_origin
        && orig.username().is_empty()
        && orig.password().is_none();
    let mut out = clean.to_string();
    if clean.path() == "/" && !trimmed.ends_with('/') {
        out.pop();
    }
    Some((out, same_origin))
}

/// Sanitizes any server key or scope reference (`"sidecar"`, `"local"`, plugin id, or HTTP(S) URL).
pub(super) fn scrub_server_key(k: &str) -> Option<String> {
    if k.is_empty() || k.len() > 512 || k.contains('\0') {
        return None;
    }
    if k.contains("://") {
        strip_url_userinfo(k).map(|u| u.trim_end_matches('/').to_owned())
    } else {
        Some(k.to_owned())
    }
}

/// Sanitizes a `<serverKey>\0<id>` scoped pair; drops entries whose server URL cannot be scrubbed.
fn scrub_scoped_pair(raw: &str) -> Option<String> {
    let (srv, rest) = raw.split_once('\0')?;
    if rest.is_empty() || rest.contains('\0') {
        return None;
    }
    Some(format!("{}\0{rest}", scrub_server_key(srv)?))
}

/// Allow-lists and normalizes Official's `opencode.global.dat / server` JSON for seamless cutover:
/// - Preserves server `list` order, `type`, `displayName`, `label`, `http.url` (normalized),
///   `http.username`, and `http.password` so password-protected remote servers stay connected
///   without 401 failures (matching `apps/desktop/src/workspace/servers/mod.rs:101-134`).
/// - Drops transient `authToken` (cleared by Electron on `add()`) and strips `?query`/`#fragment`.
/// - Validates `usedProjectIDs` (preserving exact project ordering per server scope),
///   `lastProjectID`, `hostnames`, `projects`, and `hidden`.
pub(super) fn scrub_server_json(raw: &str) -> Option<(String, HashSet<String>)> {
    let root = serde_json::from_str::<Value>(raw).ok()?;
    let obj = root.as_object()?;
    let mut out = Map::new();

    let clean_key = scrub_server_key;

    if let Some(m) = obj.get("hidden").and_then(Value::as_object) {
        let mut clean = Map::new();
        for (k, v) in m {
            if let Some(ck) = clean_key(k)
                && v.as_bool() == Some(true)
            {
                clean.insert(ck, json!(true));
            }
        }
        out.insert("hidden".into(), Value::Object(clean));
    }
    for str_map in ["lastProjectID", "hostnames"] {
        if let Some(m) = obj.get(str_map).and_then(Value::as_object) {
            let mut clean = Map::new();
            for (k, v) in m {
                if let Some(ck) = clean_key(k)
                    && let Some(s) = v.as_str()
                    && !s.is_empty()
                {
                    clean.insert(ck, json!(s));
                }
            }
            out.insert(str_map.into(), Value::Object(clean));
        }
    }
    if let Some(m) = obj.get("usedProjectIDs").and_then(Value::as_object) {
        let mut clean = Map::new();
        for (k, v) in m {
            let Some(ck) = clean_key(k) else { continue };
            let Some(arr) = v.as_array() else { continue };
            let mut seen = HashSet::new();
            let ids: Vec<Value> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|id| !id.is_empty() && seen.insert((*id).to_owned()))
                .map(|id| json!(id))
                .collect();
            clean.insert(ck, Value::Array(ids));
        }
        out.insert("usedProjectIDs".into(), Value::Object(clean));
    }
    if let Some(m) = obj.get("projects").and_then(Value::as_object) {
        let mut clean = Map::new();
        for (k, v) in m {
            let Some(ck) = clean_key(k) else { continue };
            let Some(arr) = v.as_array() else { continue };
            let entries: Vec<Value> = arr
                .iter()
                .filter_map(|e| e.get("worktree").and_then(Value::as_str).filter(|w| !w.is_empty()))
                .map(|w| json!({ "worktree": w }))
                .collect();
            if !entries.is_empty() {
                clean.insert(ck, Value::Array(entries));
            }
        }
        out.insert("projects".into(), Value::Object(clean));
    }

    let mut imported_urls = HashSet::new();
    if let Some(list) = obj.get("list").and_then(Value::as_array) {
        let mut clean_list = Vec::with_capacity(list.len());
        for entry in list {
            let clean_entry = match entry {
                Value::String(raw_url) => {
                    let Some(url) = strip_url_userinfo(raw_url) else { continue };
                    imported_urls.insert(url.trim_end_matches('/').to_owned());
                    json!({ "type": "http", "http": { "url": url } })
                }
                Value::Object(em) => {
                    if let Some(t) = em.get("type").and_then(Value::as_str)
                        && t != "http"
                    {
                        continue;
                    }
                    let src = em.get("http").and_then(Value::as_object).unwrap_or(em);
                    let raw_url = src.get("url").and_then(Value::as_str);
                    let username = src.get("username").and_then(Value::as_str).filter(|s| !s.is_empty());
                    let password = src.get("password").and_then(Value::as_str).filter(|s| !s.is_empty());
                    let Some((url, same_origin)) = raw_url.and_then(parse_clean_http_url) else { continue };
                    imported_urls.insert(url.trim_end_matches('/').to_owned());
                    let mut clean_http = Map::new();
                    clean_http.insert("url".into(), json!(url));
                    if let Some(user) = username {
                        clean_http.insert("username".into(), json!(user));
                    }
                    if same_origin
                        && let Some(pwd) = password
                    {
                        clean_http.insert("password".into(), json!(pwd));
                    }
                    let mut clean = Map::new();
                    clean.insert("type".into(), json!("http"));
                    if let Some(dn) = em.get("displayName").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        clean.insert("displayName".into(), json!(dn));
                    }
                    if let Some(lb) = em.get("label").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        clean.insert("label".into(), json!(lb));
                    }
                    clean.insert("http".into(), Value::Object(clean_http));
                    Value::Object(clean)
                }
                _ => continue,
            };
            clean_list.push(clean_entry);
        }
        out.insert("list".into(), Value::Array(clean_list));
    }
    Some((Value::Object(out).to_string(), imported_urls))
}

pub(super) struct GlobalCollected {
    pub(super) rows: Vec<(String, String, String)>,
    /// `navigation.list-snapshot` is a window-restore instruction and must only be committed
    /// when `import_windows` is true (never attached to a retained Rune window on retry).
    pub(super) list_snapshot: Option<String>,
    pub(super) raw_review_panel: Option<Value>,
    pub(super) imported_server_urls: HashSet<String>,
    pub(super) has_server: bool,
}



/// Queries, validates, and collects all approved global `opencode.global.dat` keys using a
/// dedicated byte budget so large global rows can never starve window restore rows.
pub(super) fn collect_global_rows(
    state: &OfficialState<'_>,
    now_ms: i64,
    budget: &mut usize,
    notes: &mut Vec<String>,
) -> Result<GlobalCollected, String> {
    let mut rows = Vec::new();
    let mut push = |key: &str, val: String, notes: &mut Vec<String>| {
        if val.len() <= MAX_GLOBAL_ROW_BYTES && val.len() <= *budget {
            *budget -= val.len();
            rows.push(("opencode.global.dat".to_owned(), key.to_owned(), val));
        } else {
            notes.push(format!("omitted opencode.global.dat/{key} (global byte budget reached)"));
        }
    };

    let mut imported_server_urls = HashSet::new();
    let mut has_server = false;
    if let Some(raw) = state.get("opencode.global.dat", "server", MAX_GLOBAL_ROW_BYTES)?
        && let Some((scrubbed, urls)) = scrub_server_json(&raw)
    {
        imported_server_urls = urls;
        has_server = true;
        push("server", scrubbed, notes);
    }

    if let Some(raw) = state.get("opencode.global.dat", "home.servers", MAX_GLOBAL_ROW_BYTES)?
        && let Some(clean) = sanitize_home_servers(&raw)
    {
        push("home.servers", clean, notes);
    }

    if let Some(raw) = state.get("opencode.global.dat", "model", MAX_GLOBAL_ROW_BYTES)?
        && let Some(clean) = sanitize_model(&raw)
    {
        push("model", clean, notes);
    }

    let mut raw_review_panel = None;
    if let Some(raw) = state.get("opencode.global.dat", "review-panel-v2", 16 * 1024)?
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(clean) = sanitize_review_panel(&v) {
            push("review-panel-v2", clean, notes);
        }
        raw_review_panel = Some(v);
    }

    for (key, sanitizer) in [
        ("sidebar.inbox", sanitize_sidebar_inbox as fn(&str) -> Option<String>),
        ("sidebar.organize", sanitize_sidebar_organize),
        ("sidebar.view", sanitize_sidebar_view),
        ("sidebar.recent", sanitize_sidebar_recent),
        ("session.preferences", sanitize_session_preferences),
        ("navigation.pins", sanitize_navigation_pins),
        ("navigation.groups", sanitize_navigation_groups),
        ("navigation.recent-view", sanitize_recent_view),
        ("tips.queue", sanitize_tips_queue),
        ("workspace-onboarding", sanitize_workspace_onboarding),
        ("new-session.provider-tip", sanitize_provider_tip),
        ("chatgpt-usage-limit", sanitize_chatgpt_usage_limit),
    ] {
        if let Some(raw) = state.get("opencode.global.dat", key, MAX_GLOBAL_ROW_BYTES)?
            && let Some(clean) = sanitizer(&raw)
        {
            push(key, clean, notes);
        }
    }

    if let Some(raw) = state.get("opencode.global.dat", "free-limit", 4096)?
        && let Some(clean) = sanitize_free_limit(&raw, now_ms)
    {
        push("free-limit", clean, notes);
    }

    // `notification.manual-unread`: Electron stores `Persist.serverGlobal` (`{ sessions: [...] }`
    // unprefixed for local and `<scope>\0notification.manual-unread` for remotes). Rune expects
    // `Record<ServerKey, string[]>` with local keyed as `"sidecar"` (`features/session-menu/src/unread.rs`).
    if let Some(unread) = collect_manual_unread(state)? {
        push("notification.manual-unread", unread, notes);
    }

    let list_snapshot = state
        .get("opencode.global.dat", "navigation.list-snapshot", MAX_GLOBAL_ROW_BYTES)?
        .and_then(|raw| sanitize_list_snapshot(&raw));

    Ok(GlobalCollected { rows, list_snapshot, raw_review_panel, imported_server_urls, has_server })
}

fn sanitize_home_servers(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let col = v.get("collapsed")?.as_object()?;
    let mut out = Map::new();
    for (k, val) in col.iter().take(256) {
        if let Some(ck) = scrub_server_key(k)
            && let Some(b) = val.as_bool()
        {
            out.insert(ck, json!(b));
        }
    }
    Some(json!({ "collapsed": out }).to_string())
}

fn sanitize_model_ref(v: &Value) -> Option<(String, String)> {
    let p = v.get("providerID")?.as_str()?.trim();
    let m = v.get("modelID")?.as_str()?.trim();
    if p.is_empty() || m.is_empty() || p.len() > 128 || m.len() > 256 {
        return None;
    }
    Some((p.to_owned(), m.to_owned()))
}

fn sanitize_model(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;

    let mut fav_seen = HashSet::new();
    let mut favorite = Vec::new();
    for item in obj.get("favorite").and_then(Value::as_array).into_iter().flatten().take(MAX_MODEL_ITEMS) {
        if let Some((p, m)) = sanitize_model_ref(item)
            && fav_seen.insert((p.clone(), m.clone()))
        {
            favorite.push(json!({ "providerID": p, "modelID": m }));
        }
    }

    let mut user = Vec::new();
    for item in obj.get("user").and_then(Value::as_array).into_iter().flatten().take(MAX_MODEL_ITEMS) {
        let Some((p, m)) = sanitize_model_ref(item) else { continue };
        let Some(vis) = item.get("visibility").and_then(Value::as_str) else { continue };
        if !matches!(vis, "show" | "hide") {
            continue;
        }
        // Preserve legacy `user[].favorite == true` entries if absent from top-level `favorite`.
        if item.get("favorite").and_then(Value::as_bool) == Some(true)
            && fav_seen.insert((p.clone(), m.clone()))
        {
            favorite.push(json!({ "providerID": p, "modelID": m }));
        }
        user.push(json!({ "providerID": p, "modelID": m, "visibility": vis }));
    }

    let mut recent = Vec::new();
    let mut rec_seen = HashSet::new();
    for item in obj.get("recent").and_then(Value::as_array).into_iter().flatten().take(MAX_MODEL_RECENTS) {
        if let Some((p, m)) = sanitize_model_ref(item)
            && rec_seen.insert((p.clone(), m.clone()))
        {
            recent.push(json!({ "providerID": p, "modelID": m }));
        }
    }

    let mut variant = Map::new();
    for (k, val) in obj.get("variant").and_then(Value::as_object).into_iter().flatten().take(MAX_MODEL_ITEMS) {
        if k.contains('/')
            && k.len() <= 384
            && let Some(s) = val.as_str()
            && !s.is_empty()
            && s.len() <= 64
        {
            variant.insert(k.clone(), json!(s));
        }
    }

    if favorite.is_empty() && recent.is_empty() && user.is_empty() && variant.is_empty() {
        return None;
    }
    Some(json!({ "user": user, "recent": recent, "favorite": favorite, "variant": variant }).to_string())
}

fn sanitize_review_panel(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    let mut out = Map::new();
    if let Some(b) = obj.get("sidebarOpened").and_then(Value::as_bool) {
        out.insert("sidebarOpened".into(), json!(b));
    }
    if let Some(w) = obj.get("sidebarWidth").and_then(Value::as_f64).filter(|n| n.is_finite()) {
        out.insert("sidebarWidth".into(), json!(w.clamp(200.0, 480.0)));
    }
    if let Some(side) = obj.get("sidebarSide").and_then(Value::as_str).filter(|s| matches!(*s, "start" | "end")) {
        out.insert("sidebarSide".into(), json!(side));
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn sanitize_sidebar_inbox(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut out = Map::new();
    for k in ["workingExpanded", "recentExpanded", "archivedExpanded"] {
        if let Some(b) = obj.get(k).and_then(Value::as_bool) {
            out.insert(k.into(), json!(b));
        }
    }
    if let Some(p) = obj.get("workingPlacement").and_then(Value::as_str).filter(|s| matches!(*s, "shelf" | "inline")) {
        out.insert("workingPlacement".into(), json!(p));
    }
    if let Some(cutoffs) = obj.get("serverCutoffs").and_then(Value::as_object) {
        let mut clean = Map::new();
        for (k, cv) in cutoffs.iter().take(256) {
            if let Some(ck) = scrub_server_key(k)
                && let Some(ms) = as_finite_i64(cv)
            {
                clean.insert(ck, json!(ms));
            }
        }
        if !clean.is_empty() {
            out.insert("serverCutoffs".into(), Value::Object(clean));
        }
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn sanitize_sidebar_organize(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut out = Map::new();
    if let Some(b) = obj.get("projectsCollapsed").and_then(Value::as_bool) {
        out.insert("projectsCollapsed".into(), json!(b));
    }
    if let Some(exp) = obj.get("expanded") {
        if let Some(em) = exp.as_object() {
            let mut clean = Map::new();
            for (k, ev) in em.iter().take(1024) {
                if !k.is_empty()
                    && let Some(b) = ev.as_bool()
                {
                    clean.insert(k.clone(), json!(b));
                }
            }
            out.insert("expanded".into(), Value::Object(clean));
        } else if let Some(arr) = exp.as_array() {
            let items: Vec<Value> = arr.iter().filter_map(Value::as_str).take(1024).map(|s| json!(s)).collect();
            out.insert("expanded".into(), Value::Array(items));
        }
    }
    if let Some(ord) = obj.get("order") {
        if let Some(om) = ord.as_object() {
            let mut clean = Map::new();
            for (k, ov) in om.iter().take(256) {
                if let Some(arr) = ov.as_array() {
                    let ids: Vec<Value> = arr.iter().filter_map(Value::as_str).take(1024).map(|s| json!(s)).collect();
                    clean.insert(k.clone(), Value::Array(ids));
                }
            }
            out.insert("order".into(), Value::Object(clean));
        } else if let Some(arr) = ord.as_array() {
            let ids: Vec<Value> = arr.iter().filter_map(Value::as_str).take(1024).map(|s| json!(s)).collect();
            out.insert("order".into(), Value::Array(ids));
        }
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn sanitize_sidebar_view(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut out = Map::new();
    if let Some(g) = obj
        .get("grouping")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "none" | "project" | "server-project" | "server"))
    {
        out.insert("grouping".into(), json!(g));
    }
    if let Some(o) = obj
        .get("ordering")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "manual" | "updated" | "created" | "attention"))
    {
        out.insert("ordering".into(), json!(o));
    }
    if let Some(show) = obj.get("show").and_then(Value::as_object) {
        let mut clean = Map::new();
        for k in ["recent", "subagents", "serverLabels"] {
            if let Some(b) = show.get(k).and_then(Value::as_bool) {
                clean.insert(k.into(), json!(b));
            }
        }
        if !clean.is_empty() {
            out.insert("show".into(), Value::Object(clean));
        }
    }
    if let Some(col) = obj.get("collapsed").and_then(Value::as_object) {
        out.insert("collapsed".into(), Value::Object(clean_bool_map(col, 1024)));
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn sanitize_sidebar_recent(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let arr = v.get("pins")?.as_array()?;
    let pins: Vec<Value> = arr
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| s.len() <= 512)
        .filter_map(scrub_scoped_pair)
        .take(MAX_PINS)
        .map(|s| json!(s))
        .collect();
    (!pins.is_empty()).then(|| json!({ "pins": pins }).to_string())
}

fn sanitize_session_preferences(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let list = |k: &str| -> Vec<Value> {
        obj.get(k)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| s.len() <= 512)
            .filter_map(scrub_scoped_pair)
            .take(MAX_SESSIONS_LIST)
            .map(|s| json!(s))
            .collect()
    };
    let hidden = list("hidden");
    let muted = list("muted");
    let mut until = Map::new();
    for (k, uv) in obj.get("hiddenUntilReply").and_then(Value::as_object).into_iter().flatten().take(MAX_SESSIONS_LIST) {
        if k.len() <= 512
            && let Some(ck) = scrub_scoped_pair(k)
            && let Some(ms) = as_finite_i64(uv)
        {
            until.insert(ck, json!(ms));
        }
    }
    if hidden.is_empty() && muted.is_empty() && until.is_empty() {
        return None;
    }
    Some(json!({ "hidden": hidden, "muted": muted, "hiddenUntilReply": until }).to_string())
}

fn sanitize_navigation_pins(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut items = Vec::new();
    for item in obj.get("items").and_then(Value::as_array).into_iter().flatten().take(MAX_PINS) {
        let Some(im) = item.as_object() else { continue };
        match im.get("type").and_then(Value::as_str) {
            Some("session") => {
                if let (Some(srv), Some(sid)) = (
                    im.get("server").and_then(Value::as_str).and_then(scrub_server_key),
                    im.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty()),
                ) {
                    items.push(json!({ "type": "session", "server": srv, "sessionId": sid }));
                }
            }
            Some("group") => {
                let (Some(id), Some(name), Some(color)) = (
                    im.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()),
                    im.get("name").and_then(Value::as_str),
                    im.get("color").and_then(Value::as_str).filter(|c| VALID_GROUP_COLORS.contains(c)),
                ) else {
                    continue;
                };
                let sessions: Vec<Value> = im
                    .get("sessions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .take(MAX_PINS)
                    .filter_map(|s| {
                        let srv = s.get("server")?.as_str().and_then(scrub_server_key)?;
                        let sid = s.get("sessionId")?.as_str().filter(|x| !x.is_empty())?;
                        Some(json!({ "server": srv, "sessionId": sid }))
                    })
                    .collect();
                items.push(json!({ "type": "group", "id": id, "name": name, "color": color, "sessions": sessions }));
            }
            _ => {}
        }
    }
    let collapsed = obj.get("collapsed").and_then(Value::as_object).map(|m| clean_bool_map(m, MAX_GROUPS)).unwrap_or_default();
    if items.is_empty() && collapsed.is_empty() {
        return None;
    }
    Some(json!({ "items": items, "collapsed": collapsed }).to_string())
}

fn sanitize_navigation_groups(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut groups = Vec::new();
    for g in obj.get("groups").and_then(Value::as_array).into_iter().flatten().take(MAX_GROUPS) {
        let (Some(id), Some(name), Some(color)) = (
            g.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()),
            g.get("name").and_then(Value::as_str),
            g.get("color").and_then(Value::as_str).filter(|c| VALID_GROUP_COLORS.contains(c)),
        ) else {
            continue;
        };
        groups.push(json!({ "id": id, "name": name, "color": color }));
    }
    let mut membership = Map::new();
    for (k, mv) in obj.get("membership").and_then(Value::as_object).into_iter().flatten().take(MAX_SESSIONS_LIST) {
        if let Some(ck) = scrub_scoped_pair(k)
            && let Some(gid) = mv.as_str().filter(|s| !s.is_empty())
        {
            membership.insert(ck, json!(gid));
        }
    }
    let order: Vec<Value> = obj
        .get("order")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .take(MAX_SESSIONS_LIST)
        .map(|s| json!(s))
        .collect();
    if groups.is_empty() && membership.is_empty() && order.is_empty() {
        return None;
    }
    Some(json!({ "groups": groups, "membership": membership, "order": order }).to_string())
}

fn sanitize_list_snapshot(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let keys: Vec<Value> = obj
        .get("keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .take(MAX_PINS)
        .map(|s| json!(s))
        .collect();
    let sessions: Vec<Value> = obj
        .get("sessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_PINS)
        .filter_map(|s| {
            let srv = s.get("server")?.as_str().filter(|x| !x.is_empty())?;
            let sid = s.get("sessionId")?.as_str().filter(|x| !x.is_empty())?;
            Some(json!({ "server": srv, "sessionId": sid }))
        })
        .collect();
    if keys.is_empty() && sessions.is_empty() {
        return None;
    }
    Some(json!({ "keys": keys, "sessions": sessions }).to_string())
}

fn sanitize_recent_view(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut out = Map::new();
    if let Some(g) = obj
        .get("groupBy")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "none" | "date" | "status" | "project" | "server"))
    {
        out.insert("groupBy".into(), json!(g));
    }
    if let Some(s) = obj
        .get("sortBy")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "updated" | "created" | "name"))
    {
        out.insert("sortBy".into(), json!(s));
    }
    if let Some(d) = obj.get("direction").and_then(Value::as_str).filter(|s| matches!(*s, "desc" | "asc")) {
        out.insert("direction".into(), json!(d));
    }
    for k in ["metadata", "emptyGroups"] {
        if let Some(b) = obj.get(k).and_then(Value::as_bool) {
            out.insert(k.into(), json!(b));
        }
    }
    if let Some(col) = obj.get("collapsed").and_then(Value::as_array) {
        let arr: Vec<Value> = col.iter().filter_map(Value::as_str).take(512).map(|s| json!(s)).collect();
        out.insert("collapsed".into(), Value::Array(arr));
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn sanitize_tips_queue(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let current = obj.get("current").and_then(Value::as_str).unwrap_or("");
    let dismissed: Vec<Value> = obj
        .get("dismissed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(64)
        .map(|s| json!(s))
        .collect();
    Some(
        json!({
            "current": current,
            "shownAt": obj.get("shownAt").and_then(as_finite_i64).unwrap_or(0),
            "dismissed": dismissed,
            "dismissedAt": obj.get("dismissedAt").and_then(as_finite_i64).unwrap_or(0),
            "firstSeen": obj.get("firstSeen").and_then(as_finite_i64).unwrap_or(0),
        })
        .to_string(),
    )
}

fn sanitize_workspace_onboarding(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let used = v.get("used")?.as_bool()?;
    Some(json!({ "used": used }).to_string())
}

fn sanitize_provider_tip(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let ms = v.get("dismissedAt").and_then(as_finite_i64)?;
    (ms >= 0).then(|| json!({ "dismissedAt": ms }).to_string())
}

fn sanitize_chatgpt_usage_limit(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    match v.get("lastSeenAt")? {
        Value::Null => Some(json!({ "lastSeenAt": null }).to_string()),
        other => as_finite_i64(other).filter(|&ms| ms >= 0).map(|ms| json!({ "lastSeenAt": ms }).to_string()),
    }
}

fn sanitize_free_limit(raw: &str, now_ms: i64) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    match v.get("resetAt")? {
        Value::Null => Some(json!({ "resetAt": null }).to_string()),
        other => {
            let ms = as_finite_i64(other)?;
            let max_allowed = now_ms.saturating_add(MAX_FREE_LIMIT_AHEAD_MS);
            (ms >= 0 && ms <= max_allowed).then(|| json!({ "resetAt": ms }).to_string())
        }
    }
}

fn collect_manual_unread(state: &OfficialState<'_>) -> Result<Option<String>, String> {
    let entries = state.list_server_global("notification.manual-unread", MAX_GLOBAL_ROW_BYTES)?;
    if entries.is_empty() {
        return Ok(None);
    }
    let mut marks: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (scope, raw) in entries {
        let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
        let Some(arr) = v.get("sessions").and_then(Value::as_array) else { continue };
        let Some(server_key) = (if scope == "local" { Some("sidecar".to_owned()) } else { scrub_server_key(&scope) }) else { continue };
        let set = marks.entry(server_key).or_default();
        for sid in arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).take(MAX_SESSIONS_LIST) {
            set.insert(sid.to_owned());
        }
    }
    marks.retain(|_, s| !s.is_empty());
    if marks.is_empty() {
        return Ok(None);
    }
    let map: Map<String, Value> = marks
        .into_iter()
        .map(|(srv, sids)| (srv, Value::Array(sids.into_iter().map(|s| json!(s)).collect())))
        .collect();
    Ok(Some(Value::Object(map).to_string()))
}

fn clean_bool_map(m: &Map<String, Value>, limit: usize) -> Map<String, Value> {
    m.iter()
        .take(limit)
        .filter_map(|(k, v)| (!k.is_empty()).then(|| Some((k.clone(), json!(v.as_bool()?)))).flatten())
        .collect()
}

fn as_finite_i64(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    let f = v.as_f64()?;
    (f.is_finite() && f >= i64::MIN as f64 && f <= i64::MAX as f64).then_some(f.trunc() as i64)
}