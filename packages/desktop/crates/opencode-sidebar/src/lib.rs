//! The shared sidebar's format and rules, with no network, storage or UI in it, so every app can
//! follow the same ones.
//!
//! A server keeps the sidebar in one space, [`SPACE`]. One key holds one fact about one thing,
//! `<type>:<id>/<fact>`, such as `session:ses_1/pin`. Its value is a JSON object with `at`, the
//! time of the edit in ms. Taking something back sets `off` instead of removing the key, so its
//! time is kept and an older edit can't bring it back. A type, fact or field this app doesn't
//! know is left as it is.

#![forbid(unsafe_code)]

mod hides;
mod layout;
mod order;
mod sections;

use std::collections::BTreeMap;

use serde_json::{Map, Value};

pub use hides::{Hide, hide, hides, knows_hide, replied, unhide};
pub use layout::{set_setting, settings};
pub use order::arrange;
pub use sections::{Copies, Section, ServerChange, Wanted, arrange_sections, delete, is_deleted, pass_on, sections};

/// The space's name on every server.
pub const SPACE: &str = "sidebar";

/// How long something taken back is remembered. Only a device offline for longer can undo it.
const KEEP_REMOVED_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// What one write request may carry (`Space.MaxChanges`, `Space.MaxValueBytes`).
const MAX_CHANGES: usize = 1024;
const MAX_BYTES: usize = 1 << 20;

/// One server's copy of the space.
pub type Entries = BTreeMap<String, String>;

/// An edit: the fields it changes, or `None` when the fact goes for good. It stays in this form
/// until it is sent, so it is applied to the newest value and leaves other fields alone.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub key: String,
    pub fields: Option<Map<String, Value>>,
    pub at: i64,
}

/// A session or project in one of the sidebar's lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The server as the app names it; never stored in the space.
    pub server: String,
    pub id: String,
    pub order: String,
}

/// A fact there can be about every session, or about every project.
#[derive(Clone, Copy, Debug)]
pub struct Fact {
    kind: &'static str,
    name: &'static str,
}

/// Pinned sessions, in order.
pub const PIN: Fact = Fact { kind: "session", name: "pin" };
/// The section a session is in, and its place there.
pub const SECTION: Fact = Fact { kind: "session", name: "section" };
/// An open session, which Manual lists: `order`.
pub const OPEN: Fact = Fact { kind: "session", name: "open" };
/// Projects someone put in order. The others follow by name.
pub const PROJECT_ORDER: Fact = Fact { kind: "project", name: "order" };
/// Projects out of the list until they are used again.
pub const PROJECT_CLOSED: Fact = Fact { kind: "project", name: "closed" };

impl Fact {
    pub fn key(self, id: &str) -> String {
        format!("{}:{id}/{}", self.kind, self.name)
    }

    /// The session or project `key` holds this fact about.
    fn id(self, key: &str) -> Option<&str> {
        let (id, name) = key.strip_prefix(self.kind)?.strip_prefix(':')?.rsplit_once('/')?;
        (name == self.name && !id.is_empty()).then_some(id)
    }

    /// Everything of `server` this holds for, unsorted: a list can span servers.
    pub fn items(self, server: &str, entries: &Entries) -> Vec<Item> {
        let mut found = Vec::new();
        for (key, text) in entries {
            let Some(id) = self.id(key) else { continue };
            let Some(value) = parse(text) else { continue };
            if is_off(&value) {
                continue;
            }
            found.push(Item { server: server.to_owned(), id: id.to_owned(), order: order::of(&value, "order") });
        }
        found
    }

    pub fn set(self, entries: &Entries, id: &str, now: i64) -> Change {
        let mut fields = Map::new();
        fields.insert("off".to_owned(), false.into());
        edit(entries, self.key(id), fields, now)
    }

    /// Puts `id` in the list at `order`.
    pub fn put(self, entries: &Entries, id: &str, order: &str, now: i64) -> Change {
        let mut fields = Map::new();
        fields.insert("order".to_owned(), order.into());
        fields.insert("off".to_owned(), false.into());
        edit(entries, self.key(id), fields, now)
    }

    pub fn take_back(self, entries: &Entries, id: &str, now: i64) -> Change {
        let mut fields = Map::new();
        fields.insert("off".to_owned(), true.into());
        edit(entries, self.key(id), fields, now)
    }
}

fn parse(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str(text) {
        Ok(Value::Object(value)) => Some(value),
        _ => None,
    }
}

fn time_of(value: &Map<String, Value>) -> i64 {
    value.get("at").and_then(Value::as_i64).unwrap_or(0)
}

fn is_off(value: &Map<String, Value>) -> bool {
    value.get("off") == Some(&Value::Bool(true))
}

/// Sorts a list the same way on every device.
pub fn sort(items: &mut [Item]) {
    items.sort_by(|a, b| (&a.order, &a.id, &a.server).cmp(&(&b.order, &b.id, &b.server)));
}

/// An edit of `key` made now. Its time is later than the copy's, even when another device's
/// clock is ahead.
fn edit(entries: &Entries, key: String, fields: Map<String, Value>, now: i64) -> Change {
    let last = entries.get(&key).and_then(|text| parse(text)).map_or(0, |value| time_of(&value));
    Change { key, fields: Some(fields), at: now.max(last.saturating_add(1)) }
}

/// Removes what was taken back, or was hidden until, over a month ago, or a key would stay for
/// every session ever unpinned or hidden.
pub fn expired(entries: &Entries, now: i64) -> Vec<Change> {
    let mut changes = Vec::new();
    for (key, text) in entries {
        let Some(value) = parse(text) else { continue };
        let ended = if is_off(&value) { Some(time_of(&value)) } else { hides::end_of(key, &value) };
        if ended.is_some_and(|ended| ended < now - KEEP_REMOVED_MS) {
            // The time of the edit, so a later one wins.
            changes.push(Change { key: key.clone(), fields: None, at: time_of(&value) });
        }
    }
    changes
}

/// Applies `change` unless the copy already has a newer edit of the same fact.
pub fn apply(entries: &mut Entries, change: &Change) {
    let mut value = entries.get(&change.key).and_then(|text| parse(text)).unwrap_or_default();
    if time_of(&value) > change.at {
        return;
    }
    let Some(fields) = &change.fields else {
        entries.remove(&change.key);
        return;
    };
    for (name, field) in fields {
        value.insert(name.clone(), field.clone());
    }
    value.insert("at".to_owned(), change.at.into());
    entries.insert(change.key.clone(), Value::Object(value).to_string());
}

/// The first of `waiting` as one write request, worked out from the server's newest values: each
/// key's new value, or `None` to delete it. Also how many of `waiting` it covers. An edit that a
/// newer one already replaced is covered but not sent.
pub fn next_write(confirmed: &Entries, waiting: &[Change]) -> (Vec<(String, Option<String>)>, usize) {
    let mut after = Entries::new();
    let mut touched: Vec<&str> = Vec::new();
    let mut covered = 0;
    let mut bytes = 0;
    for change in waiting {
        if !touched.contains(&change.key.as_str()) {
            if touched.len() == MAX_CHANGES {
                break;
            }
            touched.push(&change.key);
            if let Some(text) = confirmed.get(&change.key) {
                after.insert(change.key.clone(), text.clone());
            }
        }
        let before = after.get(&change.key).cloned();
        apply(&mut after, change);
        // Counts every edit, so a request stays under the limit whichever value of a key it ends with.
        bytes += after.get(&change.key).map_or(0, String::len);
        if covered > 0 && bytes > MAX_BYTES {
            match before {
                Some(text) => after.insert(change.key.clone(), text),
                None => after.remove(&change.key),
            };
            break;
        }
        covered += 1;
    }
    let mut writes = Vec::new();
    for key in touched {
        let value = after.remove(key);
        if value.as_ref() != confirmed.get(key) {
            writes.push((key.to_owned(), value));
        }
    }
    (writes, covered)
}
