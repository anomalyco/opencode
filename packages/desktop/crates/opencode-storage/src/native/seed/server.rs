//! Validated global `opencode.global.dat` migration: remote HTTP servers (scrubbed), added/used
//! projects & ordering, homepage collapsed servers, model favorites/recents/visibility/variants,
//! sidebar/navigation/inbox state, session preferences, manual unread marks, tips, and dismissals.

mod global_rows;

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::json;
pub(super) use global_rows::collect_global_rows;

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

pub(super) fn clean_nonempty_str_array(v: Option<&Value>, max_len: usize, limit: usize) -> Vec<Value> {
    clean_str_list(arr_slice(v), limit, |s| (!s.is_empty() && s.len() <= max_len).then_some(s))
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
        .filter_map(|g| group_fields(g).map(|(id, name, color)| json::str_obj(&[("id", id), ("name", name), ("color", color)])))
        .collect()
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

struct CleanHttpUrl {
    url: String,
    same_origin: bool,
    password: Option<String>,
}

/// Single-pass percent-decoder for WHATWG URL userinfo components, rejecting embedded NUL or
/// ASCII control characters (which cannot appear in HTTP Basic Authorization headers).
fn percent_decode_userinfo(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16))
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    (!decoded.is_empty() && !decoded.chars().any(char::is_control)).then_some(decoded)
}

/// Parses and normalizes an `http://` or `https://` server URL using WHATWG `url::Url`
/// (matching Chromium/Electron), rejecting backslashes (which browsers treat as path separators),
/// control/whitespace chars, empty hosts, and stripping userinfo, `?query`, and `#fragment`.
pub(super) fn strip_url_userinfo(raw: &str) -> Option<String> {
    parse_clean_http_url(raw).map(|c| c.url)
}

/// Strips userinfo/`?query`/`#fragment` from `raw`, confirms `clean.origin() == orig.origin()`
/// (`same_origin`), and extracts any embedded password without logging.
fn parse_clean_http_url(raw: &str) -> Option<CleanHttpUrl> {
    let (trimmed, orig) = parse_trimmed_url(raw, usize::MAX)?;
    if !matches!(orig.scheme(), "http" | "https") || orig.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let orig_origin = orig.origin().ascii_serialization();
    let password = orig.password().filter(|p| !p.is_empty()).and_then(percent_decode_userinfo);
    let mut clean = orig;
    clean.set_username("").ok()?;
    clean.set_password(None).ok()?;
    clean.set_query(None);
    clean.set_fragment(None);
    let same_origin = clean.origin().ascii_serialization() == orig_origin;
    let mut out = clean.to_string();
    if clean.path() == "/" && !trimmed.ends_with('/') {
        out.pop();
    }
    Some(CleanHttpUrl { url: out, same_origin, password })
}

/// Sanitizes any server key or scope reference (`"sidecar"`, `"local"`, plugin id, or HTTP(S) URL).
pub(super) fn scrub_server_key(k: &str) -> Option<String> {
    if k.is_empty() || k.contains('\0') {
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

/// Official Desktop (`packages/app/src/runtime/server/api.ts:6-8` & `packages/server/src/auth.ts`)
/// always authenticates as `opencode` (`btoa("opencode:" + password)`) and ignores any saved
/// `username` field on disk; `opencode serve` rejects other usernames with 401. Drop Electron's
/// ignored `username` on migration while preserving `url`, `password`, `displayName`, `label`,
/// and `authToken`.
fn scrub_server_entry(entry: &Value) -> Option<Value> {
    if entry.get("type").and_then(Value::as_str).is_some_and(|t| t != "http") {
        return None;
    }
    let base = entry.get("http").unwrap_or(entry);
    let parsed = parse_clean_http_url(base.as_str().or_else(|| base.get("url")?.as_str())?)?;
    let mut http = json::pair("url", Value::String(parsed.url));
    if parsed.same_origin
        && let Some(password) = base.get("password").and_then(nonempty_str).or(parsed.password.as_deref())
    {
        http["password"] = Value::from(password);
    }
    let mut clean = json::obj(&mut [("type", Value::from("http")), ("http", http)]);
    for field in ["displayName", "label"] {
        if let Some(name) = entry.get(field).and_then(nonempty_str) {
            clean[field] = Value::from(name);
        }
    }
    if let Some(token) = entry.get("authToken").and_then(Value::as_bool) {
        clean["authToken"] = Value::Bool(token);
    }
    Some(clean)
}

/// Preserve first position and metadata. Credentials move as one pair: a password adopted from
/// Desktop authenticates as `opencode` and must not inherit an unrelated Rune `username`.
pub(super) fn union_http(entries: impl IntoIterator<Item = Value>) -> (Vec<Value>, HashSet<String>) {
    let mut out: Vec<Value> = Vec::new();
    let mut positions = HashMap::<String, usize>::new();
    for entry in entries {
        let base = entry.get("http").unwrap_or(&entry);
        let Some(key) = base.as_str().or_else(|| base.get("url")?.as_str()).and_then(strip_url_userinfo)
            .map(|s| s.trim_end_matches('/').to_owned()) else {
            out.push(entry);
            continue;
        };
        if let Some(&i) = positions.get(&key) {
            let Some(other) = scrub_server_entry(&entry) else { continue };
            let first = &mut out[i];
            if !first["http"].is_object() {
                let Some(clean) = scrub_server_entry(first) else { continue };
                *first = clean;
            }
            if first["http"]["password"].as_str().is_none_or(str::is_empty)
                && other["http"]["password"].as_str().is_some_and(|p| !p.is_empty())
            {
                if let Some(marker) = other.get("authToken") { first["authToken"] = marker.clone(); }
                let http = first["http"].as_object_mut().expect("HTTP base is an object");
                http.remove("username");
                http.insert("password".into(), other["http"]["password"].clone());
            }
            for field in ["displayName", "label", "authToken"] {
                if first[field].is_null() && let Some(v) = other.get(field) {
                    first[field] = v.clone();
                }
            }
        } else {
            positions.insert(key, out.len());
            out.push(entry);
        }
    }
    (out, positions.into_keys().collect())
}

pub(super) fn read_server(state: &super::legacy::OfficialState<'_>) -> Result<Option<String>, String> {
    const CAP: usize = 2 * 1024 * 1024;
    if state.exists("opencode.global.dat", "server")? {
        state.get("opencode.global.dat", "server", CAP)
    } else {
        state.get("default.dat", "server.v3", CAP)
    }
}

/// Keep equal-length prefixes of each scope's history until the serialized row fits.
/// Everything else, especially credentials, survives even if it alone exceeds the soft cap.
fn limit_history(mut server: Value, cap: usize, notes: &mut Vec<String>) -> String {
    let raw = server.to_string();
    if raw.len() <= cap {
        return raw;
    }
    let mut costs = Vec::<usize>::new();
    let fields = ["usedProjectIDs", "closedProjectIDs"];
    for field in fields {
        for (_, ids) in obj_entries(server.get(field)) {
            for (i, id) in arr_slice(Some(ids)).iter().enumerate() {
                if i == costs.len() { costs.push(0); }
                costs[i] += id.to_string().len() + usize::from(i != 0);
            }
        }
    }
    let mut bytes = raw.len();
    let mut keep = costs.len();
    while bytes > cap && keep > 0 {
        keep -= 1;
        bytes -= costs[keep];
    }
    for field in fields {
        if let Some(scopes) = server.get_mut(field).and_then(Value::as_object_mut) {
            for ids in scopes.values_mut().filter_map(Value::as_array_mut) {
                ids.truncate(keep);
            }
        }
    }
    notes.push(format!("server row exceeded {cap} B; retained all connections and up to {keep} project IDs per history ({bytes} B)"));
    server.to_string()
}

/// Allow-lists and normalizes Official's `opencode.global.dat / server` JSON for seamless cutover:
/// - Preserves server `list` order, `type`, `displayName`, `label`, `http.url` (normalized),
///   and `http.password` (dropping Electron's ignored `http.username`) so password-protected remote
///   servers stay connected without 401 failures (matching `packages/app/src/runtime/server/api.ts:6-8`).
/// - Retains the boolean pairing marker and strips URL query and fragment.
/// - Validates `usedProjectIDs` (preserving exact project ordering per server scope),
///   `lastProjectID`, `hostnames`, `projects`, and `hidden`.
pub(super) fn scrub_server_json(raw: &str, cap: usize, notes: &mut Vec<String>) -> Option<(String, HashSet<String>)> {
    let root = serde_json::from_str::<Value>(raw).ok()?;
    let obj = root.as_object()?;
    let mut out = Map::new();
    let mut copy_map = |key: &str, f: fn(&Value) -> Option<Value>| {
        if let Some(m) = obj.get(key).and_then(Value::as_object) {
            out.insert(key.into(), Value::Object(clean_server_map(m, usize::MAX, f)));
        }
    };
    copy_map("hidden", |v| v.as_bool().map(Value::Bool));
    for k in ["lastProjectID", "hostnames"] {
        copy_map(k, |v| nonempty_str(v).map(Value::from));
    }
    copy_map("projects", |v| {
        let entries: Vec<Value> = v
            .as_array()?
            .iter()
            .filter_map(|e| nonempty_str(e.get("worktree")?).map(|w| json::str_obj(&[("worktree", w)])))
            .collect();
        (!entries.is_empty()).then_some(Value::Array(entries))
    });

    for field in ["usedProjectIDs", "closedProjectIDs"] {
        if let Some(scopes) = obj.get(field).and_then(Value::as_object) {
            let mut merged = Map::new();
            let mut seen = HashMap::<String, HashSet<&str>>::new();
            for (raw_scope, values) in scopes {
                let (Some(scope), Some(ids)) = (scrub_server_key(raw_scope), values.as_array()) else { continue };
                let known = seen.entry(scope.clone()).or_default();
                let dest = merged.entry(scope).or_insert_with(|| Value::Array(Vec::new()));
                if let Some(dest) = dest.as_array_mut() {
                    dest.extend(ids.iter().filter_map(nonempty_str)
                        .filter(|id| known.insert(*id)).map(Value::from));
                }
            }
            out.insert(field.into(), Value::Object(merged));
        }
    }
    let (list, urls) = union_http(arr_slice(obj.get("list")).iter().filter_map(scrub_server_entry));
    if obj.get("list").is_some_and(Value::is_array) {
        out.insert("list".into(), Value::Array(list));
    }
    Some((limit_history(Value::Object(out), cap, notes), urls))
}

pub(super) struct GlobalCollected {
    pub(super) rows: Vec<(String, String, String)>,
    /// `navigation.list-snapshot` is a window-restore instruction and must only be committed
    /// when `import_windows` is true (never attached to a retained Rune window on retry).
    pub(super) list_snapshot: Option<String>,
    pub(super) raw_review_panel: Option<Value>,
    pub(super) imported_server_urls: HashSet<String>,
}
