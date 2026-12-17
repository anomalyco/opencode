//! One-time migration of `v2.5.1` web `localStorage` window state (`opencode.window.browser.dat`)
//! into the active server's scoped window namespace (`opencode.window.browser.<hash>.dat`).
//!
//! `v2.5.1` web (`packages/app/src/runtime/persistence/storage.ts:366,496`) stored all tabs in the
//! single `opencode.window.browser.dat` namespace, while `v2.6.0+` isolates tabs per server under
//! `browser.<fnv1a64>` (and `browser.<fnv1a64>.<sub8>` for concurrent sibling tabs). This mirrors
//! the native seed normalization in `opencode-storage/src/native/seed/{panels,server}.rs` (which
//! depends on native-only `url`, `opencode-kit`, and `opencode-servers` crates there) and leaves
//! `opencode.window.browser.dat` untouched for other `?server=` targets or rollback.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use opencode_kit::servers::key::{Route, ServerKey, TabKey, base64_url_encode, normalize_server_url};
use opencode_servers::tabs::Tab;
use serde_json::{Map, Value, json};

use super::store::count_json_array;

const SETTINGS_NS: &str = "opencode.settings";
const GLOBAL_NS: &str = "opencode.global.dat";
const LEGACY_WINDOW_ID: &str = "browser";
const MAX_WINDOW_VALUE_BYTES: usize = 1024 * 1024;
const MAX_SMALL_VALUE_BYTES: usize = 4096;
const MAX_CLOSED_SIDE_TABS: usize = 30;

/// Whether `rows` holds a non-empty `tabs` JSON array.
pub(super) fn rows_have_tabs(rows: &BTreeMap<String, Arc<str>>) -> bool {
    rows.get("tabs").and_then(|raw| count_json_array(raw)).is_some_and(|n| n > 0)
}
fn rows_have_closed(rows: &BTreeMap<String, Arc<str>>) -> bool {
    rows.get("tabs.closed").and_then(|raw| count_json_array(raw)).is_some_and(|n| n > 0)
}
fn bounded_row<'a>(rows: &'a BTreeMap<String, Arc<str>>, key: &str, max_bytes: usize) -> Option<&'a str> {
    rows.get(key).map(Arc::as_ref).filter(|s| s.len() <= max_bytes)
}
fn mark_migrated(marker_key: &str) { crate::storage::set_json(SETTINGS_NS, marker_key, &Value::Bool(true)); }
fn is_empty_json_object(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw).ok().and_then(|v| v.as_object().map(Map::is_empty)).unwrap_or(false)
}
fn is_empty_side(raw: &str) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else { return false };
    if map.is_empty() { return true; }
    let only_known = map.keys().all(|k| matches!(k.as_str(), "sessions" | "sharedOpen" | "sharedWidth"));
    let has_shared = map.get("sharedOpen").is_some_and(|v| !v.is_null()) || map.get("sharedWidth").is_some_and(|v| !v.is_null());
    let has_sessions = map.get("sessions").and_then(Value::as_object).is_some_and(|s| !s.is_empty());
    only_known && !has_shared && !has_sessions
}
fn recent_has_data(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" { return false; }
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) else { return true };
    if map.is_empty() { return false; }
    !map.iter().all(|(k, v)| match k.as_str() {
        "key" => v.is_null() || v.as_str().is_some_and(str::is_empty),
        "target" => v.is_null() || v.as_object().is_some_and(Map::is_empty),
        _ => false,
    })
}
fn has_non_home_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" { return false; }
    serde_json::from_str::<String>(trimmed).map_or(true, |s| !matches!(s.trim(), "" | "/"))
}
fn valid_session_id(id: &str) -> bool { !id.is_empty() && !id.contains(['/', '?']) }

/// Whether `rows` holds non-empty `tabs.closed`, `tabs.info`, `side`, `tabs.recent`, or a
/// non-Home `lastActiveUrl` that should not be discarded or overwritten by a sibling fallback.
pub(super) fn rows_have_protected_data(rows: &BTreeMap<String, Arc<str>>) -> bool {
    rows_have_closed(rows)
        || rows.get("tabs.info").is_some_and(|r| !is_empty_json_object(r))
        || rows.get("side").is_some_and(|r| !is_empty_side(r))
        || rows.get("tabs.recent").is_some_and(|r| recent_has_data(r))
        || rows.get("lastActiveUrl").is_some_and(|r| has_non_home_url(r))
}

/// Copies rows from `src` into `dst_id`, skipping keys that already carry non-empty data in
/// `existing` so existing `tabs.closed`, `tabs.info`, `side`, `tabs.recent`, and other rows
/// are preserved.
pub(super) fn copy_missing_window_rows(dst_id: &str, existing: &BTreeMap<String, Arc<str>>, src: BTreeMap<String, Arc<str>>) {
    if src.is_empty() { return; }
    let dst_ns = opencode_storage::window_namespace(dst_id);
    for (k, v) in src {
        let keep_existing = match k.as_str() {
            "tabs" => rows_have_tabs(existing),
            "tabs.closed" => rows_have_closed(existing),
            "tabs.info" => existing.get("tabs.info").is_some_and(|r| !is_empty_json_object(r)),
            "side" => existing.get("side").is_some_and(|r| !is_empty_side(r)),
            "tabs.recent" => existing.get("tabs.recent").is_some_and(|r| recent_has_data(r)),
            "lastActiveUrl" => existing.get("lastActiveUrl").is_some_and(|r| has_non_home_url(r)),
            _ => existing.contains_key(&k),
        };
        if !keep_existing {
            crate::storage::set(&dst_ns, &k, v.to_string());
        }
    }
}

/// Copies and normalizes `opencode.window.browser.dat` into `opencode.window.<base_id>.dat` at
/// most once per server hash. Returns `true` when open or closed tabs were written into `base_id`.
pub(super) fn maybe_migrate_legacy_browser_window(base_id: &str, canonical_server: &str, hash: u64) -> bool {
    if crate::storage::in_memory() {
        return false;
    }
    let marker_key = format!("browserLegacyMigrated.{hash:016x}");
    if crate::storage::text_fresh(SETTINGS_NS, &marker_key)
        .is_some_and(|v| !matches!(v.trim(), "" | "false" | "null"))
    {
        return false;
    }
    let base_rows = crate::storage::window_rows(base_id);
    if rows_have_tabs(&base_rows) {
        mark_migrated(&marker_key);
        return false;
    }
    let legacy_rows = crate::storage::window_rows(LEGACY_WINDOW_ID);
    if !rows_have_tabs(&legacy_rows) && !rows_have_closed(&legacy_rows) {
        mark_migrated(&marker_key);
        return false;
    }

    let canonical_key = endpoint_match_key(canonical_server);
    let canonical_ref = canonical_key.as_deref();
    let mut surviving_tabs: Vec<Tab> = Vec::new();
    let mut key_renames: HashMap<String, String> = HashMap::new();
    let mut dropped_tab_keys: HashSet<String> = HashSet::new();
    let mut orig_servers: HashMap<String, String> = HashMap::new();

    let final_tabs_raw = bounded_row(&legacy_rows, "tabs", MAX_WINDOW_VALUE_BYTES).and_then(|raw| {
        let Value::Array(arr) = serde_json::from_str::<Value>(raw).ok()? else { return None };
        if arr.is_empty() { return None; }
        let mut kept = Vec::with_capacity(arr.len());
        let mut mutated_any = false;
        for mut raw_tab in arr {
            let orig_srv = raw_tab.get("server").and_then(Value::as_str).map(str::to_owned);
            let orig_tk = Tab::from_json(&raw_tab).map(|t| t.key().encode());
            let Some((mutated, rename)) = normalize_tab_entry(&mut raw_tab, canonical_ref) else {
                mutated_any = true;
                if let Some(tk) = orig_tk {
                    dropped_tab_keys.insert(tk);
                }
                continue;
            };
            mutated_any |= mutated;
            if let Some((old_tk, new_tk)) = rename {
                key_renames.insert(old_tk, new_tk);
            }
            if let Some(tab) = Tab::from_json(&raw_tab) {
                if let Some(orig) = orig_srv
                    && orig != tab.server().as_str()
                {
                    orig_servers.insert(tab.key().encode(), orig);
                }
                surviving_tabs.push(tab);
            }
            kept.push(raw_tab);
        }
        if kept.is_empty() {
            return None;
        }
        Some(if mutated_any { Value::Array(kept).to_string() } else { raw.to_owned() })
    });

    let final_closed_raw = bounded_row(&legacy_rows, "tabs.closed", MAX_WINDOW_VALUE_BYTES).and_then(|raw| {
        let Value::Array(closed) = serde_json::from_str::<Value>(raw).ok()? else { return None };
        if closed.is_empty() { return None; }
        let mut kept = Vec::with_capacity(closed.len());
        let mut mutated_any = false;
        for mut entry in closed {
            let orig_tk = entry.get("tab").or(Some(&entry)).and_then(Tab::from_json).map(|t| t.key().encode());
            let res = if entry.get("tab").is_some() {
                entry.get_mut("tab").map_or(Some((false, None)), |tab| normalize_tab_entry(tab, canonical_ref))
            } else {
                normalize_tab_entry(&mut entry, canonical_ref)
            };
            let Some((mutated, rename)) = res else {
                mutated_any = true;
                if let Some(tk) = orig_tk {
                    dropped_tab_keys.insert(tk);
                }
                continue;
            };
            mutated_any |= mutated;
            if let Some((old_tk, new_tk)) = rename {
                key_renames.entry(old_tk).or_insert(new_tk);
            }
            kept.push(entry);
        }
        if kept.is_empty() {
            return None;
        }
        Some(if mutated_any { Value::Array(kept).to_string() } else { raw.to_owned() })
    });

    let remapped_info = bounded_row(&legacy_rows, "tabs.info", MAX_WINDOW_VALUE_BYTES)
        .and_then(|raw| remap_tab_key_object(raw, &key_renames, &dropped_tab_keys, canonical_ref));
    let remapped_recent = bounded_row(&legacy_rows, "tabs.recent", MAX_WINDOW_VALUE_BYTES)
        .and_then(|raw| remap_tabs_recent(raw, &key_renames, &dropped_tab_keys, canonical_ref, &surviving_tabs));
    let resolved_url = resolve_last_active_url(
        bounded_row(&legacy_rows, "lastActiveUrl", MAX_SMALL_VALUE_BYTES),
        remapped_recent.as_deref(),
        &surviving_tabs,
        &key_renames,
        canonical_ref,
    );

    let dst_ns = opencode_storage::window_namespace(base_id);
    let mut wrote_any = false;
    if let Some(tabs) = final_tabs_raw {
        crate::storage::set(&dst_ns, "tabs", tabs);
        wrote_any = true;
    }
    if let Some(closed) = final_closed_raw
        && !rows_have_closed(&base_rows)
    {
        crate::storage::set(&dst_ns, "tabs.closed", closed);
        wrote_any = true;
    }
    if !wrote_any {
        mark_migrated(&marker_key);
        return false;
    }

    if let Some(recent) = remapped_recent
        && !base_rows.get("tabs.recent").is_some_and(|r| recent_has_data(r))
    {
        crate::storage::set(&dst_ns, "tabs.recent", recent);
    }
    if let Some(url_json) = resolved_url
        && !base_rows.get("lastActiveUrl").is_some_and(|r| has_non_home_url(r))
    {
        crate::storage::set(&dst_ns, "lastActiveUrl", url_json);
    }
    let tabs_info_map = remapped_info
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned());
    if let Some(info) = remapped_info
        && base_rows.get("tabs.info").is_none_or(|r| is_empty_json_object(r))
    {
        crate::storage::set(&dst_ns, "tabs.info", info);
    }
    if base_rows.get("side").is_none_or(|r| is_empty_side(r)) {
        let panes_val = bounded_row(&legacy_rows, "tabs.panes", MAX_WINDOW_VALUE_BYTES)
            .and_then(|raw| remap_tab_key_object(raw, &key_renames, &dropped_tab_keys, canonical_ref))
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let shared_val = bounded_row(&legacy_rows, "tabs.panes.shared", MAX_SMALL_VALUE_BYTES)
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        let raw_layout = crate::storage::text(GLOBAL_NS, "layout")
            .filter(|raw| raw.len() <= MAX_WINDOW_VALUE_BYTES)
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        if let Some(side_json) = build_window_side_json(
            &surviving_tabs,
            tabs_info_map.as_ref(),
            panes_val.as_ref(),
            shared_val.as_ref(),
            raw_layout.as_ref(),
            &orig_servers,
        ) {
            crate::storage::set(&dst_ns, "side", side_json);
        } else if let Some(raw_side) = bounded_row(&legacy_rows, "side", MAX_WINDOW_VALUE_BYTES)
            && serde_json::from_str::<Value>(raw_side).ok().is_some_and(|v| v.is_object())
        {
            crate::storage::set(&dst_ns, "side", raw_side.to_owned());
        }
    }
    for key in ["navigation.tabs", "navigation.sessions"] {
        if !base_rows.contains_key(key)
            && let Some(raw) = bounded_row(&legacy_rows, key, MAX_WINDOW_VALUE_BYTES)
            && serde_json::from_str::<Value>(raw).is_ok()
        {
            crate::storage::set(&dst_ns, key, raw.to_owned());
        }
    }

    mark_migrated(&marker_key);
    true
}

fn scrub_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let mut parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    parsed.set_username("").ok()?;
    parsed.set_password(None).ok()?;
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.to_string().trim_end_matches('/').to_owned())
}

fn scrub_server_key(key: &str) -> Option<String> {
    if key.is_empty() || key.contains('\0') {
        return None;
    }
    if key.contains("://") { scrub_http_url(key) } else { Some(key.to_owned()) }
}

/// Canonical `scheme://host[:port][/path]` comparison key ignoring default `:80`/`:443` ports,
/// trailing slashes, ASCII host case, embedded userinfo, and `localhost` vs `127.0.0.1`.
fn endpoint_match_key(raw: &str) -> Option<String> {
    let normalized = normalize_server_url(raw)?;
    let clean = scrub_http_url(&normalized)?;
    let parsed = url::Url::parse(&clean).ok()?;
    let raw_host = parsed.host_str()?;
    let host = if raw_host.eq_ignore_ascii_case("localhost") { "127.0.0.1" } else { raw_host };
    let path = parsed.path().trim_end_matches('/');
    match parsed.port() {
        Some(port) => Some(format!("{}://{host}:{port}{path}", parsed.scheme())),
        None => Some(format!("{}://{host}{path}", parsed.scheme())),
    }
}

fn rewrite_server(raw: &str, canonical_key: Option<&str>) -> Option<String> {
    let clean = scrub_server_key(raw)?;
    if clean.contains("://")
        && let Some(target) = canonical_key
        && endpoint_match_key(&clean).as_deref() == Some(target)
    {
        return Some(ServerKey::SIDECAR.to_owned());
    }
    Some(clean)
}

/// Returns `None` when the entry carries a malformed server string that fails sanitization.
fn normalize_tab_entry(raw_tab: &mut Value, canonical_key: Option<&str>) -> Option<(bool, Option<(String, String)>)> {
    let Some(obj) = raw_tab.as_object_mut() else {
        return Some((false, None));
    };
    let mut mutated = false;
    let mut rename: Option<(String, String)> = None;
    if let Some(old_srv) = obj.get("server").and_then(Value::as_str).map(str::to_owned) {
        let new_srv = rewrite_server(&old_srv, canonical_key)?;
        if new_srv != old_srv {
            let old_tk = Tab::from_json(&Value::Object(obj.clone())).map(|t| t.key().encode());
            obj.insert("server".into(), Value::String(new_srv));
            let new_tk = Tab::from_json(&Value::Object(obj.clone())).map(|t| t.key().encode());
            mutated = true;
            if let Some((a, b)) = old_tk.zip(new_tk).filter(|(a, b)| a != b) {
                rename = Some((a, b));
            }
        }
    }
    if obj.get("type").and_then(Value::as_str) == Some("draft")
        && let Some(old_id) = obj.get("draftID").and_then(Value::as_str).map(str::to_owned)
        && !old_id.is_empty()
        && !old_id.starts_with("draft_")
    {
        let new_id = format!("draft_{old_id}");
        obj.insert("draftID".into(), Value::String(new_id.clone()));
        mutated = true;
        rename = Some((format!("draft:{old_id}"), format!("draft:{new_id}")));
    }
    Some((mutated, rename))
}

enum RemappedKey { Unchanged, Renamed(String), Reject }

fn remap_tab_key(raw: &str, renames: &HashMap<String, String>, dropped: &HashSet<String>, canonical_key: Option<&str>) -> RemappedKey {
    if dropped.contains(raw) { return RemappedKey::Reject; }
    if let Some(renamed) = renames.get(raw) { return RemappedKey::Renamed(renamed.clone()); }
    if let Some(TabKey::Session { server, session_id }) = TabKey::parse(raw) {
        let Some(new_srv) = rewrite_server(server.as_str(), canonical_key) else { return RemappedKey::Reject };
        return if new_srv != server.as_str() {
            RemappedKey::Renamed(TabKey::session(ServerKey::new(new_srv), session_id).encode())
        } else {
            RemappedKey::Unchanged
        };
    }
    if raw.contains("://") { return RemappedKey::Reject; }
    RemappedKey::Unchanged
}

fn remap_tab_key_object(raw: &str, renames: &HashMap<String, String>, dropped: &HashSet<String>, canonical_key: Option<&str>) -> Option<String> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else { return None };
    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        match remap_tab_key(&k, renames, dropped, canonical_key) {
            RemappedKey::Unchanged => { out.entry(k).or_insert(v); }
            RemappedKey::Renamed(nk) => { out.entry(nk).or_insert(v); }
            RemappedKey::Reject => {}
        }
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn remap_tabs_recent(
    raw: &str,
    renames: &HashMap<String, String>,
    dropped: &HashSet<String>,
    canonical_key: Option<&str>,
    surviving_tabs: &[Tab],
) -> Option<String> {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(raw) else {
        return None;
    };
    let mut changed = false;
    if let Some(key_str) = map.get("key").and_then(Value::as_str).map(str::to_owned) {
        match remap_tab_key(&key_str, renames, dropped, canonical_key) {
            RemappedKey::Unchanged => {}
            RemappedKey::Renamed(nk) => {
                map.insert("key".into(), Value::String(nk));
                changed = true;
            }
            RemappedKey::Reject => {
                map.remove("key");
                map.remove("routeSessionId");
                changed = true;
            }
        }
    }
    if let Some(rk) = map.get("key").and_then(Value::as_str).and_then(TabKey::parse)
        && let Some(Tab::Session(sess)) = surviving_tabs.iter().find(|t| t.key() == rk)
        && let Some(child) = sess.route_session_id.as_deref()
        && map
            .get("routeSessionId")
            .and_then(Value::as_str)
            .is_none_or(|id| !valid_session_id(id) || id == sess.session_id)
    {
        map.insert("routeSessionId".into(), Value::String(child.to_owned()));
        changed = true;
    }
    let target_srv = map
        .get("target")
        .and_then(Value::as_object)
        .and_then(|t| t.get("server"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(srv) = target_srv {
        match rewrite_server(&srv, canonical_key) {
            Some(clean) if clean != srv => {
                if let Some(target) = map.get_mut("target").and_then(Value::as_object_mut) {
                    target.insert("server".into(), Value::String(clean));
                    changed = true;
                }
            }
            Some(_) => {}
            None => {
                map.remove("target");
                changed = true;
            }
        }
    }
    let has_key = map.get("key").is_some_and(|v| !v.is_null());
    let has_target = map.get("target").is_some_and(|v| !v.is_null());
    if !has_key && !has_target {
        return None;
    }
    Some(if changed { Value::Object(map).to_string() } else { raw.to_owned() })
}

fn resolve_last_active_url(
    stored_url_json: Option<&str>,
    tabs_recent_json: Option<&str>,
    surviving_tabs: &[Tab],
    renames: &HashMap<String, String>,
    canonical_key: Option<&str>,
) -> Option<String> {
    if let Some(raw_json) = stored_url_json
        && let Ok(Value::String(raw)) = serde_json::from_str::<Value>(raw_json)
        && let Some(href) = normalize_route(&raw, surviving_tabs, renames, canonical_key)
    {
        return Some(json!(href).to_string());
    }
    let recent_val = serde_json::from_str::<Value>(tabs_recent_json?).ok()?;
    let recent_key = recent_val.get("key")?.as_str().and_then(TabKey::parse)?;
    let tab = surviving_tabs.iter().find(|t| t.key() == recent_key)?;
    let href = match tab {
        Tab::Session(sess) => {
            let routed = recent_val
                .get("routeSessionId")
                .and_then(Value::as_str)
                .filter(|id| valid_session_id(id) && *id != sess.session_id)
                .or(sess.route_session_id.as_deref());
            let session_id = routed.unwrap_or(&sess.session_id).to_owned();
            Route::Session { server: sess.server.clone(), session_id }.href()
        }
        Tab::Draft(draft) => Route::Draft(draft.draft_id.clone()).href(),
    };
    Some(json!(href).to_string())
}

fn normalize_route(
    raw: &str,
    surviving_tabs: &[Tab],
    renames: &HashMap<String, String>,
    canonical_key: Option<&str>,
) -> Option<String> {
    let trimmed = raw.trim();
    let without_hash = trimmed.split('#').next().unwrap_or(trimmed);
    match Route::parse(without_hash)? {
        Route::Home => Some(Route::Home.href()),
        Route::Settings(Some(tab)) => Some(Route::Settings(Some(tab)).href()),
        Route::Settings(None) => None,
        Route::Draft(id) => {
            let target = renames
                .get(&format!("draft:{id}"))
                .and_then(|tk| tk.strip_prefix("draft:"))
                .unwrap_or(id.as_str());
            surviving_tabs
                .iter()
                .any(|t| matches!(t, Tab::Draft(d) if d.draft_id == target))
                .then(|| Route::Draft(target.to_owned()).href())
        }
        Route::Session { server, session_id } => {
            let server_key = ServerKey::new(rewrite_server(server.as_str(), canonical_key)?);
            surviving_tabs
                .iter()
                .any(|t| {
                    matches!(
                        t,
                        Tab::Session(s)
                            if s.server == server_key
                                && (s.session_id == session_id
                                    || s.route_session_id.as_deref() == Some(session_id.as_str()))
                    )
                })
                .then(|| Route::Session { server: server_key, session_id }.href())
        }
    }
}

fn nonempty_str(v: &Value) -> Option<&str> { v.as_str().filter(|s| !s.is_empty()) }
fn arr_slice(v: Option<&Value>) -> &[Value] { v.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() }
fn obj_entries(v: Option<&Value>) -> impl Iterator<Item = (&String, &Value)> { v.and_then(Value::as_object).into_iter().flatten() }
fn session_state_key(scope: &str, dir: &str, session_id: &str) -> String {
    format!("{scope}\0{}/{session_id}", base64_url_encode(dir.as_bytes()))
}

fn lookup_layout_entry<'a>(
    map: Option<&'a Map<String, Value>>,
    server: &ServerKey,
    orig_server: Option<&str>,
    dir: Option<&str>,
    session_id: &str,
) -> Option<&'a Map<String, Value>> {
    let entries = map?;
    let dir = dir?;
    entries
        .get(&session_state_key(server.scope().as_str(), dir, session_id))
        .or_else(|| {
            let orig = orig_server?;
            entries.get(&session_state_key(ServerKey::new(orig).scope().as_str(), dir, session_id))
        })
        .and_then(Value::as_object)
}

fn convert_panel_key(raw: &str) -> Option<String> {
    if raw == "review:changes" {
        return Some(raw.to_owned());
    }
    if let Some(pty) = raw.strip_prefix("terminal:") {
        return (!pty.is_empty() && pty.len() <= 256).then(|| raw.to_owned());
    }
    if let Some(encoded) = raw.strip_prefix("file://") {
        let decoded = decode_file_panel_path(encoded)?;
        return Some(format!("file://{decoded}"));
    }
    None
}

fn decode_file_panel_path(encoded: &str) -> Option<String> {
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
    let db = decoded.as_bytes();
    if db.len() >= 3 && db[0] == b'/' && db[1].is_ascii_alphabetic() && db[2] == b':' {
        Some(decoded[1..].to_owned())
    } else {
        Some(decoded)
    }
}

fn build_window_side_json(
    tabs: &[Tab],
    tabs_info: Option<&Map<String, Value>>,
    tabs_panes: Option<&Value>,
    tabs_panes_shared: Option<&Value>,
    raw_layout: Option<&Value>,
    orig_servers: &HashMap<String, String>,
) -> Option<String> {
    let panes_map = tabs_panes.and_then(Value::as_object);
    let shared_open = tabs_panes_shared.and_then(|v| v.get("opened")?.as_bool());
    let st_map = raw_layout.and_then(|l| l.get("sessionTabs")?.as_object());
    let sv_map = raw_layout.and_then(|l| l.get("sessionView")?.as_object());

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
        let orig = orig_servers.get(&encoded_tk).map(String::as_str);
        let st_obj = lookup_layout_entry(st_map, &sess.server, orig, dir, &sess.session_id);
        let sv_obj = lookup_layout_entry(sv_map, &sess.server, orig, dir, &sess.session_id);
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
                Some((conv.clone(), json!(p)))
            })
            .collect();

        let selected_out: Map<String, Value> = obj_entries(st_obj.and_then(|o| o.get("selected")))
            .filter(|(pane_name, _)| matches!(pane_name.as_str(), "side" | "split" | "bottom"))
            .filter_map(|(pane_name, raw_k)| Some((pane_name.clone(), json!(key_map.get(raw_k.as_str()?)?))))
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
                Some(json!({
                    "key": conv_k,
                    "title": title,
                    "iconName": cm.get("icon").and_then(Value::as_str),
                    "file": cm.get("file").and_then(Value::as_str),
                    "detail": cm.get("detail").and_then(Value::as_str),
                    "data": Value::Null,
                    "closedMs": closed_ms,
                }))
            })
            .collect();

        let open_flag = pane_obj.and_then(|o| o.get("review")?.as_bool()).unwrap_or(false);
        let has_side_tab = all.iter().any(|k| panes_out.get(k).and_then(Value::as_str) != Some("bottom"));
        let open = open_flag && (has_side_tab || arr_slice(st_obj.and_then(|o| o.get("all"))).is_empty());
        let bottom_open = pane_obj.and_then(|o| o.get("bottom")?.as_bool()).unwrap_or(true);
        let finite = |k: &str| pane_obj.and_then(|o| o.get(k)?.as_f64()).filter(|n| n.is_finite() && *n > 0.0);
        let session_width = finite("sessionWidth");
        let split_ratio = finite("splitRatio");
        let bottom_height = finite("bottomHeight");

        if !open && bottom_open && all.is_empty() && closed_out.is_empty()
            && session_width.is_none() && split_ratio.is_none() && bottom_height.is_none()
        {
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
        out.insert("sharedOpen".into(), Value::Bool(so));
    }
    out.insert("sessions".into(), Value::Object(sessions));
    Some(Value::Object(out).to_string())
}
