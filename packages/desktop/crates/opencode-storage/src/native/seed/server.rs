//! Validated global `opencode.global.dat` migration: remote HTTP servers (scrubbed), added/used
//! projects & ordering, homepage collapsed servers, model favorites/recents/visibility/variants,
//! sidebar/navigation/inbox state, session preferences, manual unread marks, tips, and dismissals.

mod global_rows;

use std::collections::HashSet;

use serde_json::{Map, Value, json};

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
        .filter_map(|g| group_fields(g).map(|(id, name, color)| json!({ "id": id, "name": name, "color": color })))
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
    username: Option<String>,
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
/// (`same_origin`), and extracts any embedded basic-auth `username`/`password` without logging.
fn parse_clean_http_url(raw: &str) -> Option<CleanHttpUrl> {
    let (trimmed, orig) = parse_trimmed_url(raw, usize::MAX)?;
    if !matches!(orig.scheme(), "http" | "https") || orig.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let orig_origin = orig.origin().ascii_serialization();
    let username = (!orig.username().is_empty()).then(|| percent_decode_userinfo(orig.username())).flatten();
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
    Some(CleanHttpUrl { url: out, same_origin, username, password })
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
            let parsed = parse_clean_http_url(raw_url)?;
            imported_urls.insert(parsed.url.trim_end_matches('/').to_owned());
            let mut clean_http = Map::new();
            clean_http.insert("url".into(), Value::String(parsed.url));
            if parsed.same_origin {
                if let Some(u) = parsed.username {
                    clean_http.insert("username".into(), Value::String(u));
                }
                if let Some(p) = parsed.password {
                    clean_http.insert("password".into(), Value::String(p));
                }
            }
            Some(json!({ "type": "http", "http": Value::Object(clean_http) }))
        }
        Value::Object(em) => {
            if em.get("type").and_then(Value::as_str).is_some_and(|t| t != "http") {
                return None;
            }
            let src = em.get("http").and_then(Value::as_object).unwrap_or(em);
            let parsed = parse_clean_http_url(src.get("url")?.as_str()?)?;
            imported_urls.insert(parsed.url.trim_end_matches('/').to_owned());
            let mut clean_http = Map::new();
            clean_http.insert("url".into(), Value::String(parsed.url));
            copy_nonempty_str(src, &mut clean_http, "username");
            if parsed.same_origin {
                if !clean_http.contains_key("username")
                    && let Some(u) = parsed.username
                {
                    clean_http.insert("username".into(), Value::String(u));
                }
                copy_nonempty_str(src, &mut clean_http, "password");
                if !clean_http.contains_key("password")
                    && let Some(p) = parsed.password
                {
                    clean_http.insert("password".into(), Value::String(p));
                }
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
    for k in ["usedProjectIDs", "closedProjectIDs"] {
        copy_map(k, |v| {
            let mut seen = HashSet::new();
            Some(Value::Array(
                v.as_array()?.iter().filter_map(nonempty_str).filter(|id| seen.insert(*id)).map(Value::from).collect(),
            ))
        });
    }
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
