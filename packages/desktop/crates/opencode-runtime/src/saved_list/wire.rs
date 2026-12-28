//! Streaming, DOM-free serde decoders for `rune.launch.list` payloads and project arrays.

use std::borrow::Cow;

use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, StrictLenientU64, lenient_arms, strict_drain_map,
    strict_drain_seq,
};
use opencode_kit::model::{OptSharedStr, ProjectIcon};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::DecodedProject;

/// Strictly validating JS timestamp coercer (accepts `i64`, `u64`, and non-negative finite `f64`, returning `None` otherwise).
struct WireTimestampI64(Option<i64>);

impl<'de> Deserialize<'de> for WireTimestampI64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireTimestampI64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireTimestampI64(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireTimestampI64(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireTimestampI64(None)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(WireTimestampI64(Some(v))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(WireTimestampI64(Some(i64::try_from(v).unwrap_or_else(|_| (v as f64) as i64)))) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(WireTimestampI64((v.is_finite() && v >= 0.0).then_some(v as i64))) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(WireTimestampI64(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireTimestampI64(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireTimestampI64(None))
            }
        }
        d.deserialize_any(V)
    }
}

pub(super) struct SavedListPayload<'de> {
    pub(super) v: Option<u64>,
    pub(super) server: Option<Cow<'de, str>>,
    pub(super) projects: Option<&'de RawValue>,
    pub(super) sessions: Option<&'de RawValue>,
}

/// Streams the top-level `rune.launch.list` object without building an outer `serde_json::Value`
/// DOM, borrowing `"projects"` and `"sessions"` raw slices directly from the boot-packet `Arc<str>`.
pub(super) fn parse_saved_list(raw: &str) -> Option<SavedListPayload<'_>> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Option<SavedListPayload<'de>>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            strict_drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut v = None;
            let mut server = None;
            let mut projects = None;
            let mut sessions = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                match &*key {
                    "v" => v = map.next_value::<StrictLenientU64>()?.0,
                    "server" => server = map.next_value::<StrictLenientStr<'de>>()?.0,
                    "projects" => projects = Some(map.next_value::<&'de RawValue>()?),
                    "sessions" => sessions = Some(map.next_value::<&'de RawValue>()?),
                    _ => {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
            }
            Ok(Some(SavedListPayload { v, server, projects, sessions }))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    let payload = de.deserialize_any(V).ok()??;
    de.end().ok()?;
    Some(payload)
}

/// Streams a saved `"projects"` array (or `{"data":[...]}`) directly into pure [`DecodedProject`]
/// entries without building `Value` DOM trees or mutating global stores.
pub(super) fn parse_projects_stream(raw: &str) -> Vec<DecodedProject> {
    #[derive(Default)]
    struct WireTime {
        active: Option<i64>,
        updated: Option<i64>,
    }
    impl<'de> Deserialize<'de> for WireTime {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireTime, WireTime::default());
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(WireTime::default())
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut out = WireTime::default();
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        match &*key {
                            "active" => out.active = map.next_value::<WireTimestampI64>()?.0,
                            "updated" => out.updated = map.next_value::<WireTimestampI64>()?.0,
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    Ok(out)
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireIcon(ProjectIcon);
    impl<'de> Deserialize<'de> for WireIcon {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireIcon, WireIcon(ProjectIcon::default()));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(WireIcon(ProjectIcon::default()))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut url = OptSharedStr::default();
                    let mut override_url = OptSharedStr::default();
                    let mut color = OptSharedStr::default();
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        match &*key {
                            "url" => {
                                url = map
                                    .next_value::<StrictLenientStr<'de>>()?
                                    .0
                                    .as_deref()
                                    .map_or_else(OptSharedStr::default, OptSharedStr::new);
                            }
                            "override" => {
                                override_url = map
                                    .next_value::<StrictLenientStr<'de>>()?
                                    .0
                                    .as_deref()
                                    .map_or_else(OptSharedStr::default, OptSharedStr::new);
                            }
                            "color" => {
                                color = map
                                    .next_value::<StrictLenientStr<'de>>()?
                                    .0
                                    .as_deref()
                                    .map_or_else(OptSharedStr::default, OptSharedStr::new);
                            }
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    Ok(WireIcon(ProjectIcon { url, override_url, color }))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireCommands(Option<String>);
    impl<'de> Deserialize<'de> for WireCommands {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireCommands, WireCommands(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(WireCommands(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut start = None;
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        if &*key == "start" {
                            start = map.next_value::<StrictLenientStr<'de>>()?.into_string();
                        } else {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                    Ok(WireCommands(start))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireSandboxes(Vec<String>);
    impl<'de> Deserialize<'de> for WireSandboxes {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireSandboxes, WireSandboxes(Vec::new()));
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    strict_drain_map(map)?;
                    Ok(WireSandboxes(Vec::new()))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                    while let Some(s) = seq.next_element::<StrictLenientStr<'de>>()? {
                        if let Some(s) = s.into_string().filter(|s| !s.is_empty()) {
                            out.push(s);
                        }
                    }
                    Ok(WireSandboxes(out))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireProject(Option<DecodedProject>);
    impl<'de> Deserialize<'de> for WireProject {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireProject, WireProject(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(WireProject(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut id = None;
                    let mut canonical = None;
                    let mut worktree = None;
                    let mut vcs = None;
                    let mut name = None;
                    let mut start = None;
                    let mut sandboxes = Vec::new();
                    let mut time = WireTime::default();
                    let mut icon = ProjectIcon::default();
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        match &*key {
                            "id" => id = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "canonical" => canonical = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "worktree" => worktree = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "vcs" => vcs = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "name" => name = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "commands" => start = map.next_value::<WireCommands>()?.0,
                            "sandboxes" => sandboxes = map.next_value::<WireSandboxes>()?.0,
                            "time" => time = map.next_value::<WireTime>()?,
                            "icon" => icon = map.next_value::<WireIcon>()?.0,
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    let dir = canonical.or(worktree).unwrap_or_default();
                    if dir.is_empty() {
                        return Ok(WireProject(None));
                    }
                    let id = id.unwrap_or_default();
                    let active = time.active.filter(|a| *a >= 0).or(time.updated).unwrap_or(0);
                    Ok(WireProject(Some(DecodedProject {
                        id,
                        dir,
                        vcs,
                        name,
                        start,
                        sandboxes,
                        active,
                        icon,
                    })))
                }
            }
            d.deserialize_any(V)
        }
    }

    fn decode_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Vec<DecodedProject>, A::Error> {
        let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(WireProject(item)) = seq.next_element::<WireProject>()? {
            if let Some(project) = item {
                out.push(project);
            }
        }
        Ok(out)
    }

    struct ProjectSeq(Vec<DecodedProject>);
    impl<'de> Deserialize<'de> for ProjectSeq {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct SeqV;
            impl<'de> Visitor<'de> for SeqV {
                lenient_arms!(ProjectSeq, ProjectSeq(Vec::new()));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(ProjectSeq(decode_seq(seq)?))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    strict_drain_map(map)?;
                    Ok(ProjectSeq(Vec::new()))
                }
            }
            d.deserialize_any(SeqV)
        }
    }

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        lenient_arms!(Vec<DecodedProject>, Vec::new());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            decode_seq(seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "data" {
                    out = map.next_value::<ProjectSeq>()?.0;
                } else {
                    map.next_value::<StrictIgnored>()?;
                }
            }
            Ok(out)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV) {
        Ok(projects) if de.end().is_ok() => projects,
        _ => Vec::new(),
    }
}
