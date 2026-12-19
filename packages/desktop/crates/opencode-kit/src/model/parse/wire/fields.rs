use serde::de::IgnoredAny;
use serde_json::{Map, Number, Value};

use super::super::lenient::{Atom, KeyStr, map_visitor, seq_visitor};
use super::{WireErrorResponse, WireRetryError, atom_f64};
use crate::model::{ModelRef, Retry, Tokens};

#[derive(Default)]
pub(super) struct WireEnvTime {
    pub(super) present: bool,
    pub(super) created: Option<i64>,
    created_f64: Option<f64>,
    pub(super) completed: Option<i64>,
    pub(super) first_token: Option<i64>,
    pub(super) streamed: Option<i64>,
}

impl WireEnvTime {
    #[inline]
    pub(super) fn created_opt(&self) -> Option<i64> {
        self.created.or_else(|| self.created_f64.map(|f| f as i64))
    }

    #[inline]
    pub(super) fn created_i(&self) -> i64 {
        self.created_opt().unwrap_or(0)
    }

    pub(super) fn into_value(self) -> Value {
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
pub(super) struct WireTokens(pub(super) Option<Tokens>);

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
pub(super) struct WireModel(pub(super) Option<ModelRef>);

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
pub(super) struct WireSnapshotFiles(pub(super) Vec<String>);

map_visitor!('de, WireSnapshotFiles, WireSnapshotFiles(Vec::new()), |map| {
    let mut files = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "files" { files = map.next_value::<WireStringList>()?.0; }
        else { map.next_value::<IgnoredAny>()?; }
    }
    Ok(WireSnapshotFiles(files))
});

#[derive(Default)]
pub(super) struct WireEnvError {
    pub(super) kind: String,
    pub(super) message: Option<String>,
    pub(super) status: Option<u16>,
    pub(super) retry_after_ms: Option<i64>,
    pub(super) body: Option<String>,
}

#[derive(Default)]
pub(super) struct WireOptEnvError(pub(super) Option<WireEnvError>);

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
pub(super) struct WireRetry(pub(super) Option<Retry>);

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

#[derive(Default)]
pub(super) struct WireMentionSpan<'de> {
    pub(super) start: Option<u64>,
    pub(super) end: Option<u64>,
    pub(super) text: Option<std::borrow::Cow<'de, str>>,
}

impl WireMentionSpan<'_> {
    #[inline]
    pub(super) fn as_ref(&self) -> crate::mention::WireSpanRef<'_> {
        crate::mention::WireSpanRef {
            start: self.start,
            end: self.end,
            text: self.text.as_deref(),
        }
    }
}

struct WireOptMentionSpan<'de>(Option<WireMentionSpan<'de>>);

map_visitor!('de, WireOptMentionSpan<'de>, WireOptMentionSpan(None), |map| {
    let mut out = WireMentionSpan::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "start" => out.start = map.next_value::<Atom<'de>>()?.as_u64(),
            "end" => out.end = map.next_value::<Atom<'de>>()?.as_u64(),
            "text" => out.text = map.next_value::<Atom<'de>>()?.into_cow(),
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(WireOptMentionSpan(Some(out)))
});

struct WireMentionHolder<'de>(Option<WireMentionSpan<'de>>);

map_visitor!('de, WireMentionHolder<'de>, WireMentionHolder(None), |map| {
    let mut span = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "mention" {
            span = map.next_value::<WireOptMentionSpan<'de>>()?.0;
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireMentionHolder(span))
});

pub(super) struct WireMentionHolderSeq<'de>(pub(super) Option<Vec<WireMentionSpan<'de>>>);

seq_visitor!('de, WireMentionHolderSeq<'de>, WireMentionHolderSeq(None), |seq| {
    let mut out = Vec::new();
    while let Some(WireMentionHolder(span)) = seq.next_element()? {
        if let Some(s) = span {
            out.push(s);
        }
    }
    Ok(WireMentionHolderSeq(Some(out)))
});

struct WireMentionSpanSeq<'de>(Vec<WireMentionSpan<'de>>);

seq_visitor!('de, WireMentionSpanSeq<'de>, WireMentionSpanSeq(Vec::new()), |seq| {
    let mut out = Vec::new();
    while let Some(WireOptMentionSpan(span)) = seq.next_element()? {
        if let Some(s) = span {
            out.push(s);
        }
    }
    Ok(WireMentionSpanSeq(out))
});

#[derive(Default)]
pub(super) struct WireMetaAttachment<'de> {
    pub(super) name: Option<std::borrow::Cow<'de, str>>,
    pub(super) mime: Option<std::borrow::Cow<'de, str>>,
    pub(super) path: Option<std::borrow::Cow<'de, str>>,
    pub(super) mentions: Vec<WireMentionSpan<'de>>,
}

struct WireOptMetaAttachment<'de>(Option<WireMetaAttachment<'de>>);

map_visitor!('de, WireOptMetaAttachment<'de>, WireOptMetaAttachment(None), |map| {
    let mut out = WireMetaAttachment::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "name" => out.name = map.next_value::<Atom<'de>>()?.into_cow(),
            "mime" => out.mime = map.next_value::<Atom<'de>>()?.into_cow(),
            "path" => out.path = map.next_value::<Atom<'de>>()?.into_cow(),
            "mentions" => out.mentions = map.next_value::<WireMentionSpanSeq<'de>>()?.0,
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(WireOptMetaAttachment(Some(out)))
});

struct WireMetaAttachmentSeq<'de>(Option<Vec<WireMetaAttachment<'de>>>);

seq_visitor!('de, WireMetaAttachmentSeq<'de>, WireMetaAttachmentSeq(None), |seq| {
    let mut out = Vec::new();
    while let Some(WireOptMetaAttachment(item)) = seq.next_element()? {
        if let Some(a) = item {
            out.push(a);
        }
    }
    Ok(WireMetaAttachmentSeq(Some(out)))
});

#[derive(Default)]
struct WireLineSelection {
    start_line: Option<u32>,
    end_line: Option<u32>,
    side: Option<crate::quote::DiffSide>,
    end_side: Option<crate::quote::DiffSide>,
}

map_visitor!('de, WireLineSelection, WireLineSelection::default(), |map| {
    let mut out = WireLineSelection::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "startLine" => {
                out.start_line = map
                    .next_value::<Atom<'de>>()?
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok());
            }
            "endLine" => {
                out.end_line = map
                    .next_value::<Atom<'de>>()?
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok());
            }
            "side" => {
                out.side = map
                    .next_value::<Atom<'de>>()?
                    .as_str()
                    .and_then(crate::quote::DiffSide::from_wire);
            }
            "endSide" => {
                out.end_side = map
                    .next_value::<Atom<'de>>()?
                    .as_str()
                    .and_then(crate::quote::DiffSide::from_wire);
            }
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(out)
});

struct WireOptObject(Option<Value>);

map_visitor!('de, WireOptObject, WireOptObject(None), |map| {
    let mut obj = Map::new();
    while let Some((k, v)) = map.next_entry::<String, Value>()? {
        obj.insert(k, v);
    }
    Ok(WireOptObject(Some(Value::Object(obj))))
});

struct WireOptComment(Option<crate::quote::PromptComment>);

map_visitor!('de, WireOptComment, WireOptComment(None), |map| {
    let mut f = crate::quote::WireCommentFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => {
                let a = map.next_value::<Atom<'de>>()?;
                f.ty_non_null = !a.is_null();
                f.ty = a.into_string();
            }
            "origin" => f.origin = map.next_value::<Atom<'de>>()?.into_string(),
            "label" => f.label = map.next_value::<Atom<'de>>()?.into_string(),
            "title" => f.title = map.next_value::<Atom<'de>>()?.into_string(),
            "subtitle" => f.subtitle = map.next_value::<Atom<'de>>()?.into_string(),
            "icon" => f.icon = map.next_value::<Atom<'de>>()?.into_string(),
            "subject" => f.subject = map.next_value::<Atom<'de>>()?.into_string(),
            "href" => f.href = map.next_value::<Atom<'de>>()?.into_string(),
            "text" => f.text = map.next_value::<Atom<'de>>()?.into_string(),
            "comment" => f.comment = map.next_value::<Atom<'de>>()?.into_string(),
            "source" => f.source = map.next_value::<WireOptObject>()?.0,
            "path" => f.path = map.next_value::<Atom<'de>>()?.into_string(),
            "preview" => f.preview = map.next_value::<Atom<'de>>()?.into_string(),
            "selection" => {
                let sel = map.next_value::<WireLineSelection>()?;
                f.lines = sel.start_line.zip(sel.end_line);
                f.side = sel.side;
                f.end_side = sel.end_side;
            }
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(WireOptComment(crate::quote::PromptComment::from_wire_fields(f)))
});

struct WireCommentSeq(Option<Vec<crate::quote::PromptComment>>);

seq_visitor!('de, WireCommentSeq, WireCommentSeq(None), |seq| {
    let mut out = Vec::new();
    while let Some(WireOptComment(item)) = seq.next_element()? {
        if let Some(c) = item {
            out.push(c);
        }
    }
    Ok(WireCommentSeq(Some(out)))
});

struct WireOptSecret(Option<crate::model::AttachedSecret>);

map_visitor!('de, WireOptSecret, WireOptSecret(None), |map| {
    let mut name: Option<std::borrow::Cow<'de, str>> = None;
    let mut scope: Option<crate::model::EnvSecretScope> = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "name" => name = map.next_value::<Atom<'de>>()?.into_cow(),
            "scope" => {
                scope = map
                    .next_value::<Atom<'de>>()?
                    .as_str()
                    .and_then(crate::model::EnvSecretScope::parse);
            }
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    let secret = name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .zip(scope)
        .map(|(n, scope)| crate::model::AttachedSecret {
            name: n.to_owned(),
            scope,
            project_id: None,
        });
    Ok(WireOptSecret(secret))
});

#[derive(Default)]
struct WireSecretSeq(Vec<crate::model::AttachedSecret>);

seq_visitor!('de, WireSecretSeq, WireSecretSeq(Vec::new()), |seq| {
    let mut out = Vec::new();
    while let Some(WireOptSecret(item)) = seq.next_element()? {
        if let Some(s) = item {
            out.push(s);
        }
    }
    Ok(WireSecretSeq(out))
});

/// Streaming zero-DOM decoder for user message `"metadata"` (`displayText`, `comments`,
/// `secrets`, `attachments`, `agent`).
#[derive(Default)]
pub(super) struct WireUserMetadata<'de> {
    pub(super) display_text: Option<String>,
    pub(super) comments: Option<Vec<crate::quote::PromptComment>>,
    pub(super) secrets: Vec<crate::model::AttachedSecret>,
    pub(super) attachments: Option<Vec<WireMetaAttachment<'de>>>,
    pub(super) agent: Option<String>,
}

map_visitor!('de, WireUserMetadata<'de>, WireUserMetadata::default(), |map| {
    let mut out = WireUserMetadata::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "displayText" => out.display_text = map.next_value::<Atom<'de>>()?.into_string(),
            "comments" => out.comments = map.next_value::<WireCommentSeq>()?.0,
            "secrets" => out.secrets = map.next_value::<WireSecretSeq>()?.0,
            "attachments" => out.attachments = map.next_value::<WireMetaAttachmentSeq<'de>>()?.0,
            "agent" => out.agent = map.next_value::<Atom<'de>>()?.into_string(),
            _ => {
                map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok(out)
});
