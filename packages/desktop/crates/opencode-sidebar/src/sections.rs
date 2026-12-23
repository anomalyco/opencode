//! Sections: named groups of sessions. Each session's own server says which section it is in. A
//! section's facts (`section:<id>/name`, `order`, `deleted`) are on every server that has one of
//! its sessions: the newest copy counts, and [`pass_on`] brings an older one up to date.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::layout::VIEW;
use crate::{Change, Entries, Item, SECTION, arrange, is_off, order, parse, sort, time_of};

const SECTIONS: &str = "section:";

/// Every server's copy of the space, by the app's name for the server.
pub type Copies = BTreeMap<String, Entries>;

/// An edit, and the server it goes to.
pub type ServerChange = (String, Change);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub name: String,
    order: String,
    pub members: Vec<Item>,
}

/// A section as it should be, its sessions as server and ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub members: Vec<(&'a str, &'a str)>,
}

fn section_key(id: &str, fact: &str) -> String {
    format!("section:{id}/{fact}")
}

/// The session that `key` and its value put in section `id`, and its order there.
fn member<'a>(key: &'a str, text: &str, id: &str) -> Option<(&'a str, String)> {
    let session = SECTION.id(key)?;
    let value = parse(text)?;
    let inside = !is_off(&value) && value.get("group").and_then(Value::as_str) == Some(id);
    inside.then(|| (session, order::of(&value, "order")))
}

/// Whether the server's copy has a fact about section `id`, or a session in it.
fn has(entries: &Entries, id: &str) -> bool {
    let prefix = section_key(id, "");
    entries.iter().any(|(key, text)| key.starts_with(&prefix) || member(key, text, id).is_some())
}

/// The newest copy of every fact whose key starts with `prefix`. Every device settles equal times
/// the same way.
pub(crate) fn newest<'a>(copies: &'a Copies, prefix: &str) -> BTreeMap<&'a str, Map<String, Value>> {
    let mut found: BTreeMap<&str, Map<String, Value>> = BTreeMap::new();
    for (key, text) in copies.values().flatten() {
        if !key.starts_with(prefix) {
            continue;
        }
        let Some(value) = parse(text) else { continue };
        let newer = found.get(key.as_str()).is_none_or(|known| rank(&value) > rank(known));
        if newer {
            found.insert(key, value);
        }
    }
    found
}

/// What decides between two copies of a fact: the newest, then the value itself.
fn rank(value: &Map<String, Value>) -> (i64, String) {
    (time_of(value), value.get("value").map(Value::to_string).unwrap_or_default())
}

/// An edit that sets `key`'s value, later than every copy's.
pub(crate) fn newer(copies: &Copies, key: String, value: Value, now: i64) -> Change {
    let last = newest(copies, &key).get(key.as_str()).map_or(0, time_of);
    let mut fields = Map::new();
    fields.insert("value".to_owned(), value);
    Change { key, fields: Some(fields), at: now.max(last.saturating_add(1)) }
}

fn fact<'a>(facts: &'a BTreeMap<&str, Map<String, Value>>, id: &str, name: &str) -> Option<&'a Value> {
    facts.get(section_key(id, name).as_str())?.get("value")
}

/// The sessions in section `id`, in its order.
fn members(copies: &Copies, id: &str) -> Vec<Item> {
    let mut found = Vec::new();
    for (server, entries) in copies {
        for (key, text) in entries {
            if let Some((session, order)) = member(key, text, id) {
                found.push(Item { server: server.clone(), id: session.to_owned(), order });
            }
        }
    }
    sort(&mut found);
    found
}

/// Every section, in the sidebar's order, the ones with no session too.
pub fn sections(copies: &Copies) -> Vec<Section> {
    let facts = newest(copies, SECTIONS);
    let mut found = Vec::new();
    for (key, value) in &facts {
        let Some(id) = key.strip_prefix("section:").and_then(|rest| rest.strip_suffix("/name")) else { continue };
        let Some(name) = value.get("value").and_then(Value::as_str) else { continue };
        if fact(&facts, id, "deleted") == Some(&Value::Bool(true)) {
            continue;
        }
        let order = facts.get(section_key(id, "order").as_str()).map(|value| order::of(value, "value")).unwrap_or_default();
        found.push(Section { id: id.to_owned(), name: name.to_owned(), order, members: members(copies, id) });
    }
    found.sort_by(|a, b| (&a.order, &a.id).cmp(&(&b.order, &b.id)));
    found
}

/// Whether section `id` was deleted.
pub fn is_deleted(copies: &Copies, id: &str) -> bool {
    fact(&newest(copies, SECTIONS), id, "deleted") == Some(&Value::Bool(true))
}

/// Edits being worked out, each on top of the ones before it.
struct Edits<'a> {
    copies: &'a mut Copies,
    changes: Vec<ServerChange>,
}

impl Edits<'_> {
    fn add(&mut self, server: &str, change: Change) {
        let Some(entries) = self.copies.get_mut(server) else { return };
        crate::apply(entries, &change);
        self.changes.push((server.to_owned(), change));
    }

    /// Sets a fact about section `id` on every server that has it.
    fn set(&mut self, id: &str, fact: &str, value: Value, now: i64) {
        let change = newer(self.copies, section_key(id, fact), value, now);
        let servers: Vec<String> = self.copies.iter().filter(|(_, entries)| has(entries, id)).map(|(server, _)| server.clone()).collect();
        for server in servers {
            self.add(&server, change.clone());
        }
    }
}

/// The edits that turn the shared sections into `wanted`. A session that is in none of them, and a
/// section that isn't one of them, stay as they are: see [`crate::Fact::take_back`] and [`delete`].
/// A server that has a session in a section for the first time gets its facts from [`pass_on`].
pub fn arrange_sections(copies: &mut Copies, wanted: &[Wanted], now: i64) -> Vec<ServerChange> {
    let mut edits = Edits { copies, changes: Vec::new() };
    for section in wanted {
        let list = members(edits.copies, section.id);
        for item in arrange(&list, &section.members) {
            let Some(entries) = edits.copies.get(&item.server) else { continue };
            let mut change = SECTION.put(entries, &item.id, &item.order, now);
            if let Some(fields) = &mut change.fields {
                fields.insert("group".to_owned(), section.id.into());
            }
            edits.add(&item.server, change);
        }
    }

    for section in wanted {
        let facts = newest(edits.copies, SECTIONS);
        let named = fact(&facts, section.id, "name").and_then(Value::as_str) == Some(section.name);
        let deleted = fact(&facts, section.id, "deleted") == Some(&Value::Bool(true));
        if !named {
            edits.set(section.id, "name", section.name.into(), now);
        }
        if deleted {
            edits.set(section.id, "deleted", false.into(), now);
        }
    }

    let mut list = Vec::new();
    for section in sections(edits.copies) {
        list.push(Item { server: String::new(), id: section.id, order: section.order });
    }
    let order: Vec<(&str, &str)> = wanted.iter().map(|section| ("", section.id)).collect();
    for item in arrange(&list, &order) {
        edits.set(&item.id, "order", item.order.into(), now);
    }
    edits.changes
}

/// Deletes section `id`. Its sessions still name it, which puts them back if this is undone.
pub fn delete(copies: &mut Copies, id: &str, now: i64) -> Vec<ServerChange> {
    let mut edits = Edits { copies, changes: Vec::new() };
    edits.set(id, "deleted", true.into(), now);
    edits.changes
}

/// Brings servers with an older copy of a section or a setting up to date. Nothing once they agree.
pub fn pass_on(copies: &Copies) -> Vec<ServerChange> {
    let mut changes = Vec::new();
    for (key, value) in newest(copies, SECTIONS).into_iter().chain(newest(copies, VIEW)) {
        let section = key.strip_prefix(SECTIONS).and_then(|rest| rest.rsplit_once('/')).map(|(id, _)| id);
        for (server, entries) in copies {
            let same = entries.get(key).and_then(|text| parse(text)).is_some_and(|there| rank(&there) == rank(&value));
            // A section is only on the servers that have it; a setting is on all.
            if same || section.is_some_and(|id| !has(entries, id)) {
                continue;
            }
            changes.push((server.clone(), Change { key: key.to_owned(), fields: Some(value.clone()), at: time_of(&value) }));
        }
    }
    changes
}