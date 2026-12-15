//! Single-pass streaming JSON byte decoders for `/api/fs` listings, `/api/fs/find` path lists,
//! `/api/skill` single-entry lookups, and non-empty array / validity probes.
//!
//! Uses `opencode_kit::json::lenient::StrictIgnored` and `StrictLenient*` so unread fields and
//! non-matching entries drain without allocating a `serde_json::Value` DOM while preserving strict
//! RFC 8259 syntax and lone-surrogate sanitization identically to `crate::json::from_slice`.

use std::marker::PhantomData;

use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use super::{Entry, Kind, Listing};
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, StrictLenientString, lenient_arms, strict_drain_map,
    strict_drain_seq,
};
use crate::servers::probe::RequestError;

trait SeqElement: Sized {
    type Out;
    fn into_out(self) -> Option<Self::Out>;
}

/// Strictly validates a JSON array of `I` elements; non-arrays drain strictly into `None`.
struct StrictSeq<I: SeqElement>(Option<Vec<I::Out>>, PhantomData<fn() -> I>);

impl<'de, I: SeqElement + Deserialize<'de>> Deserialize<'de> for StrictSeq<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqElement + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(StrictSeq<I>, StrictSeq(None, PhantomData));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictSeq<I>, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictSeq(None, PhantomData))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictSeq<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(StrictSeq(Some(out), PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

/// Decodes either a top-level JSON array (`[...]`) or an object envelope (`{"data": [...]}`).
struct DataList<I: SeqElement>(Option<Vec<I::Out>>, PhantomData<fn() -> I>);

impl<'de, I: SeqElement + Deserialize<'de>> Deserialize<'de> for DataList<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqElement + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(DataList<I>, DataList(None, PhantomData));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(DataList(Some(out), PhantomData))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DataList<I>, A::Error> {
                let mut out = None;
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

/// Decoded `/api/fs/{list,find}` envelope before resolving entry paths against `location`.
#[derive(Default)]
pub(super) struct RawListing {
    location: Option<String>,
    entries: Option<Vec<(String, Kind)>>,
}

impl RawListing {
    pub(super) fn into_listing(self) -> Result<Listing, RequestError> {
        let location = self
            .location
            .ok_or_else(|| RequestError::body("no location"))?;
        let raw = self.entries.ok_or_else(|| RequestError::body("no data"))?;
        let entries = raw
            .into_iter()
            .map(|(path, kind)| {
                let absolute = super::absolute_path(&path, &location);
                Entry {
                    name: crate::path::basename(&absolute).to_owned(),
                    kind,
                    absolute,
                }
            })
            .collect();
        Ok(Listing { location, entries })
    }
}

struct LocationDir(Option<String>);
strict_map!('de, LocationDir, LocationDir(None), |map| {
    let mut dir = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "directory" {
            dir = map.next_value::<StrictLenientString>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(LocationDir(dir))
});

struct ListingEntry(Option<(String, Kind)>);
impl SeqElement for ListingEntry {
    type Out = (String, Kind);
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}
strict_map!('de, ListingEntry, ListingEntry(None), |map| {
    let mut path = None;
    let mut kind = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "path" => path = map.next_value::<StrictLenientString>()?.0,
            "type" => {
                kind = match map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() {
                    Some("directory") => Some(Kind::Directory),
                    Some("file") => Some(Kind::File),
                    _ => None,
                };
            }
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(ListingEntry(path.zip(kind)))
});

strict_map!('de, RawListing, RawListing::default(), |map| {
    let mut location = None;
    let mut entries = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "location" => location = map.next_value::<LocationDir>()?.0,
            "data" => entries = map.next_value::<StrictSeq<ListingEntry>>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(RawListing { location, entries })
});

pub(super) fn parse_listing_bytes(bytes: &[u8]) -> Result<RawListing, String> {
    crate::json::from_slice(bytes).map_err(|e| e.to_string())
}

struct FindItem<const FILES_ONLY: bool>(Option<String>);
impl<const FILES_ONLY: bool> SeqElement for FindItem<FILES_ONLY> {
    type Out = String;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

impl<'de, const FILES_ONLY: bool> Deserialize<'de> for FindItem<FILES_ONLY> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<const FILES_ONLY: bool>;
        impl<'de, const FILES_ONLY: bool> Visitor<'de> for V<FILES_ONLY> {
            type Value = FindItem<FILES_ONLY>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("file find entry")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(FindItem(None))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(FindItem(None))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FindItem(None))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FindItem(None))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FindItem(None))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FindItem(None))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FindItem(Some(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(FindItem(Some(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(FindItem(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut path = None;
                let mut is_dir = false;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "path" => path = map.next_value::<StrictLenientString>()?.0,
                        "type" => {
                            is_dir = map.next_value::<StrictLenientStr<'de>>()?.0.as_deref()
                                == Some("directory");
                        }
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(FindItem(if FILES_ONLY && is_dir { None } else { path }))
            }
        }
        d.deserialize_any(V::<FILES_ONLY>)
    }
}

pub(super) fn parse_find_paths_bytes(
    bytes: &[u8],
    files_only: bool,
) -> Result<Vec<String>, String> {
    let paths = if files_only {
        crate::json::from_slice::<DataList<FindItem<true>>>(bytes).map(|r| r.0)
    } else {
        crate::json::from_slice::<DataList<FindItem<false>>>(bytes).map(|r| r.0)
    };
    paths
        .map(Option::unwrap_or_default)
        .map_err(|e| e.to_string())
}

struct DirEntry(Option<(String, bool)>);
impl SeqElement for DirEntry {
    type Out = (String, bool);
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}
strict_map!('de, DirEntry, DirEntry(None), |map| {
    let mut path = None;
    let mut is_dir = false;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "path" => path = map.next_value::<StrictLenientString>()?.0,
            "type" => {
                is_dir =
                    map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() == Some("directory");
            }
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(DirEntry(path.map(|p| (p, is_dir))))
});

pub(super) fn parse_list_entries_bytes(
    bytes: &[u8],
) -> Result<Option<Vec<(String, bool)>>, String> {
    crate::json::from_slice::<DataList<DirEntry>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

struct SkillEntrySeed<'a> {
    target: &'a str,
    skip: bool,
}

impl<'de> DeserializeSeed<'de> for SkillEntrySeed<'_> {
    /// `Some(content)` when this entry's `"path"` matched `target`; `None` otherwise.
    type Value = Option<Option<String>>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        if self.skip {
            StrictIgnored::deserialize(d)?;
            return Ok(None);
        }
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(Option<Option<String>>, None);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut matched: Option<bool> = None;
                let mut content: Option<String> = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "path" => {
                            let is_match = map.next_value::<StrictLenientStr<'de>>()?.0.as_deref()
                                == Some(self.0);
                            matched = Some(is_match);
                            if !is_match {
                                content = None;
                            }
                        }
                        "content" if matched == Some(false) => {
                            map.next_value::<StrictIgnored>()?;
                        }
                        "content" => {
                            content = map.next_value::<StrictLenientString>()?.0;
                        }
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok((matched == Some(true)).then_some(content))
            }
        }
        d.deserialize_any(V(self.target))
    }
}

fn read_skill_seq<'de, A: SeqAccess<'de>>(
    mut seq: A,
    target: &str,
) -> Result<Option<String>, A::Error> {
    let mut matched = false;
    let mut found = None;
    while let Some(hit) = seq.next_element_seed(SkillEntrySeed {
        target,
        skip: matched,
    })? {
        if let Some(content) = hit {
            matched = true;
            found = content.filter(|c| !c.is_empty());
        }
    }
    Ok(found)
}

struct SkillDataSeed<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for SkillDataSeed<'_> {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(Option<String>, None);
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                read_skill_seq(seq, self.0)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct SkillRootSeed<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for SkillRootSeed<'_> {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(Option<String>, None);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                read_skill_seq(seq, self.0)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut found = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        found = map.next_value_seed(SkillDataSeed(self.0))?;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(found)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

pub(super) fn parse_skill_content_bytes(
    bytes: &[u8],
    target_path: &str,
) -> Result<Option<String>, String> {
    crate::json::parse_utf8_with(bytes, |text| {
        let mut de = serde_json::Deserializer::from_str(text);
        let found = SkillRootSeed(target_path).deserialize(&mut de)?;
        de.end()?;
        Ok(found)
    })
    .map_err(|e| e.to_string())
}

struct NonEmptySeq(bool);

impl<'de> Deserialize<'de> for NonEmptySeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(NonEmptySeq, NonEmptySeq(false));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<NonEmptySeq, A::Error> {
                strict_drain_map(map)?;
                Ok(NonEmptySeq(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NonEmptySeq, A::Error> {
                let non_empty = seq.next_element::<StrictIgnored>()?.is_some();
                if non_empty {
                    strict_drain_seq(seq)?;
                }
                Ok(NonEmptySeq(non_empty))
            }
        }
        d.deserialize_any(V)
    }
}

struct NonEmptyRoot(bool);

impl<'de> Deserialize<'de> for NonEmptyRoot {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(NonEmptyRoot, NonEmptyRoot(false));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NonEmptyRoot, A::Error> {
                let non_empty = seq.next_element::<StrictIgnored>()?.is_some();
                if non_empty {
                    strict_drain_seq(seq)?;
                }
                Ok(NonEmptyRoot(non_empty))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<NonEmptyRoot, A::Error> {
                let mut non_empty = false;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        non_empty = map.next_value::<NonEmptySeq>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(NonEmptyRoot(non_empty))
            }
        }
        d.deserialize_any(V)
    }
}

pub(super) fn parse_non_empty_list_bytes(bytes: &[u8]) -> Result<bool, String> {
    crate::json::from_slice::<NonEmptyRoot>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

pub(super) fn validate_json_bytes(bytes: &[u8]) -> Result<(), String> {
    crate::json::from_slice::<StrictIgnored>(bytes)
        .map(|_| ())
        .map_err(|e| e.to_string())
}
