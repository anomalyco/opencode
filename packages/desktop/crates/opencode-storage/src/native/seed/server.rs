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

pub(super) const VALID_GROUP_COLORS: &[&str] = &["blue", "green", "orange", "purple", "pink", "cyan", "gray"];

pub(super) fn nonempty_str(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

pub(super) fn bounded_str(v: &Value, max_len: usize) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty() && s.len() <= max_len)
}

pub(super) fn arr_slice(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

pub(super) fn obj_entries(v: Option<&Value>) -> impl Iterator<Item = (&String, &Value)> {
    v.and_then(Value::as_object).into_iter().flatten()
}

fn scrub_object(v: &Value, f: impl FnOnce(&Map<String, Value>, &mut Map<String, Value>)) -> Option<String> {
    let mut out = Map::new();
    f(v.as_object()?, &mut out);
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn scrub_json_object(raw: &str, f: impl FnOnce(&Map<String, Value>, &mut Map<String, Value>)) -> Option<String> {
    scrub_object(&serde_json::from_str::<Value>(raw).ok()?, f)
}

pub(super) fn copy_bool_keys(src: &Map<String, Value>, dst: &mut Map<String, Value>, keys: &[&str]) {
    for &k in keys {
        if let Some(b) = src.get(k).and_then(Value::as_bool) {
            dst.insert(k.to_owned(), Value::Bool(b));
        }
    }
}

pub(super) fn copy_enum_str(src: &Map<String, Value>, dst: &mut Map<String, Value>, key: &str, allowed: &[&str]) {
    if let Some(s) = src.get(key).and_then(Value::as_str).filter(|s| allowed.contains(s)) {
        dst.insert(key.to_owned(), Value::from(s));
    }
}

fn copy_nonempty_str(src: &Map<String, Value>, dst: &mut Map<String, Value>, key: &str) {
    if let Some(s) = src.get(key).and_then(nonempty_str) {
        dst.insert(key.to_owned(), Value::from(s));
    }
}

pub(super) fn clean_bool_map(m: &Map<String, Value>, limit: usize) -> Map<String, Value> {
    m.iter()
        .take(limit)
        .filter(|(k, _)| !k.is_empty())
        .filter_map(|(k, v)| Some((k.clone(), Value::Bool(v.as_bool()?))))
        .collect()
}

pub(super) fn clean_str_list<'a, T: Into<Value>>(
    arr: &'a [Value],
    limit: usize,
    map: impl FnMut(&'a str) -> Option<T>,
) -> Vec<Value> {
    arr.iter().filter_map(Value::as_str).filter_map(map).take(limit).map(Into::into).collect()
}

fn clean_str_array(arr: &[Value], limit: usize) -> Vec<Value> {
    clean_str_list(arr, limit, Some)
}

pub(super) fn clean_nonempty_str_array(v: Option<&Value>, max_len: usize, limit: usize) -> Vec<Value> {
    clean_str_list(arr_slice(v), limit, |s| (!s.is_empty() && s.len() <= max_len).then_some(s))
}

fn clean_scoped_array(v: Option<&Value>, limit: usize) -> Vec<Value> {
    clean_str_list(arr_slice(v), limit, |s| if s.len() <= 512 { scrub_scoped_pair(s) } else { None })
}

fn clean_server_map(m: &Map<String, Value>, limit: usize, mut map_val: impl FnMut(&Value) -> Option<Value>) -> Map<String, Value> {
    m.iter().take(limit).filter_map(|(k, v)| Some((scrub_server_key(k)?, map_val(v)?))).collect()
}

fn group_fields(g: &Value) -> Option<(&str, &str, &str)> {
    Some((
        nonempty_str(g.get("id")?)?,
        g.get("name")?.as_str()?,
        g.get("color")?.as_str().filter(|c| VALID_GROUP_COLORS.contains(c))?,
    ))
}

pub(super) fn clean_group_list(v: Option<&Value>, limit: usize) -> Vec<Value> {
    arr_slice(v)
        .iter()
        .take(limit)
        .filter_map(|g| group_fields(g).map(|(id, name, color)| json!({ "id": id, "name": name, "color": color })))
        .collect()
}

fn single_field_json(key: &str, val: Value) -> String {
    let mut out = Map::new();
    out.insert(key.to_owned(), val);
    Value::Object(out).to_string()
}

/// Trims and parses a URL with WHATWG `url::Url`, rejecting empty, oversized, backslash, control,
/// and whitespace-containing inputs.
pub(super) fn parse_trimmed_url(raw: &str, max_len: usize) -> Option<(&str, url::Url)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > max_len
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some((trimmed, url::Url::parse(trimmed).ok()?))
}

/// Parses and normalizes an `http://` or `https://` server URL using WHATWG `url::Url`
/// (matching Chromium/Electron), rejecting backslashes (which browsers treat as path separators),
/// control/whitespace chars, empty hosts, and stripping userinfo, `?query`, and `#fragment`.
pub(super) fn strip_url_userinfo(raw: &str) -> Option<String> {
    parse_clean_http_url(raw).map(|(s, _)| s)
}

/// Returns `(cleaned_url, same_origin)` where `same_origin` confirms the cleaned URL matches the
/// parsed source origin verbatim (and carried no embedded userinfo) before attaching a password.
fn parse_clean_http_url(raw: &str) -> Option<(String, bool)> {
    let (trimmed, orig) = parse_trimmed_url(raw, usize::MAX)?;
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

/// Splits and sanitizes a `<serverKey>\0<id>` scoped pair, returning `(canonical_server, id)`.
pub(super) fn split_scrub_scoped(raw: &str) -> Option<(String, &str)> {
    let (srv, rest) = raw.split_once('\0')?;
    if rest.is_empty() || rest.contains('\0') {
        return None;
    }
    Some((scrub_server_key(srv)?, rest))
}

/// Sanitizes a `<serverKey>\0<id>` scoped pair; drops entries whose server URL cannot be scrubbed.
fn scrub_scoped_pair(raw: &str) -> Option<String> {
    let (srv, rest) = split_scrub_scoped(raw)?;
    Some(format!("{srv}\0{rest}"))
}

fn scrub_server_entry(entry: &Value, imported_urls: &mut HashSet<String>) -> Option<Value> {
    match entry {
        Value::String(raw_url) => {
            let url = strip_url_userinfo(raw_url)?;
            imported_urls.insert(url.trim_end_matches('/').to_owned());
            Some(json!({ "type": "http", "http": { "url": url } }))
        }
        Value::Object(em) => {
            if em.get("type").and_then(Value::as_str).is_some_and(|t| t != "http") {
                return None;
            }
            let src = em.get("http").and_then(Value::as_object).unwrap_or(em);
            let (url, same_origin) = parse_clean_http_url(src.get("url")?.as_str()?)?;
            imported_urls.insert(url.trim_end_matches('/').to_owned());
            let mut clean_http = Map::new();
            clean_http.insert("url".into(), Value::String(url));
            copy_nonempty_str(src, &mut clean_http, "username");
            if same_origin {
                copy_nonempty_str(src, &mut clean_http, "password");
            }
            let mut clean = Map::new();
            clean.insert("type".into(), Value::from("http"));
            copy_nonempty_str(em, &mut clean, "displayName");
            copy_nonempty_str(em, &mut clean, "label");
            clean.insert("http".into(), Value::Object(clean_http));
            Some(Value::Object(clean))
        }
        _ => None,
    }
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
    let mut copy_map = |key: &str, f: fn(&Value) -> Option<Value>| {
        if let Some(m) = obj.get(key).and_then(Value::as_object) {
            out.insert(key.into(), Value::Object(clean_server_map(m, usize::MAX, f)));
        }
    };
    copy_map("hidden", |v| (v.as_bool() == Some(true)).then_some(Value::Bool(true)));
    for k in ["lastProjectID", "hostnames"] {
        copy_map(k, |v| nonempty_str(v).map(Value::from));
    }
    copy_map("usedProjectIDs", |v| {
        let mut seen = HashSet::new();
        Some(Value::Array(
            v.as_array()?.iter().filter_map(nonempty_str).filter(|id| seen.insert(*id)).map(Value::from).collect(),
        ))
    });
    copy_map("projects", |v| {
        let entries: Vec<Value> = v
            .as_array()?
            .iter()
            .filter_map(|e| nonempty_str(e.get("worktree")?).map(|w| json!({ "worktree": w })))
            .collect();
        (!entries.is_empty()).then_some(Value::Array(entries))
    });

    let mut imported_urls = HashSet::new();
    if let Some(list) = obj.get("list").and_then(Value::as_array) {
        out.insert("list".into(), Value::Array(list.iter().filter_map(|e| scrub_server_entry(e, &mut imported_urls)).collect()));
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
    let mut push = |key: &str, val: String| {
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
        push("server", scrubbed);
    }

    collect_batch(state, &[("home.servers", sanitize_home_servers), ("model", sanitize_model)], &mut push)?;

    let mut raw_review_panel = None;
    if let Some(raw) = state.get("opencode.global.dat", "review-panel-v2", 16 * 1024)?
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(clean) = sanitize_review_panel(&v) {
            push("review-panel-v2", clean);
        }
        raw_review_panel = Some(v);
    }

    collect_batch(
        state,
        &[
            ("sidebar.inbox", sanitize_sidebar_inbox),
            ("sidebar.organize", sanitize_sidebar_organize),
            ("sidebar.view", sanitize_sidebar_view),
            ("sidebar.recent", sanitize_sidebar_recent),
            ("session.preferences", sanitize_session_preferences),
            ("navigation.pins", sanitize_navigation_pins),
            ("navigation.groups", sanitize_navigation_groups),
            ("navigation.recent-view", sanitize_recent_view),
            ("tips.queue", sanitize_tips_queue),
            ("workspace-onboarding", |r: &str| {
                Some(single_field_json("used", Value::Bool(serde_json::from_str::<Value>(r).ok()?.get("used")?.as_bool()?)))
            }),
            ("new-session.provider-tip", |r: &str| {
                let ms = serde_json::from_str::<Value>(r).ok()?.get("dismissedAt").and_then(as_finite_i64)?;
                (ms >= 0).then(|| single_field_json("dismissedAt", Value::from(ms)))
            }),
            ("chatgpt-usage-limit", |r: &str| sanitize_nullable_timestamp(r, "lastSeenAt", i64::MAX)),
        ],
        &mut push,
    )?;

    if let Some(raw) = state.get("opencode.global.dat", "free-limit", 4096)?
        && let Some(clean) = sanitize_nullable_timestamp(&raw, "resetAt", now_ms.saturating_add(MAX_FREE_LIMIT_AHEAD_MS))
    {
        push("free-limit", clean);
    }

    // `notification.manual-unread`: Electron stores `Persist.serverGlobal` (`{ sessions: [...] }`
    // unprefixed for local and `<scope>\0notification.manual-unread` for remotes). Rune expects
    // `Record<ServerKey, string[]>` with local keyed as `"sidecar"` (`features/session-menu/src/unread.rs`).
    if let Some(unread) = collect_manual_unread(state)? {
        push("notification.manual-unread", unread);
    }

    let list_snapshot = state
        .get("opencode.global.dat", "navigation.list-snapshot", MAX_GLOBAL_ROW_BYTES)?
        .and_then(|raw| sanitize_list_snapshot(&raw));

    Ok(GlobalCollected { rows, list_snapshot, raw_review_panel, imported_server_urls, has_server })
}

fn collect_batch(
    state: &OfficialState<'_>,
    items: &[(&str, fn(&str) -> Option<String>)],
    push: &mut impl FnMut(&str, String),
) -> Result<(), String> {
    for &(key, sanitizer) in items {
        if let Some(raw) = state.get("opencode.global.dat", key, MAX_GLOBAL_ROW_BYTES)?
            && let Some(clean) = sanitizer(&raw)
        {
            push(key, clean);
        }
    }
    Ok(())
}

fn sanitize_home_servers(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let out = clean_server_map(v.get("collapsed")?.as_object()?, 256, |val| val.as_bool().map(Value::Bool));
    Some(single_field_json("collapsed", Value::Object(out)))
}

fn sanitize_model_ref(v: &Value) -> Option<(&str, &str)> {
    let p = v.get("providerID")?.as_str()?.trim();
    let m = v.get("modelID")?.as_str()?.trim();
    (!p.is_empty() && !m.is_empty() && p.len() <= 128 && m.len() <= 256).then_some((p, m))
}

fn collect_model_refs<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    limit: usize,
    seen: &mut HashSet<(&'a str, &'a str)>,
) -> Vec<Value> {
    arr_slice(obj.get(key))
        .iter()
        .take(limit)
        .filter_map(sanitize_model_ref)
        .filter(|pair| seen.insert(*pair))
        .map(|(p, m)| json!({ "providerID": p, "modelID": m }))
        .collect()
}

fn sanitize_model(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut fav_seen = HashSet::new();
    let mut favorite = collect_model_refs(obj, "favorite", MAX_MODEL_ITEMS, &mut fav_seen);

    let mut user = Vec::new();
    for item in arr_slice(obj.get("user")).iter().take(MAX_MODEL_ITEMS) {
        let Some((p, m)) = sanitize_model_ref(item) else { continue };
        let Some(vis) = item.get("visibility").and_then(Value::as_str).filter(|s| matches!(*s, "show" | "hide")) else {
            continue;
        };
        // Preserve legacy `user[].favorite == true` entries if absent from top-level `favorite`.
        if item.get("favorite").and_then(Value::as_bool) == Some(true) && fav_seen.insert((p, m)) {
            favorite.push(json!({ "providerID": p, "modelID": m }));
        }
        user.push(json!({ "providerID": p, "modelID": m, "visibility": vis }));
    }

    let recent = collect_model_refs(obj, "recent", MAX_MODEL_RECENTS, &mut HashSet::new());
    let variant: Map<String, Value> = obj_entries(obj.get("variant"))
        .take(MAX_MODEL_ITEMS)
        .filter(|(k, _)| k.contains('/') && k.len() <= 384)
        .filter_map(|(k, val)| Some((k.clone(), Value::from(bounded_str(val, 64)?))))
        .collect();
    (!favorite.is_empty() || !recent.is_empty() || !user.is_empty() || !variant.is_empty())
        .then(|| json!({ "user": user, "recent": recent, "favorite": favorite, "variant": variant }).to_string())
}

fn sanitize_review_panel(v: &Value) -> Option<String> {
    scrub_object(v, |obj, out| {
        copy_bool_keys(obj, out, &["sidebarOpened"]);
        if let Some(w) = obj.get("sidebarWidth").and_then(Value::as_f64).filter(|n| n.is_finite()) {
            out.insert("sidebarWidth".into(), json!(w.clamp(200.0, 480.0)));
        }
        copy_enum_str(obj, out, "sidebarSide", &["start", "end"]);
    })
}

fn sanitize_sidebar_inbox(raw: &str) -> Option<String> {
    scrub_json_object(raw, |obj, out| {
        copy_bool_keys(obj, out, &["workingExpanded", "recentExpanded", "archivedExpanded"]);
        copy_enum_str(obj, out, "workingPlacement", &["shelf", "inline"]);
        if let Some(cutoffs) = obj.get("serverCutoffs").and_then(Value::as_object) {
            let clean = clean_server_map(cutoffs, 256, |cv| as_finite_i64(cv).map(Value::from));
            if !clean.is_empty() {
                out.insert("serverCutoffs".into(), Value::Object(clean));
            }
        }
    })
}

fn sanitize_sidebar_organize(raw: &str) -> Option<String> {
    scrub_json_object(raw, |obj, out| {
        copy_bool_keys(obj, out, &["projectsCollapsed"]);
        if let Some(exp) = match obj.get("expanded") {
            Some(Value::Object(em)) => Some(Value::Object(clean_bool_map(em, 1024))),
            Some(Value::Array(arr)) => Some(Value::Array(clean_str_array(arr, 1024))),
            _ => None,
        } {
            out.insert("expanded".into(), exp);
        }
        if let Some(ord) = match obj.get("order") {
            Some(Value::Object(om)) => Some(Value::Object(
                om.iter()
                    .take(256)
                    .filter_map(|(k, ov)| Some((k.clone(), Value::Array(clean_str_array(ov.as_array()?, 1024)))))
                    .collect(),
            )),
            Some(Value::Array(arr)) => Some(Value::Array(clean_str_array(arr, 1024))),
            _ => None,
        } {
            out.insert("order".into(), ord);
        }
    })
}

fn sanitize_sidebar_view(raw: &str) -> Option<String> {
    scrub_json_object(raw, |obj, out| {
        copy_enum_str(obj, out, "grouping", &["none", "project", "server-project", "server"]);
        copy_enum_str(obj, out, "ordering", &["manual", "updated", "created", "attention"]);
        if let Some(show) = obj.get("show").and_then(Value::as_object) {
            let mut clean = Map::new();
            copy_bool_keys(show, &mut clean, &["recent", "subagents", "serverLabels"]);
            if !clean.is_empty() {
                out.insert("show".into(), Value::Object(clean));
            }
        }
        if let Some(col) = obj.get("collapsed").and_then(Value::as_object) {
            out.insert("collapsed".into(), Value::Object(clean_bool_map(col, 1024)));
        }
    })
}

fn sanitize_sidebar_recent(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let pins = clean_scoped_array(v.get("pins"), MAX_PINS);
    (!pins.is_empty()).then(|| single_field_json("pins", Value::Array(pins)))
}

fn sanitize_session_preferences(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let hidden = clean_scoped_array(obj.get("hidden"), MAX_SESSIONS_LIST);
    let muted = clean_scoped_array(obj.get("muted"), MAX_SESSIONS_LIST);
    let until: Map<String, Value> = obj_entries(obj.get("hiddenUntilReply"))
        .take(MAX_SESSIONS_LIST)
        .filter(|(k, _)| k.len() <= 512)
        .filter_map(|(k, uv)| Some((scrub_scoped_pair(k)?, Value::from(as_finite_i64(uv)?))))
        .collect();
    (!hidden.is_empty() || !muted.is_empty() || !until.is_empty())
        .then(|| json!({ "hidden": hidden, "muted": muted, "hiddenUntilReply": until }).to_string())
}

fn scrub_session_ref(val: &Value) -> Option<(String, &str)> {
    Some((val.get("server")?.as_str().and_then(scrub_server_key)?, nonempty_str(val.get("sessionId")?)?))
}

fn sanitize_navigation_pins(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let items: Vec<Value> = arr_slice(obj.get("items"))
        .iter()
        .take(MAX_PINS)
        .filter_map(|item| match item.as_object()?.get("type")?.as_str()? {
            "session" => scrub_session_ref(item).map(|(srv, sid)| json!({ "type": "session", "server": srv, "sessionId": sid })),
            "group" => {
                let (id, name, color) = group_fields(item)?;
                let sessions: Vec<Value> = arr_slice(item.get("sessions"))
                    .iter()
                    .take(MAX_PINS)
                    .filter_map(|s| scrub_session_ref(s).map(|(srv, sid)| json!({ "server": srv, "sessionId": sid })))
                    .collect();
                Some(json!({ "type": "group", "id": id, "name": name, "color": color, "sessions": sessions }))
            }
            _ => None,
        })
        .collect();
    let collapsed = obj.get("collapsed").and_then(Value::as_object).map(|m| clean_bool_map(m, MAX_GROUPS)).unwrap_or_default();
    (!items.is_empty() || !collapsed.is_empty()).then(|| json!({ "items": items, "collapsed": collapsed }).to_string())
}

fn sanitize_navigation_groups(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let groups = clean_group_list(obj.get("groups"), MAX_GROUPS);
    let membership: Map<String, Value> = obj_entries(obj.get("membership"))
        .take(MAX_SESSIONS_LIST)
        .filter_map(|(k, mv)| Some((scrub_scoped_pair(k)?, Value::from(nonempty_str(mv)?))))
        .collect();
    let order = clean_nonempty_str_array(obj.get("order"), usize::MAX, MAX_SESSIONS_LIST);
    (!groups.is_empty() || !membership.is_empty() || !order.is_empty())
        .then(|| json!({ "groups": groups, "membership": membership, "order": order }).to_string())
}

fn sanitize_list_snapshot(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let keys = clean_nonempty_str_array(obj.get("keys"), 1024, MAX_PINS);
    let sessions: Vec<Value> = arr_slice(obj.get("sessions"))
        .iter()
        .take(MAX_PINS)
        .filter_map(|s| {
            Some(json!({ "server": nonempty_str(s.get("server")?)?, "sessionId": nonempty_str(s.get("sessionId")?)? }))
        })
        .collect();
    (!keys.is_empty() || !sessions.is_empty()).then(|| json!({ "keys": keys, "sessions": sessions }).to_string())
}

fn sanitize_recent_view(raw: &str) -> Option<String> {
    scrub_json_object(raw, |obj, out| {
        copy_enum_str(obj, out, "groupBy", &["none", "date", "status", "project", "server"]);
        copy_enum_str(obj, out, "sortBy", &["updated", "created", "name"]);
        copy_enum_str(obj, out, "direction", &["desc", "asc"]);
        copy_bool_keys(obj, out, &["metadata", "emptyGroups"]);
        if let Some(col) = obj.get("collapsed").and_then(Value::as_array) {
            out.insert("collapsed".into(), Value::Array(clean_str_array(col, 512)));
        }
    })
}

fn sanitize_tips_queue(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let i64_or_0 = |k: &str| obj.get(k).and_then(as_finite_i64).unwrap_or(0);
    Some(
        json!({
            "current": obj.get("current").and_then(Value::as_str).unwrap_or(""),
            "shownAt": i64_or_0("shownAt"),
            "dismissed": clean_str_array(arr_slice(obj.get("dismissed")), 64),
            "dismissedAt": i64_or_0("dismissedAt"),
            "firstSeen": i64_or_0("firstSeen"),
        })
        .to_string(),
    )
}

fn sanitize_nullable_timestamp(raw: &str, key: &str, max_ms: i64) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let val = match v.get(key)? {
        Value::Null => Value::Null,
        other => Value::from(as_finite_i64(other).filter(|ms| (0..=max_ms).contains(ms))?),
    };
    Some(single_field_json(key, val))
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
        marks.entry(server_key).or_default().extend(arr.iter().filter_map(nonempty_str).take(MAX_SESSIONS_LIST).map(str::to_owned));
    }
    marks.retain(|_, s| !s.is_empty());
    let map: Map<String, Value> = marks
        .into_iter()
        .map(|(srv, sids)| (srv, Value::Array(sids.into_iter().map(Value::String).collect())))
        .collect();
    Ok((!map.is_empty()).then(|| Value::Object(map).to_string()))
}

fn as_finite_i64(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    let f = v.as_f64()?;
    (f.is_finite() && (i64::MIN as f64..=i64::MAX as f64).contains(&f)).then_some(f.trunc() as i64)
}
