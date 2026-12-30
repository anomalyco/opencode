use std::borrow::Cow;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json, value::RawValue};

use super::super::lenient::{Atom, KeyStr, WireCompactionNative, drain_seq, lenient_arms};
use super::fields::{
    WireEnvError, WireEnvTime, WireMentionHolderSeq, WireMentionSpan, WireMetaAttachment,
    WireModel, WireOptEnvError, WireRetry, WireSnapshotFiles, WireTokens, WireUserMetadata,
};
use super::part::AssistantContent;
use super::{MessageStub, MessageStubKind, atom_f64, atom_into_cow};
use crate::mention::{WireFileMentionRef, WireMetaAttachmentRef, WireSpanRef};
use crate::model::attachment::{WireFileFields, WireFileSeq, record_user_files_from_wire};
use crate::model::{
    Assistant, AssistantCold, Compaction, CompactionStatus, Message, ModelRef, OptTimestamp,
    PackedTokens, Part, ProseText, Retry, SharedStr, StepError, Tokens, forget_inbox_payload,
    intern_agent, intern_model, set_user_comments, set_user_created_pair,
};

pub(super) struct ParsedEnvelope {
    pub(super) stub: MessageStub,
    pub(super) sort_created: i64,
    pub(super) sort_id: Option<SharedStr>,
    pub(super) message: Option<Message>,
}

pub(super) struct OptEnvelope(pub(super) Option<ParsedEnvelope>);

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::large_enum_variant)]
pub(super) enum RawEnvelope {
    Ready(Option<ParsedEnvelope>),
    DeferredUser,
}

impl<'de> de::Deserialize<'de> for OptEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EnvVisitor)
    }
}

pub(super) struct EnvVisitor;

pub(super) fn parse_envelope_str(clean: &str) -> Result<OptEnvelope, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(clean);
    let env = de.deserialize_any(EnvVisitor)?;
    de.end()?;
    Ok(env)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn parse_envelope_parallel(clean: &str) -> Result<RawEnvelope, serde_json::Error> {
    struct DeferUserVisitor;
    impl<'de> Visitor<'de> for DeferUserVisitor {
        lenient_arms!(RawEnvelope, RawEnvelope::Ready(None));
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<RawEnvelope, A::Error> {
            drain_seq(seq)?;
            Ok(RawEnvelope::Ready(None))
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RawEnvelope, A::Error> {
            match visit_env_map(map, true)? {
                Some(opt) => Ok(RawEnvelope::Ready(Some(opt))),
                None => Ok(RawEnvelope::DeferredUser),
            }
        }
    }
    let mut de = serde_json::Deserializer::from_str(clean);
    let env = de.deserialize_any(DeferUserVisitor)?;
    de.end()?;
    Ok(env)
}

impl<'de> Visitor<'de> for EnvVisitor {
    lenient_arms!(OptEnvelope, OptEnvelope(None));
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptEnvelope, A::Error> {
        drain_seq(seq)?;
        Ok(OptEnvelope(None))
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptEnvelope, A::Error> {
        Ok(OptEnvelope(visit_env_map(map, false)?))
    }
}

/// Returns `Ok(None)` solely when `defer_user` is `true` and the winning `"type"` is `"user"`.
fn visit_env_map<'de, A: MapAccess<'de>>(
    mut map: A,
    defer_user: bool,
) -> Result<Option<ParsedEnvelope>, A::Error> {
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
        let mut text: Option<String> = None;
        let mut status: Option<Cow<'de, str>> = None;
        let mut reason: Option<Cow<'de, str>> = None;
        let mut summary: Option<String> = None;
        let mut user_files: Option<Vec<WireFileFields<'de>>> = None;
        let mut user_agents: Option<Vec<WireMentionSpan<'de>>> = None;
        let mut user_skills: Option<Vec<WireMentionSpan<'de>>> = None;
        let mut metadata_raw: Option<&'de RawValue> = None;
        let mut extra_raw: Vec<(Cow<'de, str>, &'de RawValue)> = Vec::new();

        // Retain all fields across the whole map regardless of `"type"` position or duplicate
        // `"type"` keys so the last `"type"` wins identically to `serde_json::Value` (`IndexMap`),
        // without allocating `Value` DOMs for `assistant`, `user`, or `compaction` messages.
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
                "text" => text = map.next_value::<Atom<'de>>()?.into_string(),
                "status" => status = atom_into_cow(map.next_value::<Atom<'de>>()?),
                "reason" => reason = atom_into_cow(map.next_value::<Atom<'de>>()?),
                "summary" => summary = map.next_value::<Atom<'de>>()?.into_string(),
                "files" => user_files = map.next_value::<WireFileSeq<'de>>()?.0,
                "agents" => user_agents = map.next_value::<WireMentionHolderSeq<'de>>()?.0,
                "skills" => user_skills = map.next_value::<WireMentionHolderSeq<'de>>()?.0,
                "metadata" => metadata_raw = Some(map.next_value::<&'de RawValue>()?),
                _ => extra_raw.push((k.0, map.next_value::<&'de RawValue>()?)),
            }
        }

        if defer_user && ty.as_deref() == Some("user") {
            // Validate `metadata` eagerly (pure, zero global writes) so parallel callers see
            // every possible user-envelope parse error before hydrating any `"user"` message.
            if let Some(raw) = metadata_raw {
                let _ = serde_json::from_str::<WireUserMetadata<'de>>(raw.get())
                    .map_err(de::Error::custom)?;
            }
            return Ok(None);
        }
        let kind = match ty.as_deref() {
            Some("assistant") => MessageStubKind::Assistant,
            Some("user" | "shell") => MessageStubKind::Prompt,
            _ => MessageStubKind::Other,
        };
        let sort_id = id.as_deref().map(SharedStr::new);
        let sort_created = time.created_i();
        let mut stub = MessageStub {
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
                let mut cold = AssistantCold {
                    text_phases,
                    error: err_msg,
                    failure,
                    retry,
                    changed,
                    tokens_overflow: None,
                };
                let packed_tokens = PackedTokens::pack_with_cold(tokens, &mut cold);
                let interned_model = model
                    .filter(|m| !m.id.is_empty() || !m.provider.is_empty())
                    .map(intern_model);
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
            Some("user") => {
                let meta = match metadata_raw {
                    Some(raw) => serde_json::from_str::<WireUserMetadata<'de>>(raw.get())
                        .map_err(de::Error::custom)?,
                    None => WireUserMetadata::default(),
                };
                Some(hydrate_user_message(
                    id.unwrap_or_default(),
                    text.unwrap_or_default(),
                    &time,
                    user_files,
                    user_agents,
                    user_skills,
                    meta,
                ))
            }
            Some("compaction") => Some(Message::Compaction(Compaction {
                id: id.unwrap_or_default(),
                status: match status.as_deref() {
                    Some("completed") => CompactionStatus::Completed,
                    Some("failed") => CompactionStatus::Failed,
                    _ => CompactionStatus::Running,
                },
                manual: reason.as_deref() == Some("manual"),
                summary: summary.unwrap_or_default(),
                tokens,
                native: comp_native,
                error: error.map(|e| (e.kind, e.message.unwrap_or_default())),
                created: sort_created,
            })),
            Some(ty_str) => {
                let mut fields = Map::with_capacity(extra_raw.len() + 8);
                for (k, raw) in extra_raw {
                    let v = serde_json::from_str::<Value>(raw.get()).map_err(de::Error::custom)?;
                    fields.insert(k.into_owned(), v);
                }
                if let Some(raw) = metadata_raw {
                    let v = serde_json::from_str::<Value>(raw.get()).map_err(de::Error::custom)?;
                    if ty_str == "synthetic" && v["notice"] == "side-thread" {
                        stub.kind = MessageStubKind::SideThread;
                    }
                    fields.insert("metadata".into(), v);
                }
                fields.insert("type".into(), Value::String(ty_str.to_owned()));
                if let Some(id) = id {
                    fields.insert("id".into(), Value::String(id));
                }
                if time.present {
                    fields.insert("time".into(), time.into_value());
                }
                if let Some(t) = text {
                    fields.insert("text".into(), Value::String(t));
                }
                if let Some(st) = status {
                    fields.insert("status".into(), Value::String(st.into_owned()));
                }
                if let Some(r) = reason {
                    fields.insert("reason".into(), Value::String(r.into_owned()));
                }
                if let Some(sum) = summary {
                    fields.insert("summary".into(), Value::String(sum));
                }
                if let Some(a) = agent {
                    fields.insert("agent".into(), Value::String(a.into_owned()));
                }
                if let Some(m) = model {
                    fields.insert(
                        "model".into(),
                        json!({ "id": m.id, "providerID": m.provider, "variant": m.variant }),
                    );
                }
                if let Some(t) = tokens {
                    fields.insert(
                        "tokens".into(),
                        json!({
                            "input": t.input,
                            "output": t.output,
                            "reasoning": t.reasoning,
                            "cache": { "read": t.cache_read, "write": t.cache_write },
                        }),
                    );
                }
                if let Some(e) = error {
                    let mut em = Map::new();
                    em.insert("type".into(), Value::String(e.kind));
                    if let Some(msg) = e.message {
                        em.insert("message".into(), Value::String(msg));
                    }
                    if let Some(status) = e.status {
                        em.insert("status".into(), Value::from(status));
                    }
                    if let Some(retry_after_ms) = e.retry_after_ms {
                        em.insert("retryAfterMs".into(), Value::from(retry_after_ms));
                    }
                    if let Some(body) = e.body {
                        em.insert("response".into(), json!({ "body": body }));
                    }
                    fields.insert("error".into(), Value::Object(em));
                }
                super::super::parse_message(&Value::Object(fields))
            }
        };

        Ok(Some(ParsedEnvelope { stub, sort_created, sort_id, message }))
}

fn hydrate_user_message<'de>(
    id: String,
    text: String,
    time: &WireEnvTime,
    user_files: Option<Vec<WireFileFields<'de>>>,
    user_agents: Option<Vec<WireMentionSpan<'de>>>,
    user_skills: Option<Vec<WireMentionSpan<'de>>>,
    meta: WireUserMetadata<'de>,
) -> Message {
    forget_inbox_payload(&id);
    if let Some(files) = user_files.as_deref() {
        record_user_files_from_wire(&id, files);
    }

    let meta_att_spans: Vec<Vec<WireSpanRef<'_>>> = meta
        .attachments
        .as_deref()
        .map(|list| {
            list.iter()
                .map(|a: &WireMetaAttachment<'_>| a.mentions.iter().map(WireMentionSpan::as_ref).collect())
                .collect()
        })
        .unwrap_or_default();
    let meta_att_refs: Vec<WireMetaAttachmentRef<'_>> = meta
        .attachments
        .as_deref()
        .map(|list| {
            list.iter()
                .zip(meta_att_spans.iter())
                .map(|(a, spans)| WireMetaAttachmentRef {
                    name: a.name.as_deref(),
                    mime: a.mime.as_deref(),
                    path: a.path.as_deref(),
                    mentions: spans.as_slice(),
                })
                .collect()
        })
        .unwrap_or_default();

    let path_refs = meta
        .attachments
        .as_ref()
        .map(|_| crate::mention::path_attachments_from_wire(&meta_att_refs));

    let (text, aligned) = match (meta.display_text, meta.comments) {
        (Some(display), Some(comments)) => {
            let refs = path_refs.as_deref().unwrap_or(&[]);
            if comments.is_empty() && refs.is_empty() {
                (text, true)
            } else {
                let ref_lines: Vec<String> = refs
                    .iter()
                    .map(|r| format!("Attached file: `{}`", r.path))
                    .collect();
                let typed = [false, true]
                    .into_iter()
                    .find_map(|legacy| crate::quote::typed_text(&text, &ref_lines, &comments, legacy))
                    .map(str::to_owned);
                set_user_comments(&id, comments);
                match typed {
                    Some(typed) => (typed, true),
                    None => (display, false),
                }
            }
        }
        (None, Some(comments)) if !comments.is_empty() => {
            let text = crate::prompt::strip_command_context(&text, &comments).to_owned();
            set_user_comments(&id, comments);
            (text, true)
        }
        _ => (text, true),
    };

    if !aligned {
        crate::mention::set_user_mentions(&id, Vec::new());
    } else if user_agents.is_some()
        || user_skills.is_some()
        || user_files.is_some()
        || meta.attachments.is_some()
        || !meta.catalog.is_empty()
    {
        let mut mentions = crate::mention::parse_from_wire(
            &text,
            user_agents.as_deref().into_iter().flatten().map(WireMentionSpan::as_ref),
            user_skills.as_deref().into_iter().flatten().map(WireMentionSpan::as_ref),
            user_files.as_deref().into_iter().flatten().map(|f| WireFileMentionRef {
                mime: f.mime.as_deref(),
                uri: f.uri.as_deref(),
                name: f.name.as_deref(),
                span: WireSpanRef {
                    start: f.mention_start,
                    end: f.mention_end,
                    text: f.mention_text.as_deref(),
                },
            }),
            &meta_att_refs,
        );
        mentions.extend(meta.catalog.into_iter().filter_map(|m| m.recorded(&text)));
        crate::mention::set_user_mentions(&id, mentions);
    }
    if let Some(items) = path_refs {
        crate::mention::set_user_path_attachments(&id, items);
    }
    // `model` and `mention` timestamps share one `USER_CREATED_STORE` entry with independent slots.
    set_user_created_pair(&id, time.created, time.created_opt());

    Message::User { text: ProseText::live(text), id }
}
