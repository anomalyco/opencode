//! Single-pass streaming lenient JSON byte decoders for `/api/plugin` and `/api/skill`.
//!
//! Uses [`crate::json::lenient::StrictIgnored`] and `StrictLenient*` so large unused fields
//! (including multi-20 KiB `SKILL.md` `"content"` strings) drain without allocating a
//! `serde_json::Value` DOM while preserving strict RFC 8259 syntax, duplicate-key last-wins
//! semantics, and lone-surrogate sanitization identically to [`crate::json::from_slice`].

use std::marker::PhantomData;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::{PluginFeatures, PluginInfo, PluginSource, PluginState, SkillInfo};
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientString, lenient_arms, strict_drain_map,
    strict_drain_seq,
};

macro_rules! strict_map {
    ($lt:lifetime, $ty:ty, $default:expr, |$map:ident| $body:block) => {
        impl<$lt> Deserialize<$lt> for $ty {
            fn deserialize<D: Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> Visitor<$lt> for V {
                    lenient_arms!($ty, $default);
                    fn visit_seq<A: SeqAccess<$lt>>(self, seq: A) -> Result<$ty, A::Error> {
                        strict_drain_seq(seq)?;
                        Ok($default)
                    }
                    fn visit_map<A: MapAccess<$lt>>(self, mut $map: A) -> Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}

trait SeqItem: Sized {
    type Out;
    fn into_out(self) -> Option<Self::Out>;
}

struct StrictSeq<I: SeqItem>(Vec<I::Out>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for StrictSeq<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(StrictSeq<I>, StrictSeq(Vec::new(), PhantomData));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictSeq<I>, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictSeq(Vec::new(), PhantomData))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictSeq<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(StrictSeq(out, PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

struct DataList<I: SeqItem>(Vec<I::Out>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for DataList<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(DataList<I>, DataList(Vec::new(), PhantomData));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(DataList(out, PhantomData))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        out = map.next_value::<StrictSeq<I>>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(DataList(out, PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

// ---------------------------------------------------------------------------------------------
// `/api/plugin`

struct WirePluginSource(Option<PluginSource>);

strict_map!('de, WirePluginSource, WirePluginSource(None), |map| {
    let mut ty: Option<String> = None;
    let mut target: Option<String> = None;
    let mut version: Option<String> = None;
    let mut outdated = false;
    let mut updating = false;
    let mut path: Option<String> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientString>()?.0,
            "target" => target = map.next_value::<StrictLenientString>()?.0,
            "version" => version = map.next_value::<StrictLenientString>()?.0,
            "outdated" => outdated = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "updating" => updating = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "path" => path = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let source = match ty.as_deref() {
        Some("builtin") => PluginSource::Builtin,
        Some("package") => PluginSource::Package {
            target: target.unwrap_or_default(),
            version: version.filter(|s| !s.is_empty()),
            outdated,
            updating,
        },
        Some("local") => PluginSource::Local { path: path.unwrap_or_default() },
        Some("sdk") => PluginSource::Sdk,
        Some(other) => PluginSource::Unknown(other.to_owned()),
        None => PluginSource::Unknown("unknown".to_owned()),
    };
    Ok(WirePluginSource(Some(source)))
});

struct WirePluginFeatures(PluginFeatures);

strict_map!('de, WirePluginFeatures, WirePluginFeatures(PluginFeatures::default()), |map| {
    let mut f = PluginFeatures::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "server" => f.server = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "tui" => f.tui = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "rpc" => f.rpc = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "gui" => f.gui = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WirePluginFeatures(f))
});

struct WirePluginState(PluginState);

strict_map!('de, WirePluginState, WirePluginState(PluginState::Active), |map| {
    let mut status: Option<String> = None;
    let mut error: Option<String> = None;
    let mut r#ref: Option<String> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "status" => status = map.next_value::<StrictLenientString>()?.0,
            "error" => error = map.next_value::<StrictLenientString>()?.0,
            "ref" => r#ref = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let state = match status.as_deref() {
        Some("active") | None => PluginState::Active,
        Some("failed") => PluginState::Failed {
            error: error.unwrap_or_default(),
            r#ref: r#ref.filter(|s| !s.is_empty()).map(String::into_boxed_str),
        },
        Some(other) => PluginState::Unknown(other.to_owned()),
    };
    Ok(WirePluginState(state))
});

struct WirePlugin(Option<PluginInfo>);

impl SeqItem for WirePlugin {
    type Out = PluginInfo;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WirePlugin, WirePlugin(None), |map| {
    let mut raw_id: Option<String> = None;
    let mut raw_name: Option<String> = None;
    let mut source: Option<PluginSource> = None;
    let mut features = PluginFeatures::default();
    let mut state = PluginState::Active;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => raw_id = map.next_value::<StrictLenientString>()?.0,
            "name" => raw_name = map.next_value::<StrictLenientString>()?.0,
            "source" => source = map.next_value::<WirePluginSource>()?.0,
            "features" => features = map.next_value::<WirePluginFeatures>()?.0,
            "state" => state = map.next_value::<WirePluginState>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let id = raw_id.or(raw_name).filter(|s| !s.is_empty());
    let source = match source {
        Some(src) => src,
        None if id.is_some() => PluginSource::Unknown("legacy".to_owned()),
        None => return Ok(WirePlugin(None)),
    };
    Ok(WirePlugin(Some(PluginInfo { id, source, features, state })))
});

pub(super) fn parse_plugins_bytes(bytes: &[u8]) -> Result<Vec<PluginInfo>, String> {
    crate::json::from_slice::<DataList<WirePlugin>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// `/api/skill`

struct WireSkill(Option<SkillInfo>);

impl SeqItem for WireSkill {
    type Out = SkillInfo;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireSkill, WireSkill(None), |map| {
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let mut location: Option<String> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => id = map.next_value::<StrictLenientString>()?.0,
            "name" => name = map.next_value::<StrictLenientString>()?.0,
            "path" => path = map.next_value::<StrictLenientString>()?.0,
            "location" => location = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let Some(name) = name.filter(|s| !s.is_empty()) else {
        return Ok(WireSkill(None));
    };
    let id = id.unwrap_or_default();
    let path = path.or(location).unwrap_or_default();
    Ok(WireSkill(Some(SkillInfo { id, name, path })))
});

pub(super) fn parse_skills_bytes(bytes: &[u8]) -> Result<Vec<SkillInfo>, String> {
    crate::json::from_slice::<DataList<WireSkill>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}
