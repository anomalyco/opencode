//! Collects the supported global settings and navigation rows within their migration budget.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::{Map, Value};

use super::super::json;
use super::super::legacy::OfficialState;
use super::{
    GlobalCollected, arr_slice, bounded_str, clean_bool_map, clean_group_list, clean_nonempty_str_array,
    clean_server_map, clean_str_list, copy_bool_keys, copy_enum_str, group_fields, nonempty_str,
    obj_entries, read_server, scrub_scoped_pair, scrub_server_json, scrub_server_key,
};

const MAX_GLOBAL_ROW_BYTES: usize = 512 * 1024;
const MAX_MODEL_ITEMS: usize = 2000;
const MAX_MODEL_RECENTS: usize = 20;
const MAX_PINS: usize = 500;
const MAX_SESSIONS_LIST: usize = 2000;
const MAX_GROUPS: usize = 200;
/// Reject wildly future `free-limit.resetAt` values (> 30 days ahead) so corrupted timestamps
/// cannot lock out the composer (`features/session-menu` / `free_limit.rs:141-166`).
const MAX_FREE_LIMIT_AHEAD_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Queries, validates, and collects all approved global `opencode.global.dat` keys using a
/// dedicated byte budget so large global rows can never starve window restore rows.
pub(in super::super) fn collect_global_rows(
    state: &OfficialState<'_>,
    now_ms: i64,
    budget: &mut usize,
    notes: &mut Vec<String>,
) -> Result<GlobalCollected, String> {
    let mut rows = Vec::new();
    let mut imported_server_urls = HashSet::new();
    if let Some(raw) = read_server(state)? {
        if let Some((scrubbed, urls)) = scrub_server_json(&raw, MAX_GLOBAL_ROW_BYTES, notes) {
            imported_server_urls = urls;
            *budget = budget.saturating_sub(scrubbed.len());
            rows.push(("opencode.global.dat".to_owned(), "server".to_owned(), scrubbed));
        } else {
            notes.push("skipped malformed Desktop server record".into());
        }
    } else if state.exists("opencode.global.dat", "server")? || state.exists("default.dat", "server.v3")? {
        notes.push("skipped non-text, invalid UTF-8 or oversized Desktop server record (2 MiB read cap)".into());
    }
    collect_batch(
        state,
        &[("home.servers", sanitize_home_servers), ("model", sanitize_model), ("model.presets", sanitize_model_presets)],
        &mut rows,
        budget,
        notes,
    )?;
    if let Some(providers) = collect_models_providers(state, notes)? {
        push_global_row(&mut rows, budget, notes, "settings-v2.models.providers", providers);
    }

    let mut raw_review_panel = None;
    if let Some(raw) = read_global_row(state, "review-panel-v2", 16 * 1024, notes)?
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(clean) = sanitize_review_panel(&v) {
            push_global_row(&mut rows, budget, notes, "review-panel-v2", clean);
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
        &mut rows,
        budget,
        notes,
    )?;

    if let Some(raw) = read_global_row(state, "free-limit", 4096, notes)?
        && let Some(clean) = sanitize_nullable_timestamp(&raw, "resetAt", now_ms.saturating_add(MAX_FREE_LIMIT_AHEAD_MS))
    {
        push_global_row(&mut rows, budget, notes, "free-limit", clean);
    }

    // `notification.manual-unread`: Electron stores `Persist.serverGlobal` (`{ sessions: [...] }`
    // unprefixed for local and `<scope>\0notification.manual-unread` for remotes). Rune expects
    // `Record<ServerKey, string[]>` with local keyed as `"sidecar"` (`features/session-menu/src/unread.rs`).
    if let Some(unread) = collect_manual_unread(state, notes)? {
        push_global_row(&mut rows, budget, notes, "notification.manual-unread", unread);
    }

    let list_snapshot = read_global_row(state, "navigation.list-snapshot", MAX_GLOBAL_ROW_BYTES, notes)?
        .and_then(|raw| sanitize_list_snapshot(&raw));

    Ok(GlobalCollected { rows, list_snapshot, raw_review_panel, imported_server_urls })
}

fn read_global_row(
    state: &OfficialState<'_>,
    key: &str,
    max_bytes: usize,
    notes: &mut Vec<String>,
) -> Result<Option<String>, String> {
    if let Some(raw) = state.get("opencode.global.dat", key, max_bytes)? {
        return Ok(Some(raw));
    }
    if state.is_oversized("opencode.global.dat", key, max_bytes) {
        notes.push(format!("skipped oversized opencode.global.dat/{key} (> {max_bytes} B)"));
    }
    Ok(None)
}

fn push_global_row(
    rows: &mut Vec<(String, String, String)>,
    budget: &mut usize,
    notes: &mut Vec<String>,
    key: &str,
    val: String,
) {
    if val.len() <= MAX_GLOBAL_ROW_BYTES && val.len() <= *budget {
        *budget -= val.len();
        rows.push(("opencode.global.dat".to_owned(), key.to_owned(), val));
    } else if val.len() > MAX_GLOBAL_ROW_BYTES {
        notes.push(format!("omitted opencode.global.dat/{key} (> {MAX_GLOBAL_ROW_BYTES} B cap)"));
    } else {
        notes.push(format!("omitted opencode.global.dat/{key} (global byte budget reached)"));
    }
}

fn collect_batch(
    state: &OfficialState<'_>,
    items: &[(&str, fn(&str) -> Option<String>)],
    rows: &mut Vec<(String, String, String)>,
    budget: &mut usize,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    for &(key, sanitizer) in items {
        if let Some(raw) = read_global_row(state, key, MAX_GLOBAL_ROW_BYTES, notes)?
            && let Some(clean) = sanitizer(&raw)
        {
            push_global_row(rows, budget, notes, key, clean);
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
        .map(|(p, m)| json::str_obj(&[("providerID", p), ("modelID", m)]))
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
            favorite.push(json::str_obj(&[("providerID", p), ("modelID", m)]));
        }
        user.push(json::str_obj(&[("providerID", p), ("modelID", m), ("visibility", vis)]));
    }

    let recent = collect_model_refs(obj, "recent", MAX_MODEL_RECENTS, &mut HashSet::new());
    let clean_model_map = |field: &str| -> Map<String, Value> {
        obj_entries(obj.get(field))
            .take(MAX_MODEL_ITEMS)
            .filter(|(k, _)| k.contains('/') && k.len() <= 384)
            .filter_map(|(k, val)| Some((k.clone(), Value::from(bounded_str(val, 64)?))))
            .collect()
    };
    let variant = clean_model_map("variant");
    let speed = clean_model_map("speed");
    if favorite.is_empty() && recent.is_empty() && user.is_empty() && variant.is_empty() && speed.is_empty() {
        return None;
    }
    let mut out = json::obj(&mut [
        ("user", Value::Array(user)),
        ("recent", Value::Array(recent)),
        ("favorite", Value::Array(favorite)),
        ("variant", Value::Object(variant)),
    ]);
    if !speed.is_empty() {
        out["speed"] = Value::Object(speed);
    }
    Some(out.to_string())
}

fn sanitize_model_presets(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let mut out = Map::new();
    if let Some(arr) = obj.get("items").and_then(Value::as_array) {
        let items: Vec<Value> = arr
            .iter()
            .take(MAX_MODEL_ITEMS)
            .filter_map(|item| {
                let (p, m) = sanitize_model_ref(item)?;
                let mut rec = Map::new();
                rec.insert("providerID".into(), Value::from(p));
                rec.insert("modelID".into(), Value::from(m));
                if let Some(variant) = item.get("variant").and_then(|x| bounded_str(x, 64)) {
                    rec.insert("variant".into(), Value::from(variant));
                }
                if let Some(speed) = item.get("speed").and_then(|x| bounded_str(x, 64)) {
                    rec.insert("speed".into(), Value::from(speed));
                }
                Some(Value::Object(rec))
            })
            .collect();
        out.insert("items".into(), Value::Array(items));
    }
    if obj.get("speedsNoted").and_then(Value::as_bool) == Some(true) {
        out.insert("speedsNoted".into(), Value::Bool(true));
    }
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn collect_models_providers(state: &OfficialState<'_>, notes: &mut Vec<String>) -> Result<Option<String>, String> {
    let entries = state.list_server_global("settings-v2.models.providers", MAX_GLOBAL_ROW_BYTES, notes)?;
    if entries.is_empty() {
        return Ok(None);
    }
    let mut out = Map::new();
    for (scope, raw) in entries {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else { continue };
        if scope == "local" {
            if let Some(col) = obj.get("collapsed").and_then(Value::as_object) {
                let clean = clean_bool_map(col, 512);
                if !clean.is_empty() {
                    out.insert("collapsed".into(), Value::Object(clean));
                }
            }
            for (k, val) in obj.iter().take(256) {
                if k == "collapsed" {
                    continue;
                }
                let Some(clean_srv) = scrub_server_key(k) else { continue };
                let Some(col) = val.get("collapsed").and_then(Value::as_object) else { continue };
                let clean = clean_bool_map(col, 512);
                if !clean.is_empty() {
                    out.insert(clean_srv, json::pair("collapsed", Value::Object(clean)));
                }
            }
        } else if let Some(clean_srv) = scrub_server_key(&scope)
            && let Some(col) = obj.get("collapsed").and_then(Value::as_object)
        {
            let clean = clean_bool_map(col, 512);
            if !clean.is_empty() {
                out.insert(clean_srv, json::pair("collapsed", Value::Object(clean)));
            }
        }
    }
    Ok((!out.is_empty()).then(|| Value::Object(out).to_string()))
}

fn sanitize_review_panel(v: &Value) -> Option<String> {
    scrub_object(v, |obj, out| {
        copy_bool_keys(obj, out, &["sidebarOpened"]);
        if let Some(w) = obj.get("sidebarWidth").and_then(Value::as_f64).filter(|n| n.is_finite()) {
            out.insert("sidebarWidth".into(), Value::from(w.clamp(200.0, 480.0)));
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
        .then(|| {
            json::obj(&mut [
                ("hidden", Value::Array(hidden)),
                ("muted", Value::Array(muted)),
                ("hiddenUntilReply", Value::Object(until)),
            ])
            .to_string()
        })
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
            "session" => scrub_session_ref(item).map(|(srv, sid)| {
                json::obj(&mut [("type", Value::from("session")), ("server", Value::String(srv)), ("sessionId", Value::from(sid))])
            }),
            "group" => {
                let (id, name, color) = group_fields(item)?;
                let sessions: Vec<Value> = arr_slice(item.get("sessions"))
                    .iter()
                    .take(MAX_PINS)
                    .filter_map(|s| scrub_session_ref(s).map(|(srv, sid)| json::obj(&mut [("server", Value::String(srv)), ("sessionId", Value::from(sid))])))
                    .collect();
                Some(json::obj(&mut [
                    ("type", Value::from("group")),
                    ("id", Value::from(id)),
                    ("name", Value::from(name)),
                    ("color", Value::from(color)),
                    ("sessions", Value::Array(sessions)),
                ]))
            }
            _ => None,
        })
        .collect();
    let collapsed = obj.get("collapsed").and_then(Value::as_object).map(|m| clean_bool_map(m, MAX_GROUPS)).unwrap_or_default();
    (!items.is_empty() || !collapsed.is_empty()).then(|| json::obj(&mut [("items", Value::Array(items)), ("collapsed", Value::Object(collapsed))]).to_string())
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
        .then(|| {
            json::obj(&mut [
                ("groups", Value::Array(groups)),
                ("membership", Value::Object(membership)),
                ("order", Value::Array(order)),
            ])
            .to_string()
        })
}

fn sanitize_list_snapshot(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let obj = v.as_object()?;
    let keys = clean_nonempty_str_array(obj.get("keys"), 1024, MAX_PINS);
    let sessions: Vec<Value> = arr_slice(obj.get("sessions"))
        .iter()
        .take(MAX_PINS)
        .filter_map(|s| {
            Some(json::str_obj(&[("server", nonempty_str(s.get("server")?)?), ("sessionId", nonempty_str(s.get("sessionId")?)?)]))
        })
        .collect();
    (!keys.is_empty() || !sessions.is_empty()).then(|| json::obj(&mut [("keys", Value::Array(keys)), ("sessions", Value::Array(sessions))]).to_string())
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
        json::obj(&mut [
            ("current", Value::from(obj.get("current").and_then(Value::as_str).unwrap_or(""))),
            ("shownAt", Value::from(i64_or_0("shownAt"))),
            ("dismissed", Value::Array(clean_str_array(arr_slice(obj.get("dismissed")), 64))),
            ("dismissedAt", Value::from(i64_or_0("dismissedAt"))),
            ("firstSeen", Value::from(i64_or_0("firstSeen"))),
        ])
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

fn collect_manual_unread(state: &OfficialState<'_>, notes: &mut Vec<String>) -> Result<Option<String>, String> {
    let entries = state.list_server_global("notification.manual-unread", MAX_GLOBAL_ROW_BYTES, notes)?;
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

fn scrub_object(v: &Value, f: impl FnOnce(&Map<String, Value>, &mut Map<String, Value>)) -> Option<String> {
    let mut out = Map::new();
    f(v.as_object()?, &mut out);
    (!out.is_empty()).then(|| Value::Object(out).to_string())
}

fn scrub_json_object(raw: &str, f: impl FnOnce(&Map<String, Value>, &mut Map<String, Value>)) -> Option<String> {
    scrub_object(&serde_json::from_str::<Value>(raw).ok()?, f)
}

fn clean_str_array(arr: &[Value], limit: usize) -> Vec<Value> {
    clean_str_list(arr, limit, Some)
}

fn clean_scoped_array(v: Option<&Value>, limit: usize) -> Vec<Value> {
    clean_str_list(arr_slice(v), limit, |s| if s.len() <= 512 { scrub_scoped_pair(s) } else { None })
}

fn single_field_json(key: &str, val: Value) -> String {
    json::pair(key, val).to_string()
}
