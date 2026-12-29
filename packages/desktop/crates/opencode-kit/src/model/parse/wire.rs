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
//!   [`crate::model::ToolPayload`], with header scalars, `"output"` splicing, and `<= 10` flattened Code Mode
//!   summaries extracted in a single streaming pass.

use std::borrow::Cow;
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use super::lenient::{Atom, KeyStr, lenient_arms, map_visitor};
use crate::model::{Message, SharedStr};

mod envelope;
#[cfg(not(target_arch = "wasm32"))]
mod fast_env;
#[cfg(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
mod fast_env_neon;
mod fields;
mod parallel;
mod part;
mod stream;

pub use stream::parse_fixture_reader;

use envelope::{EnvVisitor, OptEnvelope};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStubKind {
    SideThread,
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const WIRE_PAGE_PARALLEL_MIN_BYTES: usize = parallel::PARALLEL_MIN_BYTES;

/// Decodes a message page (or single-message `/message/:id` response) from raw UTF-8 JSON bytes.
pub fn parse_wire_page(bytes: &[u8]) -> Result<WireMessagePage, serde_json::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    if bytes.len() >= parallel::PARALLEL_MIN_BYTES {
        if let Some(sanitized) = crate::json::sanitize_lone_surrogates(bytes) {
            return parse_wire_page_shared_clean(Arc::new(sanitized));
        }
        let text = std::str::from_utf8(bytes).map_err(de::Error::custom)?;
        return parse_wire_page_str(text);
    }
    crate::json::parse_utf8_with(bytes, parse_wire_page_str)
}

/// Decodes a message page from an owned/shared raw UTF-8 JSON buffer, dispatching large pages to
/// the elastic `opencode-wire` worker pool without copying the payload or using `unsafe`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parse_wire_page_shared(bytes: Arc<Vec<u8>>) -> Result<WireMessagePage, serde_json::Error> {
    let sanitized = crate::json::sanitize_lone_surrogates(&bytes);
    let bytes = match sanitized {
        Some(sanitized) => {
            drop(bytes);
            Arc::new(sanitized)
        }
        None => bytes,
    };
    parse_wire_page_shared_clean(bytes)
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_wire_page_shared_clean(bytes: Arc<Vec<u8>>) -> Result<WireMessagePage, serde_json::Error> {
    let text = std::str::from_utf8(&bytes).map_err(de::Error::custom)?;
    if text.len() >= parallel::PARALLEL_MIN_BYTES
        && let Some((ranges, next_cursor)) = scan_wire_page_parallel(text)
    {
        let mut stubs = Vec::with_capacity(ranges.len());
        let mut items: Vec<(i64, Option<SharedStr>, Message)> = Vec::new();
        if parallel::decode_shared_slice(Arc::clone(&bytes), text, ranges, |env| {
            push_page_envelope(&mut stubs, &mut items, env);
        })
        .is_some()
        {
            let mut page = WireMessagePage { messages: finalize_messages(items), stubs, next_cursor };
            trim_side_thread_prefix(&mut page);
            return Ok(page);
        }
    }
    parse_wire_page_seq(text)
}

fn parse_wire_page_seq(text: &str) -> Result<WireMessagePage, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    let mut page = de.deserialize_any(PageVisitor)?;
    de.end()?;
    trim_side_thread_prefix(&mut page);
    Ok(page)
}

// History is fetched newest first. The notice separates the thread from
// the copied prefix, which is only context for the model.
fn trim_side_thread_prefix(page: &mut WireMessagePage) {
    if let Some(boundary) = page.stubs.iter().position(|stub| stub.kind == MessageStubKind::SideThread) {
        let id = &page.stubs[boundary].id;
        if let Some(index) = page.messages.iter().position(|message| message.id() == id.as_str()) {
            page.messages.drain(..=index);
        }
        page.stubs.truncate(boundary);
        page.next_cursor = None;
    }
}

fn parse_wire_page_str(text: &str) -> Result<WireMessagePage, serde_json::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    if text.len() >= parallel::PARALLEL_MIN_BYTES
        && let Some((ranges, next_cursor)) = scan_wire_page_parallel(text)
    {
        let mut stubs = Vec::with_capacity(ranges.len());
        let mut items: Vec<(i64, Option<SharedStr>, Message)> = Vec::new();
        if parallel::decode_str_slice(text, ranges, |env| {
            push_page_envelope(&mut stubs, &mut items, env);
        })
        .is_some()
        {
            return Ok(WireMessagePage { messages: finalize_messages(items), stubs, next_cursor });
        }
    }
    parse_wire_page_seq(text)
}

#[cfg(not(target_arch = "wasm32"))]
fn push_page_envelope(
    stubs: &mut Vec<MessageStub>,
    items: &mut Vec<(i64, Option<SharedStr>, Message)>,
    env: Option<envelope::ParsedEnvelope>,
) {
    if let Some(env) = env {
        stubs.push(env.stub);
        if let Some(m) = env.message {
            items.push((env.sort_created, env.sort_id, m));
        }
    } else {
        stubs.push(MessageStub { id: SharedStr::default(), kind: MessageStubKind::Other, created: 0 });
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn scan_wire_page_parallel(text: &str) -> Option<(Vec<(usize, usize)>, Option<String>)> {
    use stream::{ScanOutcome, scan_value_end, skip_ws};

    fn scan_array(b: &[u8], mut i: usize) -> Option<(Vec<(usize, usize)>, usize)> {
        if *b.get(i)? != b'[' {
            return None;
        }
        i = skip_ws(b, i + 1);
        let mut ranges = Vec::new();
        if *b.get(i)? == b']' {
            return Some((ranges, i + 1));
        }
        loop {
            let first = *b.get(i)?;
            if matches!(first, b']' | b',' | b'}' | b':') {
                return None;
            }
            let ScanOutcome::End(len) = scan_value_end(&b[i..], first, None) else {
                return None;
            };
            if len == 0 || ranges.len() >= parallel::MAX_PARALLEL_PAGE_ITEMS {
                return None;
            }
            ranges.push((i, i + len));
            i = skip_ws(b, i + len);
            match *b.get(i)? {
                b',' => i = skip_ws(b, i + 1),
                b']' => return Some((ranges, i + 1)),
                _ => return None,
            }
        }
    }

    let b = text.as_bytes();
    let mut i = skip_ws(b, 0);
    let mut data_ranges: Option<Vec<(usize, usize)>> = None;
    let mut cursor_slice: Option<&str> = None;
    let mut skipped: Vec<&str> = Vec::new();

    match *b.get(i)? {
        b'[' => {
            let (ranges, next) = scan_array(b, i)?;
            data_ranges = Some(ranges);
            i = next;
        }
        b'{' => {
            i = skip_ws(b, i + 1);
            if *b.get(i)? == b'}' {
                return None;
            }
            loop {
                if *b.get(i)? != b'"' {
                    return None;
                }
                let ScanOutcome::End(klen) = scan_value_end(&b[i..], b'"', Some(0)) else {
                    return None;
                };
                let key_raw = &text[i + 1..i + klen - 1];
                if key_raw.bytes().any(|c| c == b'\\' || c < 0x20) {
                    return None;
                }
                i = skip_ws(b, i + klen);
                if *b.get(i)? != b':' {
                    return None;
                }
                i = skip_ws(b, i + 1);
                if key_raw == "data" {
                    if data_ranges.is_some() { return None; }
                    let (ranges, next) = scan_array(b, i)?;
                    data_ranges = Some(ranges);
                    i = next;
                } else {
                    let first = *b.get(i)?;
                    let ScanOutcome::End(vlen) = scan_value_end(&b[i..], first, None) else {
                        return None;
                    };
                    let slice = &text[i..i + vlen];
                    if key_raw == "cursor" {
                        if cursor_slice.is_some() { return None; }
                        cursor_slice = Some(slice);
                    } else {
                        skipped.push(slice);
                    }
                    i += vlen;
                }
                i = skip_ws(b, i);
                match *b.get(i)? {
                    b',' => i = skip_ws(b, i + 1),
                    b'}' => {
                        i += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        _ => return None,
    }
    if skip_ws(b, i) != b.len() {
        return None;
    }
    let ranges = data_ranges?;
    if ranges.len() < 2 {
        return None;
    }
    for s in skipped {
        if serde_json::from_str::<IgnoredAny>(s).is_err() {
            return None;
        }
    }
    let next_cursor = match cursor_slice {
        Some(s) => match serde_json::from_str::<WireCursor>(s) {
            Ok(c) => c.0,
            Err(_) => return None,
        },
        None => None,
    };
    Some((ranges, next_cursor))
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
    Ok((finalize_messages(items), stubs))
}

fn finalize_messages(mut items: Vec<(i64, Option<SharedStr>, Message)>) -> Vec<Message> {
    items.sort_by(|a, b| (a.0, a.1.as_deref()).cmp(&(b.0, b.1.as_deref())));
    let mut messages: Vec<Message> = items.into_iter().map(|(_, _, m)| m).collect();
    let last = messages.len().saturating_sub(1);
    for (idx, m) in messages.iter_mut().enumerate() {
        if idx < last && let Message::User { text, .. } = m {
            text.settle();
        }
    }
    messages.shrink_to_fit();
    messages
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
