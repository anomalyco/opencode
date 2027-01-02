//! Before sections, the Sessions sidebar had manual groups (`navigation.groups` in the global
//! store: the groups in order, each session's group by `"<server>\0<session id>"`, and the
//! sessions' order), and side tabs had window-scoped manual tab groups (`tabs.groups`:
//! `manualGroups`, `manualAssignments` keyed by encoded `TabKey`, and `collapsed` keyed by
//! `"manual:<id>"`). The first time sections load, each group becomes a section of the same name,
//! or adds its members to the section already called that. Both old values stay, marked
//! `converted`, so an older build still finds its groups.

use opencode_kit::servers::{ServerKey, TabKey};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};

use super::{Doc, GLOBAL, Section, Tab};

const KEY: &str = "navigation.groups";
const TAB_GROUPS_KEY: &str = "tabs.groups";

/// Puts the old groups' sessions into `doc`, unless they were already. The old value, to `mark`
/// once `doc` is saved, when they weren't.
pub(super) fn convert(doc: &mut Doc) -> Option<Value> {
    let old = crate::storage::json(GLOBAL, KEY).filter(|v| v.is_object() && v["converted"].as_bool() != Some(true))?;
    let membership = old["membership"].as_object()?;
    // The sessions in the list's order, then any it didn't record.
    let mut keys: Vec<&str> = old["order"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|k| membership.contains_key(*k)).collect();
    let mut rest: Vec<&str> = membership.keys().map(String::as_str).filter(|k| !keys.contains(k)).collect();
    rest.sort_unstable();
    keys.extend(rest);
    for group in old["groups"].as_array().into_iter().flatten() {
        let (Some(gid), Some(name)) = (group["id"].as_str(), group["name"].as_str()) else { continue };
        let members: Vec<String> = keys
            .iter()
            .filter(|k| membership[**k].as_str() == Some(gid))
            .filter_map(|k| k.split_once('\0').map(|(server, id)| crate::tabs::session_uid(&ServerKey::new(server), id)))
            .filter(|uid| doc.section_of(uid).is_none())
            .collect();
        if members.is_empty() {
            continue;
        }
        match doc.sections.iter_mut().find(|s| s.name.trim().eq_ignore_ascii_case(name.trim())) {
            Some(sec) => sec.members.extend(members),
            None => doc.sections.push(Section { id: crate::windows::store::new_id(), name: name.to_owned(), collapsed: false, members, ..Section::default() }),
        }
    }
    Some(old)
}

/// Marks the old groups converted.
pub(super) fn mark(mut old: Value) {
    old["converted"] = json!(true);
    crate::storage::set_json(GLOBAL, KEY, &old);
}

/// Merges a window's legacy `tabs.groups` manual groups into `doc`, unless already converted.
/// Returns the original JSON object (to `mark_tab_groups`) and whether any section or member was
/// added to `doc`.
pub(super) fn convert_tab_groups(doc: &mut Doc, ns: &str, tabs: &[Tab]) -> Option<(Value, bool)> {
    if crate::storage::seed_deferred() {
        return None;
    }
    let old = crate::storage::json(ns, TAB_GROUPS_KEY)
        .filter(|v| v.is_object() && v["converted"].as_bool() != Some(true))?;
    let manual_groups = old["manualGroups"].as_array()?;
    let assignments = old["manualAssignments"].as_object()?;
    let valid_gids: FxHashSet<&str> = manual_groups
        .iter()
        .filter_map(|g| {
            let gid = g["id"].as_str().filter(|s| !s.is_empty())?;
            g["name"].as_str()?;
            Some(gid)
        })
        .collect();
    let tab_rank: FxHashMap<&str, usize> = tabs
        .iter()
        .enumerate()
        .map(|(i, t)| (t.uid_str(), i))
        .collect();
    let rank_of = |uid: &str| tab_rank.get(uid).copied().unwrap_or(usize::MAX);

    let mut pairs: Vec<(usize, &str, String, &str)> = assignments
        .iter()
        .filter_map(|(raw_key, raw_gid)| {
            let gid = raw_gid.as_str().filter(|s| valid_gids.contains(*s))?;
            let uid = resolve_tab_key(raw_key, tabs)?;
            let rank = rank_of(&uid);
            Some((rank, raw_key.as_str(), uid, gid))
        })
        .collect();
    pairs.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));

    let mut seen_uids: FxHashSet<String> = FxHashSet::default();
    let mut by_group: FxHashMap<&str, Vec<String>> = FxHashMap::default();
    for (_, _, uid, gid) in pairs {
        if doc.section_of(&uid).is_none() && seen_uids.insert(uid.clone()) {
            by_group.entry(gid).or_default().push(uid);
        }
    }

    let mut seen_gids: FxHashSet<&str> = FxHashSet::default();
    let mut pending: Vec<(usize, usize, &str, bool, Vec<String>)> = Vec::new();
    let collapsed_map = old["collapsed"].as_object();
    for (idx, group) in manual_groups.iter().enumerate() {
        let Some(gid) = group["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(name) = group["name"].as_str() else {
            continue;
        };
        if !seen_gids.insert(gid) {
            continue;
        }
        let Some(members) = by_group.remove(gid).filter(|m| !m.is_empty()) else {
            continue;
        };
        let first_rank = members.first().map_or(usize::MAX, |u| rank_of(u));
        let collapsed = collapsed_map
            .and_then(|c| c.get(format!("manual:{gid}").as_str()))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        pending.push((first_rank, idx, name, collapsed, members));
    }
    pending.sort_unstable_by_key(|g| (g.0, g.1));

    let mut added = false;
    for (_, _, name, collapsed, members) in pending {
        let trimmed = name.trim();
        if !trimmed.is_empty()
            && let Some(sec) = doc
                .sections
                .iter_mut()
                .find(|s| s.name.trim().eq_ignore_ascii_case(trimmed))
        {
            sec.members.extend(members);
        } else {
            let section_name = if trimmed.is_empty() {
                doc.unique_name(opencode_i18n::t!("rune.sections.new"), "")
            } else {
                name.to_owned()
            };
            doc.sections.push(Section {
                id: crate::windows::store::new_id(),
                name: section_name,
                collapsed,
                members,
                ..Section::default()
            });
        }
        added = true;
    }
    Some((old, added))
}

/// Marks a window's legacy `tabs.groups` row converted without dropping its original payload.
pub(super) fn mark_tab_groups(ns: &str, mut old: Value) {
    old["converted"] = json!(true);
    crate::storage::set_json(ns, TAB_GROUPS_KEY, &old);
}

fn resolve_tab_key(raw: &str, tabs: &[Tab]) -> Option<String> {
    match TabKey::parse(raw)? {
        TabKey::Session { server, session_id } if !session_id.is_empty() => Some(
            crate::tabs::session_uid(&canonical_server(&server), &session_id),
        ),
        TabKey::Draft(id) if !id.is_empty() => tabs
            .iter()
            .find(|t| {
                t.is_draft()
                    && (t.id == id
                        || (!id.starts_with("draft_")
                            && t.id.strip_prefix("draft_") == Some(id.as_str())))
            })
            .map(Tab::uid),
        _ => None,
    }
}

/// Matches the v2.5.1 seed's `scrub_server_key` for `tabs.groups` rows seeded without key remapping.
fn canonical_server(server: &ServerKey) -> ServerKey {
    let raw = server.as_str();
    if !raw.contains("://") {
        return server.clone();
    }
    let Ok(mut parsed) = url::Url::parse(raw.trim()) else {
        return server.clone();
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return server.clone();
    }
    if parsed.set_username("").is_err() || parsed.set_password(None).is_err() {
        return server.clone();
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    let clean = parsed.as_str().trim_end_matches('/');
    if clean == raw {
        server.clone()
    } else {
        ServerKey::new(clean)
    }
}
