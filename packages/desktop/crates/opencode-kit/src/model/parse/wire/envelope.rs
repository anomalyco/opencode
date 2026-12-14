use std::borrow::Cow;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

use super::super::lenient::{Atom, KeyStr, WireCompactionNative, drain_seq, lenient_arms};
use super::fields::{
    WireEnvError, WireEnvTime, WireModel, WireOptEnvError, WireRetry, WireSnapshotFiles, WireTokens,
};
use super::part::AssistantContent;
use super::{MessageStub, MessageStubKind, atom_f64, atom_into_cow};
use crate::model::{
    Assistant, AssistantCold, Message, ModelRef, OptTimestamp, PackedTokens, Part, Retry, SharedStr,
    StepError, Tokens, intern_agent, intern_model,
};

pub(super) struct ParsedEnvelope {
    pub(super) stub: MessageStub,
    pub(super) sort_created: i64,
    pub(super) sort_id: Option<SharedStr>,
    pub(super) message: Option<Message>,
}

pub(super) struct OptEnvelope(pub(super) Option<ParsedEnvelope>);

impl<'de> de::Deserialize<'de> for OptEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EnvVisitor)
    }
}

pub(super) struct EnvVisitor;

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
            Some("synthetic") if extra.as_ref().is_some_and(|fields|
                fields.get("metadata").is_some_and(|m| m["notice"] == "side-thread")
            ) => MessageStubKind::SideThread,
            Some("assistant") => MessageStubKind::Assistant,
            Some("user" | "shell") => MessageStubKind::Prompt,
            _ => MessageStubKind::Other,
        };
        let sort_id = id.as_deref().map(SharedStr::new);
        let sort_created = time.created_i();
        let stub = MessageStub {
            id: sort_id.clone().unwrap_or_default(),
            kind,
            created: sort_created,
        };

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
                super::super::parse_message(&Value::Object(fields))
            }
        };

        Ok(OptEnvelope(Some(ParsedEnvelope { stub, sort_created, sort_id, message })))
    }
}
