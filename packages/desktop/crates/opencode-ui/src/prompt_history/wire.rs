//! Zero-DOM serde wire adapters for prompt history (borrowed serializers, capped list seeds).

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::budget::{MAX, MAX_NORMAL_BYTES, MAX_SHELL_BYTES, try_push_capped};
use super::{Entry, valid_pill_range};

/// Zero-DOM borrowed serializers matching [`Entry::json`](super::Entry::json) / [`PromptHistory::to_json`](super::PromptHistory::to_json) wire format.
struct PillSliceWire<'a>(&'a [(Range<usize>, String)]);

impl Serialize for PillSliceWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for (range, id) in self.0 {
            seq.serialize_element(&(range.start, range.end, id.as_str()))?;
        }
        seq.end()
    }
}

struct EntryWire<'a>(&'a Entry);

impl Serialize for EntryWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("text", self.0.text.as_str())?;
        map.serialize_entry("pills", &PillSliceWire(&self.0.pills))?;
        map.end()
    }
}

pub(super) struct EntryDequeWire<'a>(pub(super) &'a VecDeque<Entry>);

impl Serialize for EntryDequeWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for entry in self.0 {
            seq.serialize_element(&EntryWire(entry))?;
        }
        seq.end()
    }
}

#[derive(Deserialize)]
struct WireEntry {
    text: String,
    #[serde(default)]
    pills: Vec<(u64, u64, Option<String>)>,
}

impl WireEntry {
    fn into_entry(self) -> Entry {
        let text = self.text;
        let pills = self
            .pills
            .into_iter()
            .filter_map(|(s, e, id)| {
                let (s, e) = (usize::try_from(s).ok()?, usize::try_from(e).ok()?);
                valid_pill_range(&text, s, e).then(|| (s..e, id.unwrap_or_default()))
            })
            .collect();
        Entry { text, pills }
    }
}

struct CappedListSeed {
    max_bytes: usize,
}

impl<'de> DeserializeSeed<'de> for CappedListSeed {
    type Value = (Vec<Entry>, bool);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct ListVisitor(usize);

        impl<'de> Visitor<'de> for ListVisitor {
            type Value = (Vec<Entry>, bool);

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a prompt history array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut list = Vec::new();
                let mut used = 0usize;
                let mut trimmed = false;
                let mut full = false;
                loop {
                    if full {
                        if seq.next_element::<IgnoredAny>()?.is_none() {
                            break;
                        }
                        trimmed = true;
                        continue;
                    }
                    let Some(raw) = seq.next_element::<WireEntry>()? else {
                        break;
                    };
                    if !try_push_capped(&mut list, &mut used, raw.into_entry(), self.0, &mut trimmed) || list.len() >= MAX {
                        // Short-circuit after #MAX or byte budget so trailing items skip via `IgnoredAny`.
                        full = true;
                    }
                }
                Ok((list, trimmed))
            }
        }

        deserializer.deserialize_seq(ListVisitor(self.max_bytes))
    }
}

pub(super) struct RawHistory {
    pub(super) normal: Vec<Entry>,
    pub(super) shell: Vec<Entry>,
    pub(super) trimmed: bool,
}

impl<'de> Deserialize<'de> for RawHistory {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HistoryVisitor;

        impl<'de> Visitor<'de> for HistoryVisitor {
            type Value = RawHistory;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a prompt history object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut normal = Vec::new();
                let mut shell = Vec::new();
                let mut trimmed = false;
                while let Some(key) = map.next_key::<&str>()? {
                    match key {
                        "normal" => {
                            let (list, was_trimmed) = map.next_value_seed(CappedListSeed { max_bytes: MAX_NORMAL_BYTES })?;
                            normal = list;
                            trimmed |= was_trimmed;
                        }
                        "shell" => {
                            let (list, was_trimmed) = map.next_value_seed(CappedListSeed { max_bytes: MAX_SHELL_BYTES })?;
                            shell = list;
                            trimmed |= was_trimmed;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(RawHistory { normal, shell, trimmed })
            }
        }

        deserializer.deserialize_map(HistoryVisitor)
    }
}
