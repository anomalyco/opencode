use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::super::lenient::{Atom, KeyStr, WirePartNative, drain_seq, map_visitor, seq_visitor};
use super::{atom_i64_lossy, atom_into_cow};
use crate::model::attachment::{WireOptFileFields, parse_attachment_fields};
use crate::model::{
    Attachment, OptTimestamp, Part, ProseText, ReasoningText, TextPhase, ToolPayload, ToolStatus,
};

#[derive(Default)]
struct WireToolContent<'a> {
    output: Option<Cow<'a, str>>,
    files: Vec<Attachment>,
}

seq_visitor!('de, WireToolContent<'de>, WireToolContent::default(), |seq| {
    let mut texts: Vec<Cow<'de, str>> = Vec::new();
    let mut files: Vec<Attachment> = Vec::new();
    while let Some(WireOptFileFields(item)) = seq.next_element()? {
        let Some(f) = item else { continue };
        match f.ty.as_deref() {
            Some("text") => {
                if let Some(t) = f.text {
                    texts.push(t);
                }
            }
            None | Some("file") => {
                if let Some(att) = parse_attachment_fields(&f) {
                    files.push(att);
                }
            }
            _ => {}
        }
    }
    files.shrink_to_fit();
    let output = match texts.len() {
        0 => None,
        1 => texts.pop(),
        _ => {
            let total: usize = texts.iter().map(|s| s.len()).sum::<usize>() + texts.len() - 1;
            let mut joined = String::with_capacity(total);
            for (i, t) in texts.iter().enumerate() {
                if i > 0 {
                    joined.push('\n');
                }
                joined.push_str(t);
            }
            Some(Cow::Owned(joined))
        }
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
    content: WireToolContent<'a>,
}

map_visitor!('de, WireToolState<'de>, WireToolState::default(), |map| {
    let mut out = WireToolState::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "status" => out.status = Some(super::super::tool_status_str(map.next_value::<Atom<'de>>()?.as_str().unwrap_or(""))),
            "input" => out.input_raw = Some(map.next_value::<&'de RawValue>()?),
            "metadata" => out.metadata_raw = Some(map.next_value::<&'de RawValue>()?),
            "error" => out.error = map.next_value::<WireToolError>()?.0,
            "content" => out.content = map.next_value::<WireToolContent<'de>>()?,
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
pub(super) struct WirePartTime {
    pub(super) created: Option<i64>,
    created_i: i64,
    completed: Option<i64>,
    pub(super) ran: Option<i64>,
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
            let payload = ToolPayload::from_preview_borrowed(&name, input_str, meta_str, st.content.output.as_deref(), None, st.error.as_deref(), ran, settled);
            Ok(PartItem(Some((Part::tool(id, &name, status, st.content.files, payload), None))))
        }
        _ => Ok(PartItem(None)),
    }
});

pub(super) struct AssistantContent(pub(super) Vec<Part>, pub(super) Vec<(usize, TextPhase)>);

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
