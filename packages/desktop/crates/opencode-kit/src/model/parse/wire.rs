//! Single-pass streaming lenient JSON wire decoder for `/api/session/:id/message` pages,
//! single-message reads (`/api/session/:id/message/:msg`), and fixture transcripts.
//!
//! Avoids building intermediate `serde_json::Value` trees for message bodies, assistant envelopes,
//! part timestamps, and tool payloads:
//! - Discarded encrypted `native.*` reasoning signatures (`interactionSignature`,
//!   `reasoningEncryptedContent`, `signature`), non-`phase` `native.*` text fields, and compacted
//!   `native.messages` histories are skipped on the first and only lex pass via `IgnoredAny` with
//!   zero heap allocations.
//! - Assistant envelopes and part `time` objects decode directly into stack scalars (falling back
//!   to `Map<String, Value>` only for `user`/`shell`/`compaction`/`notice` metadata).
//! - Tool `state.input` and `state.metadata` are borrowed once at the leaf boundary into
//!   [`ToolPayload`], with header scalars, `"output"` splicing, and `<= 10` flattened Code Mode
//!   summaries extracted in a single streaming pass.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value, json, value::RawValue};

use super::lenient::{
    Atom, KeyStr, WireCompactionNative, WirePartNative, drain_seq, lenient_arms, map_visitor,
    seq_visitor,
};
use crate::model::{
    Assistant, AssistantCold, Attachment, Message, ModelRef, OptTimestamp, PackedTokens, Part,
    ProseText, ReasoningText, Retry, SharedStr, StepError, TextPhase, Tokens, ToolPayload,
    ToolStatus, intern_agent, intern_model, parse_attachment,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStubKind {
    Assistant,
    /// A `user` or `shell` message: a turn's start (`leadingTurnNeedsParent`).
    Prompt,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageStub {
    pub id: SharedStr,
    pub kind: MessageStubKind,
    pub created: i64,
}

#[derive(Clone, Debug, Default)]
pub struct WireMessagePage {
    pub messages: Vec<Message>,
    pub stubs: Vec<MessageStub>,
    pub next_cursor: Option<String>,
}

/// Decodes a message page (or single-message `/message/:id` response) from raw UTF-8 JSON bytes.
pub fn parse_wire_page(bytes: &[u8]) -> Result<WireMessagePage, serde_json::Error> {
    crate::json::parse_utf8_with(bytes, parse_wire_page_str)
}

fn parse_wire_page_str(text: &str) -> Result<WireMessagePage, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    let page = de.deserialize_any(PageVisitor)?;
    de.end()?;
    Ok(page)
}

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
fn atom_f64(a: &Atom<'_>) -> Option<f64> {
    match *a {
        Atom::I64(v) => Some(v as f64),
        Atom::U64(v) => Some(v as f64),
        Atom::F64(v) => Some(v),
        _ => None,
    }
}

#[inline]
fn atom_into_cow<'de>(a: Atom<'de>) -> Option<Cow<'de, str>> {
    match a { Atom::Str(s) => Some(s), _ => None }
}

macro_rules! opt_str_field_map {
    ($name:ident, $key:literal) => {
        #[derive(Default)]
        struct $name(Option<String>);
        map_visitor!('de, $name, $name(None), |map| {
            let mut out = None;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if &*k == $key { out = map.next_value::<Atom<'de>>()?.into_string(); }
                else { map.next_value::<IgnoredAny>()?; }
            }
            Ok($name(out))
        });
    };
}

opt_str_field_map!(WireErrorResponse, "body");
opt_str_field_map!(WireRetryError, "message");
opt_str_field_map!(WireCursor, "next");

#[derive(Default)]
struct WireToolContent {
    output: Option<Box<str>>,
    files: Vec<Attachment>,
}

seq_visitor!('de, WireToolContent, WireToolContent::default(), |seq| {
    let mut texts: Vec<String> = Vec::new();
    let mut files: Vec<Attachment> = Vec::new();
    while let Some(mut v) = seq.next_element::<Value>()? {
        match v["type"].as_str() {
            Some("text") => {
                if let Some(Value::String(t)) = v.as_object_mut().and_then(|m| m.remove("text")) {
                    texts.push(t);
                }
            }
            None | Some("file") => {
                if let Some(f) = parse_attachment(&v) { files.push(f); }
            }
            _ => {}
        }
    }
    files.shrink_to_fit();
    let output = match texts.len() {
        0 => None,
        1 => texts.pop().map(String::into_boxed_str),
        _ => Some(texts.join("\n").into_boxed_str()),
    };
    Ok(WireToolContent { output, files })
});

#[derive(Default)]
struct WireToolError(Option<Box<str>>);

impl<'de> de::Deserialize<'de> for WireToolError {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireToolError;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("tool error") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireToolError(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireToolError(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireToolError(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(WireToolError(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(WireToolError(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(WireToolError(None)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(WireToolError(Some(Box::from(v)))) }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(WireToolError(Some(v.into_boxed_str()))) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(WireToolError(None)) }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut msg: Option<Box<str>> = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "message" { msg = map.next_value::<Atom<'de>>()?.into_boxed_str(); }
                    else { map.next_value::<IgnoredAny>()?; }
                }
                Ok(WireToolError(msg))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireToolState<'a> {
    status: Option<ToolStatus>,
    input_raw: Option<&'a RawValue>,
    metadata_raw: Option<&'a RawValue>,
    error: Option<Box<str>>,
    content: WireToolContent,
}

map_visitor!('de, WireToolState<'de>, WireToolState::default(), |map| {
    let mut out = WireToolState::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "status" => out.status = Some(super::tool_status_str(map.next_value::<Atom<'de>>()?.as_str().unwrap_or(""))),
            "input" => out.input_raw = Some(map.next_value::<&'de RawValue>()?),
            "metadata" => out.metadata_raw = Some(map.next_value::<&'de RawValue>()?),
            "error" => out.error = map.next_value::<WireToolError>()?.0,
            "content" => out.content = map.next_value::<WireToolContent>()?,
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WirePartTime {
    created: Option<i64>,
    created_i: i64,
    completed: Option<i64>,
    ran: Option<i64>,
}

map_visitor!('de, WirePartTime, WirePartTime::default(), |map| {
    let mut out = WirePartTime::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "created" => {
                let a = map.next_value::<Atom<'de>>()?;
                out.created = a.as_i64();
                out.created_i = atom_i64_lossy(&a);
            }
            "completed" => out.completed = map.next_value::<Atom<'de>>()?.as_i64(),
            "ran" => out.ran = map.next_value::<Atom<'de>>()?.as_i64(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

struct PartItem(Option<(Part, Option<TextPhase>)>);

map_visitor!('de, PartItem, PartItem(None), |map| {
    let mut ty: Option<Cow<'de, str>> = None;
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut text: Option<String> = None;
    let mut time = WirePartTime::default();
    let mut phase: Option<TextPhase> = None;
    let mut state: Option<WireToolState<'de>> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = atom_into_cow(map.next_value::<Atom<'de>>()?),
            "id" => id = map.next_value::<Atom<'de>>()?.into_string(),
            "name" => name = map.next_value::<Atom<'de>>()?.into_string(),
            "text" => text = map.next_value::<Atom<'de>>()?.into_string(),
            "time" => time = map.next_value::<WirePartTime>()?,
            "native" => {
                if ty.as_deref() == Some("reasoning") || ty.as_deref() == Some("tool") {
                    map.next_value::<IgnoredAny>()?;
                } else {
                    phase = map.next_value::<WirePartNative>()?.0;
                }
            }
            "state" => {
                if matches!(ty.as_deref(), Some("text" | "reasoning")) {
                    map.next_value::<IgnoredAny>()?;
                } else {
                    state = Some(map.next_value::<WireToolState<'de>>()?);
                }
            }
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    match ty.as_deref() {
        Some("text") => Ok(PartItem(Some((Part::Text { text: ProseText::live(text.unwrap_or_default()) }, phase)))),
        Some("reasoning") => {
            let completed = OptTimestamp::from_option(time.completed);
            let raw = text.unwrap_or_default();
            let text = if completed.is_some() { ReasoningText::settled(&raw) } else { ReasoningText::live(raw) };
            Ok(PartItem(Some((Part::Reasoning { text, started: time.created_i, completed }, None))))
        }
        Some("tool") => {
            let id = id.unwrap_or_default();
            let name = name.unwrap_or_default();
            let st = state.unwrap_or_default();
            let status = st.status.unwrap_or(ToolStatus::Pending);
            let input_str = st.input_raw.map_or("null", RawValue::get);
            let meta_str = st.metadata_raw.map_or("null", RawValue::get);
            let ran = time.ran.or(time.created);
            let settled = matches!(status, ToolStatus::Completed | ToolStatus::Error);
            let payload = ToolPayload::from_preview_settled(&name, input_str, meta_str, st.content.output, None, st.error, ran, settled);
            Ok(PartItem(Some((Part::tool(id, &name, status, st.content.files, payload), None))))
        }
        _ => Ok(PartItem(None)),
    }
});

struct AssistantContent(Vec<Part>, Vec<(usize, TextPhase)>);

seq_visitor!('de, AssistantContent, AssistantContent(Vec::new(), Vec::new()), |seq| {
    let mut parts = Vec::new();
    let mut phases = Vec::new();
    while let Some(PartItem(item)) = seq.next_element()? {
        if let Some((part, phase)) = item {
            if let Some(p) = phase { phases.push((parts.len(), p)); }
            parts.push(part);
        }
    }
    phases.shrink_to_fit();
    Ok(AssistantContent(parts, phases))
});

#[derive(Default)]
struct WireEnvTime {
    present: bool,
    created: Option<i64>,
    created_f64: Option<f64>,
    completed: Option<i64>,
    first_token: Option<i64>,
    streamed: Option<i64>,
}

impl WireEnvTime {
    #[inline]
    fn created_i(&self) -> i64 {
        self.created.or_else(|| self.created_f64.map(|f| f as i64)).unwrap_or(0)
    }

    fn into_value(self) -> Value {
        let mut m = Map::new();
        if let Some(c) = self.created { m.insert("created".into(), Value::from(c)); }
        else if let Some(f) = self.created_f64 { m.insert("created".into(), Number::from_f64(f).map_or(Value::Null, Value::Number)); }
        if let Some(c) = self.completed { m.insert("completed".into(), Value::from(c)); }
        if let Some(f) = self.first_token { m.insert("firstToken".into(), Value::from(f)); }
        if let Some(s) = self.streamed { m.insert("streamed".into(), Value::from(s)); }
        Value::Object(m)
    }
}

map_visitor!('de, WireEnvTime, WireEnvTime::default(), |map| {
    let mut out = WireEnvTime { present: true, ..WireEnvTime::default() };
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "created" => {
                let a = map.next_value::<Atom<'de>>()?;
                out.created = a.as_i64();
                out.created_f64 = if out.created.is_none() { atom_f64(&a) } else { None };
            }
            "completed" => out.completed = map.next_value::<Atom<'de>>()?.as_i64(),
            "firstToken" => out.first_token = map.next_value::<Atom<'de>>()?.as_i64(),
            "streamed" => out.streamed = map.next_value::<Atom<'de>>()?.as_i64(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireTokenCache { read: u64, write: u64 }

map_visitor!('de, WireTokenCache, WireTokenCache::default(), |map| {
    let mut out = WireTokenCache::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "read" => out.read = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "write" => out.write = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireTokens(Option<Tokens>);

map_visitor!('de, WireTokens, WireTokens(None), |map| {
    let mut out = Tokens::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "input" => out.input = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "output" => out.output = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "reasoning" => out.reasoning = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "cache" => {
                let c = map.next_value::<WireTokenCache>()?;
                out.cache_read = c.read;
                out.cache_write = c.write;
            }
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireTokens(Some(out)))
});

#[derive(Default)]
struct WireModel(Option<ModelRef>);

map_visitor!('de, WireModel, WireModel(None), |map| {
    let mut out = ModelRef::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => out.id = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            "providerID" => out.provider = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            "variant" => out.variant = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireModel(Some(out)))
});

#[derive(Default)]
struct WireStringList(Vec<String>);

seq_visitor!('de, WireStringList, WireStringList(Vec::new()), |seq| {
    let mut out = Vec::new();
    while let Some(a) = seq.next_element::<Atom<'de>>()? {
        if let Some(s) = a.into_string() { out.push(s); }
    }
    out.shrink_to_fit();
    Ok(WireStringList(out))
});

#[derive(Default)]
struct WireSnapshotFiles(Vec<String>);

map_visitor!('de, WireSnapshotFiles, WireSnapshotFiles(Vec::new()), |map| {
    let mut files = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "files" { files = map.next_value::<WireStringList>()?.0; }
        else { map.next_value::<IgnoredAny>()?; }
    }
    Ok(WireSnapshotFiles(files))
});

#[derive(Default)]
struct WireEnvError {
    kind: String,
    message: Option<String>,
    status: Option<u16>,
    retry_after_ms: Option<i64>,
    body: Option<String>,
}

#[derive(Default)]
struct WireOptEnvError(Option<WireEnvError>);

map_visitor!('de, WireOptEnvError, WireOptEnvError(None), |map| {
    let mut out = WireEnvError::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => out.kind = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            "message" => out.message = map.next_value::<Atom<'de>>()?.into_string(),
            "status" => out.status = map.next_value::<Atom<'de>>()?.as_u64().filter(|n| (100..=599).contains(n)).map(|n| n as u16),
            "retryAfterMs" => {
                let a = map.next_value::<Atom<'de>>()?;
                out.retry_after_ms = a.as_i64().or_else(|| atom_f64(&a).filter(|x| x.is_finite() && *x >= 0.0).map(|x| x as i64));
            }
            "response" => out.body = map.next_value::<WireErrorResponse>()?.0,
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireOptEnvError(Some(out)))
});

#[derive(Default)]
struct WireRetry(Option<Retry>);

map_visitor!('de, WireRetry, WireRetry(None), |map| {
    let mut attempt: Option<u64> = None;
    let mut at: i64 = 0;
    let mut message = String::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "attempt" => attempt = map.next_value::<Atom<'de>>()?.as_u64(),
            "at" => {
                let a = map.next_value::<Atom<'de>>()?;
                at = a.as_i64().or_else(|| atom_f64(&a).filter(|f| f.is_finite()).map(|f| f.round() as i64)).unwrap_or(0);
            }
            "error" => message = map.next_value::<WireRetryError>()?.0.unwrap_or_default(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireRetry(attempt.map(|n| Retry { attempt: n as u32, at, message })))
});

struct ParsedEnvelope {
    stub: MessageStub,
    sort_created: i64,
    sort_id: Option<SharedStr>,
    message: Option<Message>,
}

struct OptEnvelope(Option<ParsedEnvelope>);

impl<'de> de::Deserialize<'de> for OptEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EnvVisitor)
    }
}

struct EnvVisitor;

impl<'de> Visitor<'de> for EnvVisitor {
    lenient_arms!(OptEnvelope, OptEnvelope(None));
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptEnvelope, A::Error> {
        drain_seq(seq)?;
        Ok(OptEnvelope(None))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptEnvelope, A::Error> {
        let mut ty: Option<Cow<'de, str>> = None;
        let mut id: Option<String> = None;
        let mut time = WireEnvTime::default();
        let mut cost = 0.0f64;
        let mut tokens: Option<Tokens> = None;
        let mut model: Option<ModelRef> = None;
        let mut agent: Option<Cow<'de, str>> = None;
        let mut changed: Vec<String> = Vec::new();
        let mut error: Option<WireEnvError> = None;
        let mut retry: Option<Retry> = None;
        let mut asst_content: Option<AssistantContent> = None;
        let mut comp_native = false;
        let mut extra: Option<Map<String, Value>> = None;

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match &*k {
                "type" => ty = atom_into_cow(map.next_value::<Atom<'de>>()?),
                "id" => id = map.next_value::<Atom<'de>>()?.into_string(),
                "time" => time = map.next_value::<WireEnvTime>()?,
                "cost" => cost = atom_f64(&map.next_value::<Atom<'de>>()?).unwrap_or(0.0),
                "tokens" => tokens = map.next_value::<WireTokens>()?.0,
                "model" => model = map.next_value::<WireModel>()?.0,
                "agent" => agent = atom_into_cow(map.next_value::<Atom<'de>>()?),
                "snapshot" => changed = map.next_value::<WireSnapshotFiles>()?.0,
                "error" => error = map.next_value::<WireOptEnvError>()?.0,
                "retry" => retry = map.next_value::<WireRetry>()?.0,
                "content" => asst_content = Some(map.next_value::<AssistantContent>()?),
                "native" => comp_native = map.next_value::<WireCompactionNative>()?.0,
                key => {
                    if ty.as_deref() == Some("assistant") {
                        map.next_value::<IgnoredAny>()?;
                    } else {
                        extra.get_or_insert_with(Map::new).insert(key.to_owned(), map.next_value::<Value>()?);
                    }
                }
            }
        }

        let kind = match ty.as_deref() {
            Some("assistant") => MessageStubKind::Assistant,
            Some("user" | "shell") => MessageStubKind::Prompt,
            _ => MessageStubKind::Other,
        };
        let sort_id = id.as_deref().map(SharedStr::new);
        let stub = MessageStub {
            id: sort_id.clone().unwrap_or_default(),
            kind,
            created: time.created.unwrap_or(0),
        };
        let sort_created = time.created_i();

        let message = match ty.as_deref() {
            None => None,
            Some("assistant") => {
                let (mut parts, text_phases) = asst_content
                    .map_or_else(|| (Vec::new(), Vec::new()), |AssistantContent(p, tp)| (p, tp));
                let completed = time.completed;
                if completed.is_some() {
                    for p in &mut parts {
                        match p {
                            Part::Text { text } => text.settle(),
                            Part::Reasoning { text, .. } => text.settle(),
                            Part::Tool(_) => {}
                        }
                    }
                }
                let (err_msg, failure) = match error {
                    Some(WireEnvError { kind, message: Some(msg), status, retry_after_ms, body }) => {
                        let copy = msg.clone();
                        (Some(copy), Some(StepError { kind, message: msg, status, retry_after_ms, body }))
                    }
                    _ => (None, None),
                };
                let mut cold = AssistantCold { text_phases, error: err_msg, failure, retry, changed, tokens_overflow: None };
                let packed_tokens = PackedTokens::pack_with_cold(tokens, &mut cold);
                let interned_model = model.filter(|m| !m.id.is_empty() || !m.provider.is_empty()).map(intern_model);
                let interned_agent = agent.as_deref().filter(|a| !a.is_empty()).map(intern_agent);
                Some(Message::Assistant(Assistant {
                    id: id.unwrap_or_default(),
                    completed: OptTimestamp::from_option(completed),
                    parts: parts.into(),
                    cost,
                    tokens: packed_tokens,
                    created: sort_created,
                    first_token: OptTimestamp::from_option(time.first_token),
                    streamed: OptTimestamp::from_option(time.streamed),
                    model: interned_model,
                    agent: interned_agent,
                    cold: Assistant::box_cold(cold),
                }))
            }
            Some(ty_str) => {
                let mut fields = extra.unwrap_or_default();
                fields.insert("type".into(), Value::String(ty_str.to_owned()));
                if let Some(id) = id { fields.insert("id".into(), Value::String(id)); }
                if time.present { fields.insert("time".into(), time.into_value()); }
                if let Some(a) = agent { fields.insert("agent".into(), Value::String(a.into_owned())); }
                if let Some(m) = model {
                    fields.insert("model".into(), json!({ "id": m.id, "providerID": m.provider, "variant": m.variant }));
                }
                if let Some(t) = tokens {
                    fields.insert("tokens".into(), json!({
                        "input": t.input, "output": t.output, "reasoning": t.reasoning,
                        "cache": { "read": t.cache_read, "write": t.cache_write },
                    }));
                }
                if let Some(e) = error {
                    let mut em = Map::new();
                    em.insert("type".into(), Value::String(e.kind));
                    if let Some(msg) = e.message { em.insert("message".into(), Value::String(msg)); }
                    fields.insert("error".into(), Value::Object(em));
                }
                if ty_str == "compaction" && comp_native {
                    fields.insert("native".into(), json!({ "messages": true }));
                }
                super::parse_message(&Value::Object(fields))
            }
        };

        Ok(OptEnvelope(Some(ParsedEnvelope { stub, sort_created, sort_id, message })))
    }
}

struct DataField(Vec<Message>, Vec<MessageStub>);

impl<'de> de::Deserialize<'de> for DataField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(DataField, DataField(Vec::new(), Vec::new()));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<DataField, A::Error> {
                let (m, s) = decode_data_seq(seq)?;
                Ok(DataField(m, s))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<DataField, A::Error> {
                let OptEnvelope(env) = EnvVisitor.visit_map(map)?;
                let mut messages = Vec::new();
                let mut stubs = Vec::new();
                if let Some(env) = env {
                    stubs.push(env.stub);
                    if let Some(m) = env.message { messages.push(m); }
                }
                Ok(DataField(messages, stubs))
            }
        }
        d.deserialize_any(V)
    }
}

struct PageVisitor;

impl<'de> Visitor<'de> for PageVisitor {
    type Value = WireMessagePage;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("message page JSON") }
    fn visit_unit<E: de::Error>(self) -> Result<WireMessagePage, E> { Ok(WireMessagePage::default()) }
    fn visit_none<E: de::Error>(self) -> Result<WireMessagePage, E> { Ok(WireMessagePage::default()) }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireMessagePage, A::Error> {
        let (messages, stubs) = decode_data_seq(seq)?;
        Ok(WireMessagePage { messages, stubs, next_cursor: None })
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireMessagePage, A::Error> {
        let mut page = WireMessagePage::default();
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match &*k {
                "data" => {
                    let DataField(messages, stubs) = map.next_value()?;
                    page.messages = messages;
                    page.stubs = stubs;
                }
                "cursor" => page.next_cursor = map.next_value::<WireCursor>()?.0,
                _ => { map.next_value::<IgnoredAny>()?; }
            }
        }
        Ok(page)
    }
}

fn decode_data_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(Vec<Message>, Vec<MessageStub>), A::Error> {
    let mut stubs = Vec::new();
    let mut items: Vec<(i64, Option<SharedStr>, Message)> = Vec::new();
    while let Some(OptEnvelope(env)) = seq.next_element()? {
        if let Some(env) = env {
            stubs.push(env.stub);
            if let Some(m) = env.message { items.push((env.sort_created, env.sort_id, m)); }
        } else {
            stubs.push(MessageStub { id: SharedStr::default(), kind: MessageStubKind::Other, created: 0 });
        }
    }
    stubs.shrink_to_fit();
    items.sort_by(|a, b| (a.0, a.1.as_deref()).cmp(&(b.0, b.1.as_deref())));
    let mut messages: Vec<Message> = items.into_iter().map(|(_, _, m)| m).collect();
    let last = messages.len().saturating_sub(1);
    for (idx, m) in messages.iter_mut().enumerate() {
        if idx < last && let Message::User { text, .. } = m {
            text.settle();
        }
    }
    messages.shrink_to_fit();
    Ok((messages, stubs))
}

/// Streaming fixture loader: parses a fixture JSON object's `"messages"` map (`session_id -> [...]`)
/// directly into [`Message`] vectors (with lazy [`ToolPayload`] and `native.*` skipping) without
/// building intermediate `serde_json::Value` trees for message transcripts, returning the remaining
/// top-level fields as a [`Value::Object`].
pub type FixtureMessages = Vec<(String, Vec<Message>)>;

pub fn parse_fixture_json(src: &str) -> Result<(Value, FixtureMessages), serde_json::Error> {
    struct MessagesMap(Vec<(String, Vec<Message>)>);

    impl<'de> de::Deserialize<'de> for MessagesMap {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MessagesMap;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("fixture messages map or null") }
                fn visit_unit<E: de::Error>(self) -> Result<MessagesMap, E> { Ok(MessagesMap(Vec::new())) }
                fn visit_none<E: de::Error>(self) -> Result<MessagesMap, E> { Ok(MessagesMap(Vec::new())) }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<MessagesMap, A::Error> {
                    let mut out = Vec::new();
                    while let Some(id) = map.next_key::<String>()? {
                        let DataField(msgs, _) = map.next_value()?;
                        out.push((id, msgs));
                    }
                    Ok(MessagesMap(out))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct FixtureVisitor;

    impl<'de> Visitor<'de> for FixtureVisitor {
        type Value = (Value, Vec<(String, Vec<Message>)>);
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("fixture JSON object") }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rest = Map::new();
            let mut transcripts = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                if key == "messages" { transcripts = map.next_value::<MessagesMap>()?.0; }
                else { rest.insert(key, map.next_value::<Value>()?); }
            }
            Ok((Value::Object(rest), transcripts))
        }
    }

    crate::json::parse_utf8_with(src.as_bytes(), |clean| {
        let mut de = serde_json::Deserializer::from_str(clean);
        let fixture = de.deserialize_map(FixtureVisitor)?;
        de.end()?;
        Ok(fixture)
    })
}
