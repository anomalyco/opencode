//! Retry merge of shared rows inside the seed transaction. Rune's ordering and existing
//! values are authoritative; fill the missing pieces from the validated Desktop row.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::json;
use super::server::{scrub_server_key, union_http};

fn fill_objects(rune: &mut Value, desktop: Value) {
    if let (Value::Object(to), Value::Object(from)) = (rune, desktop) {
        for (k, v) in from {
            if let Some(existing) = to.get_mut(&k) {
                fill_objects(existing, v);
            } else {
                to.insert(k, v);
            }
        }
    }
}

/// Merge by ID and, for SSH/WSL, by the destination even when the IDs differ.
fn union_servers(rune: &mut Value, desktop: Value, destination: &str) {
    let (Value::Array(to), Value::Array(from)) = (rune, desktop) else { return };
    let mut ids = HashSet::new();
    let mut targets = HashSet::new();
    to.extend(from);
    to.retain(|entry| {
        let id = entry["id"].as_str();
        let target = entry[destination].as_str();
        if id.is_some_and(|id| ids.contains(id)) || target.is_some_and(|t| targets.contains(t)) {
            return false;
        }
        ids.extend(id.map(str::to_owned));
        targets.extend(target.map(str::to_owned));
        true
    });
}

fn plugin_entry(rune: &mut Value, mut desktop: Value, destination: &str) {
    if let (Some(to), Some(from)) = (rune.get_mut("servers"), desktop.as_object_mut())
        && let Some(entries) = from.remove("servers")
    {
        union_servers(to, entries, destination);
    }
    fill_objects(rune, desktop);
}

fn union_history(rune: &mut Map<String, Value>, desktop: Map<String, Value>) {
    let mut merged = Map::new();
    let mut seen = std::collections::HashMap::<String, HashSet<String>>::new();
    for (scope, value) in std::mem::take(rune).into_iter().chain(desktop) {
        let scope = scrub_server_key(&scope).unwrap_or(scope);
        if let Value::Array(ids) = value {
            let known = seen.entry(scope.clone()).or_default();
            let list = merged.entry(scope).or_insert_with(|| Value::Array(Vec::new()));
            if let Some(list) = list.as_array_mut() {
                list.extend(ids.into_iter().filter(|id| id.as_str().is_none_or(|s| known.insert(s.to_owned()))));
            }
        } else {
            merged.entry(scope).or_insert(value);
        }
    }
    *rune = merged;
}

fn server(rune: &mut Value, mut desktop: Value) {
    if let (Some(to), Some(from)) =
        (rune.get_mut("list").and_then(Value::as_array_mut), desktop.get_mut("list").and_then(Value::as_array_mut))
    {
        let (list, _) = union_http(std::mem::take(to).into_iter().chain(std::mem::take(from)));
        *to = list;
    }
    for field in ["usedProjectIDs", "closedProjectIDs"] {
        if let (Some(to), Some(from)) =
            (rune.get_mut(field).and_then(Value::as_object_mut), desktop.get_mut(field).and_then(Value::as_object_mut))
        {
            union_history(to, std::mem::take(from));
        }
    }
    fill_objects(rune, desktop);
}

pub(super) fn supported(ns: &str, key: &str) -> bool {
    matches!(
        (ns, key),
        ("opencode.global.dat", "server" | "plugin.servers" | "settings.v3")
            | ("plugin.ssh" | "plugin.wsl", "servers")
            | ("plugin.updater", "seen")
    )
}

fn non_empty_str_field(v: &Value, key: &str) -> bool {
    v.as_object()
        .and_then(|obj| obj.get(key))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

pub(super) fn global(ns: &str, key: &str, existing: &str, incoming: &str) -> Option<String> {
    let desktop = serde_json::from_str::<Value>(incoming).ok()?;
    if (ns, key) == ("plugin.updater", "seen") {
        // If Launch 1 hit a transient seed failure (`FLAG_SEED_SETTLED == 0`), the updater
        // plugin saw an empty `seen` row and stamped `{"version": App.Version}` with no
        // `"tag"`. Adopt Desktop's `seen` on retry unless Rune already holds a valid
        // resolved record (non-empty trimmed `version` and `tag`), including when Rune's
        // existing row is malformed JSON.
        if !non_empty_str_field(&desktop, "version") {
            return None;
        }
        let resolved_in_rune = serde_json::from_str::<Value>(existing)
            .ok()
            .is_some_and(|rune| non_empty_str_field(&rune, "version") && non_empty_str_field(&rune, "tag"));
        return (!resolved_in_rune).then(|| desktop.to_string());
    }
    let mut rune = serde_json::from_str::<Value>(existing).ok()?;
    match (ns, key) {
        ("opencode.global.dat", "server") => server(&mut rune, desktop),
        ("plugin.ssh", "servers") => union_servers(&mut rune, desktop, "target"),
        ("plugin.wsl", "servers") => plugin_entry(&mut rune, desktop, "distro"),
        ("opencode.global.dat", "plugin.servers") => {
            let (to, Value::Object(from)) = (rune.as_object_mut()?, desktop) else { return None };
            for (id, value) in from {
                if let Some(entry) = to.get_mut(&id) {
                    plugin_entry(entry, value, "id");
                } else {
                    to.insert(id, value);
                }
            }
        }
        ("opencode.global.dat", "settings.v3") => fill_objects(&mut rune, desktop),
        _ => return None,
    }
    Some(rune.to_string())
}

/// Keep existing Rune windows first. Desktop windows get separate namespaces (even when an
/// ID collides with an open or closed Rune window), so their tabs and drafts stay together.
/// Bare-session-ID metadata and the navigation snapshot cannot safely be attached to a mixed
/// set of windows. Only import those when the original blank window was cleared.
pub(super) fn windows(tx: &rusqlite::Transaction<'_>, bundle: &mut super::SeedBundle) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let current: Option<String> =
        tx.query_row("SELECT value FROM state WHERE name = 'opencode.settings' AND key = 'windowIds'", [], |r| r.get(0)).optional()?;
    let Some(current) = current else { return Ok(true) };
    let Ok(mut ids) = serde_json::from_str::<Vec<String>>(&current) else {
        bundle.notes.push("kept malformed Rune windowIds; Desktop windows remain in source profile".into());
        return Ok(false);
    };
    let Some((_, _, raw)) = bundle.window_rows.iter().find(|(ns, key, _)| ns == "opencode.settings" && key == "windowIds") else {
        return Ok(false);
    };
    let Ok(incoming) = serde_json::from_str::<Vec<String>>(raw) else { return Ok(false) };
    let mut reserved: HashSet<_> = ids.iter().chain(&incoming).cloned().collect();
    let mut namespaces = std::collections::HashMap::new();
    let mut n = 0;
    for original in incoming {
        let ns = crate::window_namespace(&original);
        let mut dest = original.clone();
        let mut dest_ns = ns.clone();
        while ids.contains(&dest)
            || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM state WHERE name = ?1) OR EXISTS(SELECT 1 FROM window_state WHERE id = ?2)
             OR EXISTS(SELECT 1 FROM document WHERE key >= ?3 AND key < ?4)",
                (&dest_ns, &dest, format!("{dest_ns}:draft:"), format!("{dest_ns}:draft;")),
                |r| r.get::<_, bool>(0),
            )?
        {
            loop {
                n += 1;
                dest = format!("desktop-{n}");
                if reserved.insert(dest.clone()) {
                    break;
                }
            }
            dest_ns = crate::window_namespace(&dest);
        }
        if dest != original {
            for (id, _) in &mut bundle.frames {
                if *id == original {
                    id.clone_from(&dest);
                }
            }
        }
        ids.push(dest);
        namespaces.insert(ns, dest_ns);
    }
    for (key, _) in &mut bundle.window_docs {
        if let Some((ns, tail)) = key.split_once(':')
            && let Some(dest) = namespaces.get(ns)
        {
            *key = format!("{dest}:{tail}");
        }
    }
    bundle.window_rows.retain_mut(|(ns, key, value)| {
        if ns == "opencode.settings" && key == "windowIds" {
            *value = json::str_array(&ids).to_string();
            true
        } else if let Some(dest) = namespaces.get(ns) {
            ns.clone_from(dest);
            true
        } else {
            false
        }
    });
    // The usual insert loop now writes the combined list and reports the merged value.
    // The delete and reinsert commit together.
    tx.execute("DELETE FROM state WHERE name = 'opencode.settings' AND key = 'windowIds'", [])?;
    Ok(true)
}
