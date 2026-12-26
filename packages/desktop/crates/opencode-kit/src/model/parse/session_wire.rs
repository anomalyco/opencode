//! Single-pass streaming lenient JSON wire decoder for `/api/session` lists, paginated children
//! reads, and single-session `/api/session/:id` responses.
//!
//! Avoids building intermediate `serde_json::Value` (`IndexMap`) DOMs for 500-session lists and
//! single-session lookups: unread fields (and unread `"metadata"` keys) drain via `IgnoredAny` with zero
//! heap allocations, and scalar fields decode directly into interned/packed `SessionInfo` slots.

use std::borrow::Cow;
use std::sync::Arc;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::lenient::{Atom, KeyStr, drain_seq, lenient_arms, map_visitor, seq_visitor};
use crate::json::lenient::{StrictIgnored, StrictLenientStr, strict_map};
use crate::model::intern::intern_model_parts_opt;
use crate::model::{
    BrowserGrant, InternedDir, ModelRef, OptInternedStr, OptParentId, OptTimestamp, SessionCold,
    SessionInfo, SessionOutcome, SharedStr, intern_agent_opt, intern_directory, intern_parent_opt,
    intern_project,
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
struct WireLocation(InternedDir, Option<Box<str>>);

map_visitor!('de, WireLocation, WireLocation::default(), |map| {
    let mut location = WireLocation::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "directory" {
            location.0 = map.next_value::<Atom<'de>>()?.as_str().map_or(InternedDir::EMPTY, intern_directory);
        } else if &*k == "workspaceID" {
            location.1 = map.next_value::<Atom<'de>>()?.into_boxed_str();
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(location)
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
struct WireFork(OptParentId);

strict_map!('de, WireFork, WireFork(OptParentId::NONE), |map| {
    let mut session_id = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "sessionID" {
            session_id = map.next_value::<StrictLenientStr<'de>>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireFork(intern_parent_opt(session_id.as_deref().filter(|s| !s.is_empty()))))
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

/// Matches `CodeModeAgents.isClosedWorker` (`packages/core/src/codemode/agents.ts`): captures
/// `childID` only when `structured` is a boolean and `closed` is `true`, so `SessionFields::finish`
/// can compare it against the session's own `id` regardless of JSON key order.
#[derive(Default)]
struct WireCodeModeAgent(Option<SharedStr>);

map_visitor!('de, WireCodeModeAgent, WireCodeModeAgent(None), |map| {
    let mut child_id = None;
    let mut has_structured = false;
    let mut closed = false;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "childID" => child_id = map.next_value::<Atom<'de>>()?.as_str().filter(|s| !s.is_empty()).map(SharedStr::new),
            "structured" => has_structured = map.next_value::<Atom<'de>>()?.as_bool().is_some(),
            "closed" => closed = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(WireCodeModeAgent(if closed && has_structured { child_id } else { None }))
});

#[derive(Default)]
struct WireMetadata(Option<SharedStr>);

map_visitor!('de, WireMetadata, WireMetadata(None), |map| {
    let mut closed_child = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "codemodeAgent" {
            closed_child = map.next_value::<WireCodeModeAgent>()?.0;
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireMetadata(closed_child))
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

struct SessionFields {
    id: SharedStr,
    parent: OptParentId,
    project: OptInternedStr,
    title: Box<str>,
    location: WireLocation,
    time: WireTime,
    model: Option<Arc<ModelRef>>,
    cost: f64,
    agent: OptInternedStr,
    outcome: SessionOutcome,
    custom_outcome: Option<Box<str>>,
    revert: Option<Box<str>>,
    fork_source: OptParentId,
    browser: BrowserGrant,
    closed_child: Option<SharedStr>,
}

impl Default for SessionFields {
    fn default() -> Self {
        Self {
            id: SharedStr::default(),
            parent: OptParentId::NONE,
            project: OptInternedStr::EMPTY,
            title: Box::default(),
            location: WireLocation::default(),
            time: WireTime::default(),
            model: None,
            cost: 0.0,
            agent: OptInternedStr::EMPTY,
            outcome: SessionOutcome::None,
            custom_outcome: None,
            revert: None,
            fork_source: OptParentId::NONE,
            browser: BrowserGrant::Free,
            closed_child: None,
        }
    }
}

impl SessionFields {
    fn read_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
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
                self.location = map.next_value::<WireLocation>()?;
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
            "fork" => {
                self.fork_source = map.next_value::<WireFork>()?.0;
            }
            "metadata" => {
                self.closed_child = map.next_value::<WireMetadata>()?.0;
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

    fn finish(self) -> SessionInfo {
        let closed = !self.id.is_empty() && self.closed_child.as_ref().is_some_and(|c| c.as_str() == self.id.as_str());
        let mut info = SessionInfo {
            id: self.id,
            parent: self.parent,
            project: self.project,
            title: self.title,
            directory: self.location.0,
            updated: self.time.updated,
            model: self.model,
            cost: self.cost,
            idle: self.time.idle,
            viewed: self.time.viewed,
            busy: self.time.busy,
            agent: self.agent,
            created: self.time.created,
            outcome: self.outcome,
            cold: SessionCold::pack(self.revert, self.custom_outcome, self.time.archived, self.fork_source),
            browser: self.browser,
            closed,
        };
        info.set_workspace_id(self.location.1);
        info
    }
}

struct WireSessionRaw(SessionFields);

map_visitor!('de, WireSessionRaw, WireSessionRaw(SessionFields::default()), |map| {
    let mut fields = SessionFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        fields.read_field(&k, &mut map)?;
    }
    Ok(WireSessionRaw(fields))
});

fn decode_session_seq<'de, A: SeqAccess<'de>>(seq: &mut A) -> Result<Vec<SessionInfo>, A::Error> {
    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
    while let Some(WireSessionRaw(fields)) = seq.next_element::<WireSessionRaw>()? {
        out.push(fields.finish());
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
                Ok(OptWireSession(Some(fields.finish())))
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
        Ok(if has_data { data_session } else { Some(fields.finish()) })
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
