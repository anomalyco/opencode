//! Zero-DOM streaming JSON decoder for `GET /api/command?location[directory]=…`, fixture
//! `serde_json::Value` parsing, borrowed slot lookup keys, and heap byte accounting.
//!
//! Streams `(name, description)` directly from response bytes via `opencode_kit::json::from_slice`
//! while draining unread fields (`"template"`, `"hints"`, `"subtask"`, …) through
//! `opencode_kit::json::lenient::StrictIgnored` so malformed JSON, out-of-range numbers, lone
//! UTF-16 surrogates, and last-duplicate-wins keys behave identically to `serde_json::Value`
//! without building a DOM tree.

use std::borrow::Borrow;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use opencode_kit::json::__serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientString, lenient_arms, strict_drain_map, strict_drain_seq,
};
use opencode_kit::servers::ServerKey;
use rune::Chord;
use serde_json::Value;

use super::{Command, Item};
use crate::suggestions::popover::data_list;

/// Matches `Server::get`'s default 15-second read timeout (`opencode-kit/src/client.rs`).
pub(super) const COMMANDS_TIMEOUT: Duration = Duration::from_secs(15);

/// `/api/command`'s `{ data: [{ name, description }] }`, or the fixture's list.
pub fn commands(v: &Value) -> Vec<Command> {
    data_list(v)
        .filter_map(|c| {
            Some(Command {
                name: c["name"].as_str()?.to_owned(),
                description: c["description"].as_str().unwrap_or("").to_owned(),
            })
        })
        .collect()
}

/// Streams `(name, description)` entries from `/api/command` response bytes without allocating a
/// `serde_json::Value` DOM or retaining `"template"` / `"hints"` payloads.
pub(super) fn parse_commands_bytes(bytes: &[u8]) -> Result<Vec<Command>, String> {
    opencode_kit::json::from_slice::<WireCommandsEnvelope>(bytes)
        .map(|env| env.0)
        .map_err(|e| e.to_string())
}

struct WireCommand(Option<Command>);

impl<'de> Deserialize<'de> for WireCommand {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireCommand, WireCommand(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireCommand, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireCommand(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireCommand, A::Error> {
                let mut name = None;
                let mut description = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "name" => name = map.next_value::<StrictLenientString>()?.0,
                        "description" => description = map.next_value::<StrictLenientString>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(WireCommand(name.map(|name| Command {
                    name,
                    description: description.unwrap_or_default(),
                })))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictCommandSeq(Vec<Command>);

impl<'de> Deserialize<'de> for StrictCommandSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictCommandSeq, StrictCommandSeq(Vec::new()));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictCommandSeq, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictCommandSeq(Vec::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<StrictCommandSeq, A::Error> {
                let mut out = Vec::new();
                while let Some(cmd) = seq.next_element::<WireCommand>()? {
                    if let Some(cmd) = cmd.0 {
                        out.push(cmd);
                    }
                }
                Ok(StrictCommandSeq(out))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireCommandsEnvelope(Vec<Command>);

impl<'de> Deserialize<'de> for WireCommandsEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireCommandsEnvelope, WireCommandsEnvelope(Vec::new()));
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<WireCommandsEnvelope, A::Error> {
                let mut out = Vec::new();
                while let Some(cmd) = seq.next_element::<WireCommand>()? {
                    if let Some(cmd) = cmd.0 {
                        out.push(cmd);
                    }
                }
                Ok(WireCommandsEnvelope(out))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<WireCommandsEnvelope, A::Error> {
                let mut out = Vec::new();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        out = map.next_value::<StrictCommandSeq>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(WireCommandsEnvelope(out))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SlotKey(pub(super) ServerKey, pub(super) String);

impl Hash for SlotKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

pub(super) trait SlotKeyRef {
    fn parts(&self) -> (&ServerKey, &str);
}

impl SlotKeyRef for SlotKey {
    fn parts(&self) -> (&ServerKey, &str) {
        (&self.0, &self.1)
    }
}

impl SlotKeyRef for (&ServerKey, &str) {
    fn parts(&self) -> (&ServerKey, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn SlotKeyRef + 'a> for SlotKey {
    fn borrow(&self) -> &(dyn SlotKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn SlotKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn SlotKeyRef + '_ {}

impl Hash for dyn SlotKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

pub(super) fn commands_bytes(list: &[Command], cap: usize) -> usize {
    cap.saturating_mul(size_of::<Command>())
        .saturating_add(list.iter().fold(0usize, |acc, c| {
            acc.saturating_add(c.name.capacity())
                .saturating_add(c.description.capacity())
        }))
}

pub(super) fn projection_bytes(list: &[Item], arena: &opencode_search::SearchArena, owners: &[usize]) -> usize {
    let mut total = list
        .len()
        .saturating_mul(size_of::<Item>())
        .saturating_add(arena.allocated_bytes())
        .saturating_add(owners.len().saturating_mul(size_of::<usize>()));
    for item in list {
        total = total
            .saturating_add(item.id.capacity())
            .saturating_add(item.name.capacity())
            .saturating_add(item.aliases.capacity().saturating_mul(size_of::<String>()))
            .saturating_add(item.aliases.iter().map(|alias| alias.capacity()).fold(0usize, usize::saturating_add))
            .saturating_add(item.title.capacity())
            .saturating_add(item.description.capacity())
            .saturating_add(item.keys.capacity().saturating_mul(size_of::<Chord>()));
    }
    total
}
