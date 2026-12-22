//! Hidden sessions: `session:<id>/hide`, with a `kind` and what that kind needs. Its other facts
//! stay, so a session that shows again is back in its place.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::{Change, Entries, edit, is_off, parse, session_id, session_key, take_back};

const FACT: &str = "hide";

/// How long a session is hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hide {
    Forever,
    /// Until this time in ms.
    Until(i64),
    /// Until the agent replies or asks something after this time in ms, by the server's clock.
    Reply(i64),
}

impl Hide {
    /// None when it doesn't hide: taken back, or of a kind this app doesn't know.
    fn read(value: &Map<String, Value>) -> Option<Hide> {
        if is_off(value) {
            return None;
        }
        let time = |name: &str| value.get(name).and_then(Value::as_i64);
        match value.get("kind").and_then(Value::as_str)? {
            "forever" => Some(Hide::Forever),
            "until" => time("until").map(Hide::Until),
            "reply" => time("since").map(Hide::Reply),
            _ => None,
        }
    }

    /// Whether its time has passed. Nobody writes that down: every app sees it for itself.
    pub fn ran_out(self, now: i64) -> bool {
        matches!(self, Hide::Until(until) if until <= now)
    }
}

/// The hidden sessions by ID, without those whose time has passed.
pub fn hides(entries: &Entries, now: i64) -> BTreeMap<String, Hide> {
    let mut found = BTreeMap::new();
    for (key, text) in entries {
        let Some(id) = session_id(key, FACT) else { continue };
        let Some(hide) = parse(text).and_then(|value| Hide::read(&value)) else { continue };
        if !hide.ran_out(now) {
            found.insert(id.to_owned(), hide);
        }
    }
    found
}

/// Whether anything is known about hiding session `id`, even that it was shown again.
pub fn knows_hide(entries: &Entries, id: &str) -> bool {
    entries.contains_key(&session_key(id, FACT))
}

pub fn hide(entries: &Entries, id: &str, hide: Hide, now: i64) -> Change {
    let mut fields = Map::new();
    fields.insert("off".to_owned(), false.into());
    let kind = match hide {
        Hide::Forever => "forever",
        Hide::Until(until) => {
            fields.insert("until".to_owned(), until.into());
            "until"
        }
        Hide::Reply(since) => {
            fields.insert("since".to_owned(), since.into());
            "reply"
        }
    };
    fields.insert("kind".to_owned(), kind.into());
    edit(entries, session_key(id, FACT), fields, now)
}

/// Someone showed session `id` again.
pub fn unhide(entries: &Entries, id: &str, now: i64) -> Change {
    take_back(entries, id, FACT, now)
}

/// The agent replied after `since`, which ends session `id`'s hide. None when that isn't the hide
/// it has. Every app sees the reply for itself and writes the same thing, dated just after the
/// hide, so one that sees it late can't end a newer hide.
pub fn replied(entries: &Entries, id: &str, since: i64) -> Option<Change> {
    let value = parse(entries.get(&session_key(id, FACT))?)?;
    (Hide::read(&value) == Some(Hide::Reply(since))).then(|| take_back(entries, id, FACT, 0))
}

/// When the hide in `key` ran out, if it had a time and nobody took it back.
pub(crate) fn end_of(key: &str, value: &Map<String, Value>) -> Option<i64> {
    session_id(key, FACT)?;
    match Hide::read(value)? {
        Hide::Until(until) => Some(until),
        Hide::Forever | Hide::Reply(_) => None,
    }
}
