//! Before sections, the Sessions sidebar had manual groups (`navigation.groups` in the global
//! store: the groups in order, each session's group by `"<server>\0<session id>"`, and the
//! sessions' order). The first time sections load, each group becomes a section of the same name,
//! or adds its sessions to the section already called that. The old value stays, marked
//! `converted`, so an older build still finds its groups.

use opencode_kit::servers::ServerKey;
use serde_json::{Value, json};

use super::{Doc, GLOBAL, Section};

const KEY: &str = "navigation.groups";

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
            None => doc.sections.push(Section { id: crate::windows::store::new_id(), name: name.to_owned(), collapsed: false, members }),
        }
    }
    Some(old)
}

/// Marks the old groups converted.
pub(super) fn mark(mut old: Value) {
    old["converted"] = json!(true);
    crate::storage::set_json(GLOBAL, KEY, &old);
}