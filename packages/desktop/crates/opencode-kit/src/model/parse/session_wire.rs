//! Single-pass streaming lenient JSON wire decoder for `/api/session` lists, paginated children
//! reads, and single-session `/api/session/:id` responses.
//!
//! Avoids building intermediate `serde_json::Value` (`IndexMap`) DOMs for 500-session lists and
//! single-session lookups: unread fields drain via `IgnoredAny` with zero heap allocations,
//! scalar fields decode directly into interned/packed `SessionInfo` slots, and `"metadata"` is
//! borrowed as `&RawValue` (fast-pathing `null` and `{}` with zero allocations and canonicalizing
//! non-empty objects one session at a time into compressed `ColdStr` [`SessionMetadata`]).

use std::borrow::Cow;
use std::sync::Arc;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::lenient::{Atom, KeyStr, drain_seq, lenient_arms, map_visitor, seq_visitor};
use crate::model::intern::intern_model_parts_opt;
use crate::model::{
    BrowserGrant, InternedDir, ModelRef, OptInternedStr, OptParentId, OptTimestamp, SessionCold,
    SessionInfo, SessionMetadata, SessionOutcome, SharedStr, intern_agent_opt, intern_directory,
    intern_parent_opt, intern_project,
};

#[inline]
fn atom_i64_lossy(a: &Atom<'_>) -> i64 {
    match *a {
        Atom::I64(v) => v,
        Atom::U64(v) => i64::try_from(v).unwrap_or(v as f64 as i64),
        Atom::F64(v) => v as i64,
        _ => 0,
    }
}

#[inline]
fn atom_f64_or_zero(a: &Atom<'_>) -> f64 {
    match *a {
        Atom::I64(v) => v as f64,
        Atom::U64(v) => v as f64,
        Atom::F64(v) => v,
        _ => 0.0,
    }
}

#[derive(Default)]
struct WireLocation(InternedDir);

map_visitor!('de, WireLocation, WireLocation(InternedDir::EMPTY), |map| {
    let mut dir = InternedDir::EMPTY;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "directory" {
            dir = map.next_value::<Atom<'de>>()?.as_str().map_or(InternedDir::EMPTY, intern_directory);
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireLocation(dir))
});

#[derive(Default)]
struct WireRevert(Option<Box<str>>);

map_visitor!('de, WireRevert, WireRevert(None), |map| {
    let mut message_id = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "messageID" {
            message_id = map.next_value::<Atom<'de>>()?.into_boxed_str();
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireRevert(message_id))
});

#[derive(Default)]
struct WireModel(Option<Arc<ModelRef>>);

map_visitor!('de, WireModel, WireModel(None), |map| {
    let mut id: Cow<'de, str> = Cow::Borrowed("");
    let mut provider: Cow<'de, str> = Cow::Borrowed("");
    let mut variant: Cow<'de, str> = Cow::Borrowed("");
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => {
                id = match map.next_value::<Atom<'de>>()? {
                    Atom::Str(s) => s,
                    _ => Cow::Borrowed(""),
                };
            }
            "providerID" => {
                provider = match map.next_value::<Atom<'de>>()? {
                    Atom::Str(s) => s,
                    _ => Cow::Borrowed(""),
                };
            }
            "variant" => {
                variant = match map.next_value::<Atom<'de>>()? {
                    Atom::Str(s) => s,
                    _ => Cow::Borrowed(""),
                };
            }
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(WireModel(intern_model_parts_opt(&id, &provider, &variant)))
});

#[derive(Default)]
struct WireTime {
    created: i64,
    updated: i64,
    idle: OptTimestamp,
    viewed: OptTimestamp,
    busy: OptTimestamp,
    archived: OptTimestamp,
}

map_visitor!('de, WireTime, WireTime::default(), |map| {
    let mut out = WireTime::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "created" => out.created = atom_i64_lossy(&map.next_value::<Atom<'de>>()?),
            "updated" => out.updated = atom_i64_lossy(&map.next_value::<Atom<'de>>()?),
            "idle" => out.idle = OptTimestamp::from_option(map.next_value::<Atom<'de>>()?.as_i64()),
            "viewed" => out.viewed = OptTimestamp::from_option(map.next_value::<Atom<'de>>()?.as_i64()),
            "busy" => out.busy = OptTimestamp::from_option(map.next_value::<Atom<'de>>()?.as_i64()),
            "archived" => out.archived = OptTimestamp::from_option(map.next_value::<Atom<'de>>()?.as_i64()),
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(out)
});

struct WirePermissionRule(bool);

map_visitor!('de, WirePermissionRule, WirePermissionRule(false), |map| {
    let mut action_browser = false;
    let mut resource_star = false;
    let mut effect_allow = false;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "action" => action_browser = map.next_value::<Atom<'de>>()?.as_str() == Some("browser"),
            "resource" => resource_star = map.next_value::<Atom<'de>>()?.as_str() == Some("*"),
            "effect" => effect_allow = map.next_value::<Atom<'de>>()?.as_str() == Some("allow"),
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(WirePermissionRule(action_browser && resource_star && effect_allow))
});

struct WirePermissions(BrowserGrant);

seq_visitor!('de, WirePermissions, WirePermissions(BrowserGrant::Free), |seq| {
    let mut held = false;
    while let Some(WirePermissionRule(matched)) = seq.next_element()? {
        if matched {
            held = true;
            drain_seq(seq)?;
            break;
        }
    }
    Ok(WirePermissions(if held { BrowserGrant::Held } else { BrowserGrant::Free }))
});

#[derive(Default)]
struct WireCursor(Option<String>);

map_visitor!('de, WireCursor, WireCursor(None), |map| {
    let mut next = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "next" {
            next = map.next_value::<Atom<'de>>()?.into_string();
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireCursor(next))
});

struct SessionFields<'de> {
    id: SharedStr,
    parent: OptParentId,
    project: OptInternedStr,
    title: Box<str>,
    directory: InternedDir,
    time: WireTime,
    model: Option<Arc<ModelRef>>,
    cost: f64,
    agent: OptInternedStr,
    outcome: SessionOutcome,
    custom_outcome: Option<Box<str>>,
    revert: Option<Box<str>>,
    metadata_raw: Option<&'de RawValue>,
    browser: BrowserGrant,
}

impl Default for SessionFields<'_> {
    fn default() -> Self {
        Self {
            id: SharedStr::default(),
            parent: OptParentId::NONE,
            project: OptInternedStr::EMPTY,
            title: Box::default(),
            directory: InternedDir::EMPTY,
            time: WireTime::default(),
            model: None,
            cost: 0.0,
            agent: OptInternedStr::EMPTY,
            outcome: SessionOutcome::None,
            custom_outcome: None,
            revert: None,
            metadata_raw: None,
            browser: BrowserGrant::Free,
        }
    }
}

impl<'de> SessionFields<'de> {
    fn read_field<A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "id" => {
                self.id = map
                    .next_value::<Atom<'de>>()?
                    .as_str()
                    .map_or_else(SharedStr::default, SharedStr::new);
            }
            "parentID" => {
                self.parent = intern_parent_opt(map.next_value::<Atom<'de>>()?.as_str());
            }
            "projectID" => {
                self.project = map
                    .next_value::<Atom<'de>>()?
                    .as_str()
                    .map_or(OptInternedStr::EMPTY, intern_project);
            }
            "title" => {
                self.title = map.next_value::<Atom<'de>>()?.into_boxed_str().unwrap_or_default();
            }
            "location" => {
                self.directory = map.next_value::<WireLocation>()?.0;
            }
            "time" => {
                self.time = map.next_value::<WireTime>()?;
            }
            "model" => {
                self.model = map.next_value::<WireModel>()?.0;
            }
            "cost" => {
                self.cost = atom_f64_or_zero(&map.next_value::<Atom<'de>>()?);
            }
            "agent" => {
                self.agent = map
                    .next_value::<Atom<'de>>()?
                    .as_str()
                    .map_or(OptInternedStr::EMPTY, intern_agent_opt);
            }
            "outcome" => {
                let (outcome, custom) = SessionOutcome::parse(map.next_value::<Atom<'de>>()?.as_str());
                self.outcome = outcome;
                self.custom_outcome = custom;
            }
            "revert" => {
                self.revert = map.next_value::<WireRevert>()?.0;
            }
            "metadata" => {
                self.metadata_raw = Some(map.next_value::<&'de RawValue>()?);
            }
            "permissions" => {
                self.browser = map.next_value::<WirePermissions>()?.0;
            }
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }

    fn finish<E: de::Error>(self) -> Result<SessionInfo, E> {
        let metadata = match self.metadata_raw {
            None => SessionMetadata::EMPTY,
            Some(raw) => SessionMetadata::try_from_raw_json(raw.get()).map_err(E::custom)?,
        };
        Ok(self.finish_with_metadata(metadata))
    }

    fn finish_with_metadata(self, metadata: SessionMetadata) -> SessionInfo {
        SessionInfo {
            id: self.id,
            parent: self.parent,
            project: self.project,
            title: self.title,
            directory: self.directory,
            updated: self.time.updated,
            model: self.model,
            cost: self.cost,
            idle: self.time.idle,
            viewed: self.time.viewed,
            busy: self.time.busy,
            agent: self.agent,
            created: self.time.created,
            outcome: self.outcome,
            cold: SessionCold::pack(self.revert, self.custom_outcome, self.time.archived, metadata),
            browser: self.browser,
        }
    }
}

struct WireSessionRaw<'de>(SessionFields<'de>);

map_visitor!('de, WireSessionRaw<'de>, WireSessionRaw(SessionFields::default()), |map| {
    let mut fields = SessionFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        fields.read_field(&k, &mut map)?;
    }
    Ok(WireSessionRaw(fields))
});

fn decode_session_seq<'de, A: SeqAccess<'de>>(seq: &mut A) -> Result<Vec<SessionInfo>, A::Error> {
    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
    let mut last_meta: Option<(&'de str, SessionMetadata)> = None;
    while let Some(WireSessionRaw(fields)) = seq.next_element::<WireSessionRaw<'de>>()? {
        let metadata = match fields.metadata_raw {
            None => SessionMetadata::EMPTY,
            Some(raw) => {
                let s = raw.get();
                if let Some((prev, prev_meta)) = &last_meta
                    && *prev == s
                {
                    prev_meta.clone()
                } else {
                    let meta = SessionMetadata::try_from_raw_json(s).map_err(de::Error::custom)?;
                    if !meta.is_empty() {
                        last_meta = Some((s, meta.clone()));
                    }
                    meta
                }
            }
        };
        out.push(fields.finish_with_metadata(metadata));
    }
    out.shrink_to_fit();
    Ok(out)
}

struct WireSessionList(Vec<SessionInfo>);

seq_visitor!('de, WireSessionList, WireSessionList(Vec::new()), |seq| {
    Ok(WireSessionList(decode_session_seq(&mut seq)?))
});

struct SessionPageVisitor;

impl<'de> Visitor<'de> for SessionPageVisitor {
    lenient_arms!((Vec<SessionInfo>, Option<String>), (Vec::new(), None));

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        Ok((decode_session_seq(&mut seq)?, None))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut sessions = Vec::new();
        let mut next_cursor = None;
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match &*k {
                "data" => sessions = map.next_value::<WireSessionList>()?.0,
                "cursor" => next_cursor = map.next_value::<WireCursor>()?.0,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok((sessions, next_cursor))
    }
}

struct OptWireSession(Option<SessionInfo>);

impl<'de> de::Deserialize<'de> for OptWireSession {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(OptWireSession, OptWireSession(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptWireSession, A::Error> {
                drain_seq(seq)?;
                Ok(OptWireSession(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptWireSession, A::Error> {
                let mut fields = SessionFields::default();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    fields.read_field(&k, &mut map)?;
                }
                Ok(OptWireSession(Some(fields.finish()?)))
            }
        }
        d.deserialize_any(V)
    }
}

struct SingleSessionVisitor;

impl<'de> Visitor<'de> for SingleSessionVisitor {
    lenient_arms!(Option<SessionInfo>, None);

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(None)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut has_data = false;
        let mut data_session = None;
        let mut fields = SessionFields::default();
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            if &*k == "data" {
                has_data = true;
                data_session = map.next_value::<OptWireSession>()?.0;
            } else if has_data {
                map.next_value::<IgnoredAny>()?;
            } else {
                fields.read_field(&k, &mut map)?;
            }
        }
        Ok(if has_data { data_session } else { Some(fields.finish()?) })
    }
}

fn parse_sessions_page_str(text: &str) -> Result<(Vec<SessionInfo>, Option<String>), serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    let page = de.deserialize_any(SessionPageVisitor)?;
    de.end()?;
    Ok(page)
}

fn parse_session_str(text: &str) -> Result<Option<SessionInfo>, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    let session = de.deserialize_any(SingleSessionVisitor)?;
    de.end()?;
    Ok(session)
}

impl SessionInfo {
    /// Empty session as decoded from a `null`/empty wire body (`BrowserGrant::Free`, matching
    /// `parse_session(&Value::Null)` rather than `SessionInfo::default()`'s `Unread`).
    #[inline]
    pub(crate) fn empty_wire() -> Self {
        Self { browser: BrowserGrant::Free, ..Self::default() }
    }

    /// Streams raw UTF-8 JSON bytes for a session list (`[...]` or `{"data":[...]}`) directly into
    /// `Vec<SessionInfo>` without building intermediate `serde_json::Value` DOMs.
    pub fn parse_sessions_bytes(bytes: &[u8]) -> Result<Vec<Self>, String> {
        Self::parse_sessions_page_bytes(bytes).map(|(sessions, _)| sessions)
    }

    /// Streams raw UTF-8 JSON bytes for a paginated session list (`{"data":[...],"cursor":{"next":...}}`
    /// or `[...]`) directly into `(Vec<SessionInfo>, Option<String>)`.
    pub fn parse_sessions_page_bytes(bytes: &[u8]) -> Result<(Vec<Self>, Option<String>), String> {
        crate::json::parse_utf8_with(bytes, parse_sessions_page_str).map_err(|e| e.to_string())
    }

    /// Streams raw UTF-8 JSON bytes for a single session (`{"data":{...}}` or `{...}`) directly
    /// into `Option<SessionInfo>` without building intermediate `serde_json::Value` DOMs.
    pub fn parse_session_bytes(bytes: &[u8]) -> Result<Option<Self>, String> {
        crate::json::parse_utf8_with(bytes, parse_session_str).map_err(|e| e.to_string())
    }
}
