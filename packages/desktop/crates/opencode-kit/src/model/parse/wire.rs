//! Single-pass streaming lenient JSON wire decoder for `/api/session/:id/message` pages,
//! single-message reads (`/api/session/:id/message/:msg`), and fixture transcripts.
//!
//! Avoids building intermediate `serde_json::Value` trees for message bodies and tool payloads:
//! - Discarded encrypted `native.*` reasoning signatures (`interactionSignature`,
//!   `reasoningEncryptedContent`, `signature`), non-`phase` `native.*` text fields, and compacted
//!   `native.messages` histories are skipped on the first and only lex pass via `IgnoredAny` with
//!   zero heap allocations.
//! - Tool `state.input` and `state.metadata` are borrowed once at the leaf boundary into
//!   [`ToolPayload`], with header scalars, `"output"` splicing, and `<= 10` flattened Code Mode
//!   summaries extracted in a single streaming pass.

use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json, value::RawValue};

use super::lenient::{
    Atom, KeyStr, WireCompactionNative, WirePartNative, drain_seq, lenient_arms, map_visitor,
    seq_visitor,
};
use crate::model::{
    Attachment, Message, OptTimestamp, Part, ReasoningText, TextPhase, ToolPayload, ToolStatus, i,
    parse_attachment,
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
    pub id: String,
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
                if let Some(f) = parse_attachment(&v) {
                    files.push(f);
                }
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
            "status" => {
                out.status = Some(super::tool_status_str(
                    map.next_value::<Atom<'de>>()?.as_str().unwrap_or(""),
                ));
            }
            "input" => out.input_raw = Some(map.next_value::<&'de RawValue>()?),
            "metadata" => out.metadata_raw = Some(map.next_value::<&'de RawValue>()?),
            "error" => {
                let v = map.next_value::<Value>()?;
                out.error = v["message"].as_str().or_else(|| v.as_str()).map(Box::from);
            }
            "content" => out.content = map.next_value::<WireToolContent>()?,
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

struct PartItem(Option<(Part, Option<TextPhase>)>);

map_visitor!('de, PartItem, PartItem(None), |map| {
    let mut ty: Option<String> = None;
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut text: Option<String> = None;
    let mut time = Value::Null;
    let mut phase: Option<TextPhase> = None;
    let mut state: Option<WireToolState<'de>> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<Atom<'de>>()?.into_string(),
            "id" => id = map.next_value::<Atom<'de>>()?.into_string(),
            "name" => name = map.next_value::<Atom<'de>>()?.into_string(),
            "text" => text = map.next_value::<Atom<'de>>()?.into_string(),
            "time" => time = map.next_value::<Value>()?,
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
        Some("text") => Ok(PartItem(Some((Part::Text { text: text.unwrap_or_default() }, phase)))),
        Some("reasoning") => {
            let completed = OptTimestamp::from_option(time["completed"].as_i64());
            let raw = text.unwrap_or_default();
            let text = if completed.is_some() {
                ReasoningText::settled(&raw)
            } else {
                ReasoningText::live(raw)
            };
            Ok(PartItem(Some((
                Part::Reasoning {
                    text,
                    started: i(&time["created"]),
                    completed,
                },
                None,
            ))))
        }
        Some("tool") => {
            let id = id.unwrap_or_default();
            let name = name.unwrap_or_default();
            let st = state.unwrap_or_default();
            let status = st.status.unwrap_or(ToolStatus::Pending);
            let input_str = st.input_raw.map_or("null", RawValue::get);
            let meta_str = st.metadata_raw.map_or("null", RawValue::get);
            let ran = time["ran"].as_i64().or_else(|| time["created"].as_i64());
            let settled = matches!(status, ToolStatus::Completed | ToolStatus::Error);
            let payload = ToolPayload::from_preview_settled(
                &name,
                input_str,
                meta_str,
                st.content.output,
                None,
                st.error,
                ran,
                settled,
            );
            Ok(PartItem(Some((
                Part::tool(id, &name, status, st.content.files, payload),
                None,
            ))))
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
            if let Some(p) = phase {
                phases.push((parts.len(), p));
            }
            parts.push(part);
        }
    }
    phases.shrink_to_fit();
    Ok(AssistantContent(parts, phases))
});

struct ParsedEnvelope {
    stub: MessageStub,
    sort_created: i64,
    sort_id: Option<String>,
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
        let mut asst_content: Option<AssistantContent> = None;
        let mut comp_native = false;
        let mut fields: Map<String, Value> = Map::new();

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match &*k {
                "content" => asst_content = Some(map.next_value::<AssistantContent>()?),
                "native" => comp_native = map.next_value::<WireCompactionNative>()?.0,
                key => {
                    fields.insert(key.to_owned(), map.next_value::<Value>()?);
                }
            }
        }

        let mut m = Value::Object(fields);
        let ty_opt = m["type"].as_str();
        let kind = match ty_opt {
            Some("assistant") => MessageStubKind::Assistant,
            Some("user" | "shell") => MessageStubKind::Prompt,
            _ => MessageStubKind::Other,
        };
        let sort_id = m["id"].as_str().map(str::to_owned);
        let stub = MessageStub {
            id: sort_id.clone().unwrap_or_default(),
            kind,
            created: m["time"]["created"].as_i64().unwrap_or(0),
        };
        let sort_created = i(&m["time"]["created"]);

        let message = match ty_opt {
            None => None,
            Some("assistant") => {
                let (parts, text_phases) =
                    asst_content.map_or_else(|| (Vec::new(), Vec::new()), |AssistantContent(p, tp)| (p, tp));
                Some(Message::Assistant(super::assistant_of(&m, parts, text_phases)))
            }
            Some("compaction") => {
                if comp_native && let Some(obj) = m.as_object_mut() {
                    obj.insert("native".into(), json!({ "messages": true }));
                }
                super::parse_message(&m)
            }
            Some(_) => super::parse_message(&m),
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
                    if let Some(m) = env.message {
                        messages.push(m);
                    }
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

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("message page JSON")
    }

    fn visit_unit<E: de::Error>(self) -> Result<WireMessagePage, E> {
        Ok(WireMessagePage::default())
    }

    fn visit_none<E: de::Error>(self) -> Result<WireMessagePage, E> {
        Ok(WireMessagePage::default())
    }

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
                "cursor" => {
                    page.next_cursor = map.next_value::<Value>()?["next"].as_str().map(str::to_owned);
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(page)
    }
}

fn decode_data_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(Vec<Message>, Vec<MessageStub>), A::Error> {
    let mut stubs = Vec::new();
    let mut items: Vec<(i64, Option<String>, Message)> = Vec::new();
    while let Some(OptEnvelope(env)) = seq.next_element()? {
        if let Some(env) = env {
            stubs.push(env.stub);
            if let Some(m) = env.message {
                items.push((env.sort_created, env.sort_id, m));
            }
        } else {
            stubs.push(MessageStub { id: String::new(), kind: MessageStubKind::Other, created: 0 });
        }
    }
    stubs.shrink_to_fit();
    items.sort_by(|a, b| (a.0, a.1.as_deref()).cmp(&(b.0, b.1.as_deref())));
    let mut messages: Vec<Message> = items.into_iter().map(|(_, _, m)| m).collect();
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
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("fixture messages map or null")
                }
                fn visit_unit<E: de::Error>(self) -> Result<MessagesMap, E> {
                    Ok(MessagesMap(Vec::new()))
                }
                fn visit_none<E: de::Error>(self) -> Result<MessagesMap, E> {
                    Ok(MessagesMap(Vec::new()))
                }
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

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("fixture JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rest = Map::new();
            let mut transcripts = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                if key == "messages" {
                    transcripts = map.next_value::<MessagesMap>()?.0;
                } else {
                    rest.insert(key, map.next_value::<Value>()?);
                }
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