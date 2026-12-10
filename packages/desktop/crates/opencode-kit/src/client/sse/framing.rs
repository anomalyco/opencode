//! Explicit HTTP/1.1 transfer-encoding decoder (`ChunkState`), incremental SSE line scanner
//! (`SseLineBuffer`), and zero-DOM borrowed deserialization for hot SSE streaming frames
//! (`session.text.delta`, `session.reasoning.delta`, `session.step.streamed`, `server.heartbeat`).

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};

#[cfg(not(target_arch = "wasm32"))]
use super::{FRAME_LIMIT, LINE_SHRINK_FLOOR, LINE_SHRINK_TRIGGER, too_large};
#[cfg(not(target_arch = "wasm32"))]
use crate::wire_error::{WireError, WireKind};

#[cfg(not(target_arch = "wasm32"))]
const MAX_CHUNK_LINE: u16 = 8 * 1024;

#[cfg(not(target_arch = "wasm32"))]
pub(in crate::client) fn down(kind: WireKind) -> WireError {
    WireError::new("GET", "/api/event", kind)
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn invalid_utf8_err(err: std::str::Utf8Error) -> WireError {
    down(WireKind::Dropped(format!("invalid UTF-8 in event stream: {err}")))
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn malformed_chunk(reason: &'static str) -> WireError {
    down(WireKind::Dropped(reason.to_owned()))
}

/// Explicit parser phase for one HTTP/1.1 chunk size line (`<hex-size>[;chunk-ext]\r\n`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum SizePhase {
    /// Reading optional leading whitespace and hexadecimal chunk-size digits.
    Digits,
    /// Saw whitespace after at least one hex digit; only whitespace, `;`, or CRLF may follow.
    TrailingWs,
    /// Saw `;`; ignoring chunk-extension bytes until CRLF.
    Extension,
    /// Saw `\r`; next byte must be `\n`.
    SawCr,
}

/// Explicit parser phase for HTTP/1.1 chunk trailers after the terminating `0` chunk.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum TrailerPhase {
    /// Reading bytes of the current trailer line (`len == 0` means empty terminating line).
    Line { len: u16 },
    /// Saw `\r` after `len` bytes of the current trailer line; next byte must be `\n`.
    SawCr { len: u16 },
}

/// Explicit HTTP/1.1 response body transfer-decoding state machine (identity or chunked).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum ChunkState {
    /// Identity framing: raw bytes pass straight through (bounded by `Content-Length` if set).
    Identity { remaining: Option<u64> },
    /// Chunked framing: parsing `<hex-size>[;chunk-ext]\r\n` with zero heap allocation.
    SizeLine { size: usize, digits: u8, phase: SizePhase, line_len: u16 },
    /// Chunked framing: forwarding the next `remaining` payload bytes of the current chunk.
    Data { remaining: usize },
    /// Chunked framing: expecting `\r` (or bare `\n`) after a chunk's payload.
    DataCr,
    /// Chunked framing: saw `\r` after a chunk's payload; expecting `\n`.
    DataLf,
    /// Chunked framing: consuming optional trailer headers until the terminating empty line.
    Trailers(TrailerPhase),
    /// Terminal `0` chunk + trailers or `Content-Length` reached cleanly.
    Eof,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum ChunkStep {
    Continue,
    Stopped,
    Eof,
}

#[cfg(not(target_arch = "wasm32"))]
impl ChunkState {
    pub(in crate::client) const fn identity(remaining: Option<u64>) -> Self {
        Self::Identity { remaining }
    }

    pub(in crate::client) const fn chunked() -> Self {
        Self::SizeLine { size: 0, digits: 0, phase: SizePhase::Digits, line_len: 0 }
    }

    /// Feeds raw HTTP body bytes through the transfer decoder, passing decoded payload slices
    /// to `on_bytes` (`Ok(false)` stops immediately without error).
    pub(in crate::client) fn feed(
        &mut self,
        mut input: &[u8],
        on_bytes: &mut impl FnMut(&[u8]) -> Result<bool, WireError>,
    ) -> Result<ChunkStep, WireError> {
        loop {
            match self {
                Self::Eof => return Ok(ChunkStep::Eof),
                Self::Identity { remaining: None } => {
                    if !input.is_empty() && !on_bytes(input)? {
                        return Ok(ChunkStep::Stopped);
                    }
                    return Ok(ChunkStep::Continue);
                }
                Self::Identity { remaining: Some(rem) } => {
                    if *rem == 0 {
                        *self = Self::Eof;
                        return Ok(ChunkStep::Eof);
                    }
                    if input.is_empty() {
                        return Ok(ChunkStep::Continue);
                    }
                    let take = (input.len() as u64).min(*rem) as usize;
                    let slice = &input[..take];
                    input = &input[take..];
                    *rem -= take as u64;
                    let finished = *rem == 0;
                    if !on_bytes(slice)? {
                        if finished { *self = Self::Eof; }
                        return Ok(ChunkStep::Stopped);
                    }
                    if finished {
                        *self = Self::Eof;
                        return Ok(ChunkStep::Eof);
                    }
                }
                Self::SizeLine { size, digits, phase, line_len } => {
                    let Some((&b, rest)) = input.split_first() else { return Ok(ChunkStep::Continue) };
                    input = rest;
                    match (*phase, b) {
                        (_, b'\n') => {
                            if *digits == 0 { return Err(malformed_chunk("empty HTTP chunk size")); }
                            let chunk_len = *size;
                            *self = if chunk_len == 0 {
                                Self::Trailers(TrailerPhase::Line { len: 0 })
                            } else {
                                Self::Data { remaining: chunk_len }
                            };
                        }
                        (SizePhase::SawCr, _) => return Err(malformed_chunk("bare CR in HTTP chunk size")),
                        (_, b'\r') => *phase = SizePhase::SawCr,
                        (cur, byte) => {
                            if *line_len >= MAX_CHUNK_LINE {
                                return Err(malformed_chunk("HTTP chunk size line too long"));
                            }
                            *line_len += 1;
                            match (cur, byte) {
                                (SizePhase::Extension, _) => {}
                                (_, b';') => *phase = SizePhase::Extension,
                                (SizePhase::Digits, b' ' | b'\t') => {
                                    if *digits > 0 { *phase = SizePhase::TrailingWs; }
                                }
                                (SizePhase::TrailingWs, b' ' | b'\t') => {}
                                (SizePhase::Digits, ch) if ch.is_ascii_hexdigit() => {
                                    let d = (ch as char).to_digit(16).unwrap_or(0) as usize;
                                    let Some(next) = size.checked_mul(16).and_then(|v| v.checked_add(d)) else {
                                        return Err(malformed_chunk("HTTP chunk size overflow"));
                                    };
                                    *size = next;
                                    *digits = digits.saturating_add(1);
                                }
                                _ => return Err(malformed_chunk("invalid HTTP chunk size")),
                            }
                        }
                    }
                }
                Self::Data { remaining } => {
                    if input.is_empty() { return Ok(ChunkStep::Continue); }
                    let take = input.len().min(*remaining);
                    let slice = &input[..take];
                    input = &input[take..];
                    *remaining -= take;
                    if *remaining == 0 { *self = Self::DataCr; }
                    if !on_bytes(slice)? { return Ok(ChunkStep::Stopped); }
                }
                Self::DataCr => {
                    let Some((&b, rest)) = input.split_first() else { return Ok(ChunkStep::Continue) };
                    input = rest;
                    match b {
                        b'\r' => *self = Self::DataLf,
                        b'\n' => *self = Self::chunked(),
                        _ => return Err(malformed_chunk("missing CRLF after HTTP chunk")),
                    }
                }
                Self::DataLf => {
                    let Some((&b, rest)) = input.split_first() else { return Ok(ChunkStep::Continue) };
                    input = rest;
                    if b == b'\n' {
                        *self = Self::chunked();
                    } else {
                        return Err(malformed_chunk("missing LF after CR in HTTP chunk"));
                    }
                }
                Self::Trailers(phase) => {
                    let Some((&b, rest)) = input.split_first() else { return Ok(ChunkStep::Continue) };
                    input = rest;
                    match (*phase, b) {
                        (TrailerPhase::Line { len: 0 } | TrailerPhase::SawCr { len: 0 }, b'\n') => {
                            *self = Self::Eof;
                            return Ok(ChunkStep::Eof);
                        }
                        (TrailerPhase::Line { .. } | TrailerPhase::SawCr { .. }, b'\n') => {
                            *phase = TrailerPhase::Line { len: 0 };
                        }
                        (TrailerPhase::SawCr { .. }, _) => {
                            return Err(malformed_chunk("bare CR in HTTP chunk trailer"));
                        }
                        (TrailerPhase::Line { len }, b'\r') => {
                            *phase = TrailerPhase::SawCr { len };
                        }
                        (TrailerPhase::Line { len }, _) => {
                            if len >= MAX_CHUNK_LINE {
                                return Err(malformed_chunk("HTTP chunk trailer too long"));
                            }
                            *phase = TrailerPhase::Line { len: len + 1 };
                        }
                    }
                }
            }
        }
    }
}

/// Incremental UTF-8 SSE line scanner with zero-copy fast path and `8 KiB` shrink hysteresis.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::client) struct SseLineBuffer {
    buf: Vec<u8>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SseLineBuffer {
    pub(in crate::client) fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub(in crate::client) fn shrink_idle(&mut self) {
        if self.buf.is_empty() && self.buf.capacity() > LINE_SHRINK_FLOOR {
            self.buf.shrink_to(LINE_SHRINK_FLOOR);
        }
    }

    /// Splits `bytes` on `\n`, calling `on_line` for each complete line (with trailing `\r`
    /// stripped) and enforcing [`FRAME_LIMIT`] (`32 MiB`) per line.
    pub(in crate::client) fn feed(
        &mut self,
        mut bytes: &[u8],
        on_line: &mut impl FnMut(&str) -> Result<bool, WireError>,
    ) -> Result<bool, WireError> {
        while !bytes.is_empty() {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(nl) => {
                    let seg = &bytes[..nl];
                    bytes = &bytes[nl + 1..];
                    if self.buf.is_empty() {
                        // `+ 1` counts the terminating `\n`, matching `BufRead::read_line`.
                        if seg.len().saturating_add(1) > FRAME_LIMIT {
                            return Err(too_large());
                        }
                        let raw = seg.strip_suffix(b"\r").unwrap_or(seg);
                        let line = std::str::from_utf8(raw).map_err(invalid_utf8_err)?;
                        if !on_line(line)? { return Ok(false); }
                    } else {
                        if self.buf.len().saturating_add(seg.len()).saturating_add(1) > FRAME_LIMIT {
                            self.buf.clear();
                            self.buf.shrink_to(LINE_SHRINK_FLOOR);
                            return Err(too_large());
                        }
                        self.buf.extend_from_slice(seg);
                        let raw = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
                        let res = std::str::from_utf8(raw)
                            .map_err(invalid_utf8_err)
                            .and_then(|line| on_line(line));
                        let shrink = self.buf.capacity() > LINE_SHRINK_TRIGGER;
                        self.buf.clear();
                        if shrink { self.buf.shrink_to(LINE_SHRINK_FLOOR); }
                        if !res? { return Ok(false); }
                    }
                }
                None => {
                    if self.buf.len().saturating_add(bytes.len()) > FRAME_LIMIT {
                        self.buf.clear();
                        self.buf.shrink_to(LINE_SHRINK_FLOOR);
                        return Err(too_large());
                    }
                    self.buf.extend_from_slice(bytes);
                    break;
                }
            }
        }
        Ok(true)
    }
}

/// Hot SSE delta stream kind decoded without a `serde_json::Value` DOM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum DeltaKind {
    Text,
    Reasoning,
}

impl DeltaKind {
    pub(in crate::client) const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "session.text.delta",
            Self::Reasoning => "session.reasoning.delta",
        }
    }
}

/// Zero-DOM borrowed representation of a standard `session.text.delta` or
/// `session.reasoning.delta` SSE frame. Any frame carrying unknown, duplicated, or non-standard
/// fields is rejected by [`try_parse_borrowed`] so the caller falls back losslessly to `Value`.
pub(in crate::client) struct BorrowedDelta<'a> {
    pub kind: DeltaKind,
    pub directory: Option<Cow<'a, str>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
    pub ordinal: Option<u64>,
    pub part_id: Option<Cow<'a, str>>,
    pub delta: Cow<'a, str>,
}

/// Zero-DOM borrowed representation of a standard `session.step.streamed` SSE frame.
pub(in crate::client) struct BorrowedStepStreamed<'a> {
    pub directory: Option<Cow<'a, str>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
}

/// Outcome of the zero-DOM fast parser for hot SSE payloads.
pub(super) enum BorrowedEvent<'a> {
    /// Ignored `server.heartbeat` frame (zero heap allocations).
    Ignore,
    Delta(BorrowedDelta<'a>),
    StepStreamed(BorrowedStepStreamed<'a>),
}

/// Attempts to deserialize a hot SSE payload (`session.text.delta`, `session.reasoning.delta`,
/// `session.step.streamed`, or `server.heartbeat`) directly into borrowed slices with zero
/// `serde_json::Value` DOM allocation. Returns `None` for any non-matching event type, unknown or
/// nested field, lone UTF-16 surrogate escape, out-of-range number, or malformed JSON so the
/// caller runs the lossless `Value` parser with identical error semantics.
pub(super) fn try_parse_borrowed(payload: &str) -> Option<BorrowedEvent<'_>> {
    if !may_be_fast_event(payload) {
        return None;
    }
    serde_json::from_str::<BorrowedEvent<'_>>(payload).ok()
}

fn has_fast_event_marker(s: &str) -> bool {
    s.contains("\"session.text.delta\"")
        || s.contains("\"session.reasoning.delta\"")
        || s.contains("\"session.step.streamed\"")
        || s.contains("\"server.heartbeat\"")
}

fn may_be_fast_event(payload: &str) -> bool {
    const FULL_SCAN_LIMIT: usize = 2048;
    const HEAD_SCAN_BYTES: usize = 512;
    const TAIL_SCAN_BYTES: usize = 256;
    if payload.len() <= FULL_SCAN_LIMIT {
        has_fast_event_marker(payload)
    } else {
        let head = &payload[..payload.floor_char_boundary(HEAD_SCAN_BYTES)];
        let tail = &payload[payload.ceil_char_boundary(payload.len() - TAIL_SCAN_BYTES)..];
        has_fast_event_marker(head) || has_fast_event_marker(tail)
    }
}

/// JSON string deserialized as `Cow::Borrowed` when unescaped (zero allocation) and `Cow::Owned`
/// when escape sequences are present; rejects `null` and non-string JSON values.
struct BorrowedStr<'de>(Cow<'de, str>);

impl<'de> Deserialize<'de> for BorrowedStr<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrVisitor;
        impl<'de> Visitor<'de> for StrVisitor {
            type Value = BorrowedStr<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Borrowed(v)))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(StrVisitor)
    }
}

/// Top-level `"id"` validator (`packages/schema/src/event.ts`: `Event.ID` string, or `u64`).
/// Rejects arbitrary nested or out-of-range JSON so `parse_payload_value` enforces exact errors.
struct IdField;

impl<'de> Deserialize<'de> for IdField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IdVisitor;
        impl<'de> Visitor<'de> for IdVisitor {
            type Value = IdField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an event id string or unsigned integer")
            }

            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(IdField)
            }

            fn visit_u64<E: de::Error>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(IdField)
            }
        }
        deserializer.deserialize_any(IdVisitor)
    }
}

/// Top-level `"created"` validator (`packages/schema/src/event.ts`: finite JSON number or string).
struct CreatedField;

impl<'de> Deserialize<'de> for CreatedField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CreatedVisitor;
        impl<'de> Visitor<'de> for CreatedVisitor {
            type Value = CreatedField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a finite timestamp number or string")
            }

            fn visit_u64<E: de::Error>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(CreatedField)
            }

            fn visit_i64<E: de::Error>(self, _v: i64) -> Result<Self::Value, E> {
                Ok(CreatedField)
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if v.is_finite() {
                    Ok(CreatedField)
                } else {
                    Err(de::Error::custom("non-finite created timestamp"))
                }
            }

            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(CreatedField)
            }
        }
        deserializer.deserialize_any(CreatedVisitor)
    }
}

/// Top-level `"durable"` validator (`packages/schema/src/event.ts`: `DurableEnvelope`
/// `{aggregateID, seq, version}`, or `bool` / `null`).
struct DurableField;

impl<'de> Deserialize<'de> for DurableField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DurableVisitor;
        impl<'de> Visitor<'de> for DurableVisitor {
            type Value = DurableField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("null, a boolean, or a {aggregateID, seq, version} object")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(DurableField)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(DurableField)
            }

            fn visit_bool<E: de::Error>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(DurableField)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut seen_aggregate = false;
                let mut seen_seq = false;
                let mut seen_version = false;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "aggregateID" if !seen_aggregate => {
                            seen_aggregate = true;
                            map.next_value::<BorrowedStr<'de>>()?;
                        }
                        "seq" if !seen_seq => {
                            seen_seq = true;
                            map.next_value::<u64>()?;
                        }
                        "version" if !seen_version => {
                            seen_version = true;
                            map.next_value::<u64>()?;
                        }
                        _ => return Err(de::Error::custom("non-standard durable field")),
                    }
                }
                if seen_aggregate && seen_seq && seen_version {
                    Ok(DurableField)
                } else {
                    Err(de::Error::custom("incomplete durable object"))
                }
            }
        }
        deserializer.deserialize_any(DurableVisitor)
    }
}

/// Top-level `"location"` field: either `null` (`None`) or exact `{"directory": "<str>"}` (`Some`).
/// Any extra key, empty object, or non-object/non-null value fails so the caller falls back to `Value`.
struct LocationField<'de>(Option<Cow<'de, str>>);

impl<'de> Deserialize<'de> for LocationField<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LocationVisitor;
        impl<'de> Visitor<'de> for LocationVisitor {
            type Value = LocationField<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("null or a {directory} object")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LocationField(None))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LocationField(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut dir: Option<Cow<'de, str>> = None;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "directory" if dir.is_none() => {
                            dir = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        _ => return Err(de::Error::custom("non-standard location field")),
                    }
                }
                match dir {
                    Some(v) => Ok(LocationField(Some(v))),
                    None => Err(de::Error::custom("empty location object")),
                }
            }
        }
        deserializer.deserialize_any(LocationVisitor)
    }
}

/// Standard `"data"` object for `session.text.delta`, `session.reasoning.delta`,
/// `session.step.streamed`, and empty `server.heartbeat`. Rejects any unknown, duplicated, or
/// wrong-typed field.
struct BorrowedData<'de> {
    session_id: Option<Cow<'de, str>>,
    assistant_message_id: Option<Cow<'de, str>>,
    ordinal: Option<u64>,
    part_id: Option<Cow<'de, str>>,
    delta: Option<Cow<'de, str>>,
}

impl BorrowedData<'_> {
    fn is_empty(&self) -> bool {
        self.session_id.is_none()
            && self.assistant_message_id.is_none()
            && self.ordinal.is_none()
            && self.part_id.is_none()
            && self.delta.is_none()
    }
}

impl<'de> Deserialize<'de> for BorrowedData<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DataVisitor;
        impl<'de> Visitor<'de> for DataVisitor {
            type Value = BorrowedData<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a standard delta or step-streamed data object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut session_id = None;
                let mut assistant_message_id = None;
                let mut ordinal = None;
                let mut part_id = None;
                let mut delta = None;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "sessionID" if session_id.is_none() => {
                            session_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "assistantMessageID" if assistant_message_id.is_none() => {
                            assistant_message_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "ordinal" if ordinal.is_none() => {
                            ordinal = Some(map.next_value::<u64>()?);
                        }
                        "partID" if part_id.is_none() => {
                            part_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "delta" if delta.is_none() => {
                            delta = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        _ => return Err(de::Error::custom("non-standard data field")),
                    }
                }
                Ok(BorrowedData { session_id, assistant_message_id, ordinal, part_id, delta })
            }
        }
        deserializer.deserialize_map(DataVisitor)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FastKind {
    Heartbeat,
    TextDelta,
    ReasoningDelta,
    StepStreamed,
}

impl<'de> Deserialize<'de> for BorrowedEvent<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EnvelopeVisitor;
        impl<'de> Visitor<'de> for EnvelopeVisitor {
            type Value = BorrowedEvent<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an SSE event envelope object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut kind: Option<FastKind> = None;
                let mut data: Option<BorrowedData<'de>> = None;
                let mut directory: Option<Cow<'de, str>> = None;
                let mut seen_data = false;
                let mut seen_location = false;
                let mut seen_id = false;
                let mut seen_created = false;
                let mut seen_durable = false;

                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "type" if kind.is_none() => {
                            let BorrowedStr(ty) = map.next_value::<BorrowedStr<'de>>()?;
                            kind = Some(match ty.as_ref() {
                                "session.text.delta" => FastKind::TextDelta,
                                "session.reasoning.delta" => FastKind::ReasoningDelta,
                                "session.step.streamed" => FastKind::StepStreamed,
                                "server.heartbeat" => FastKind::Heartbeat,
                                _ => return Err(de::Error::custom("non-fast event type")),
                            });
                        }
                        "data" if !seen_data => {
                            seen_data = true;
                            data = Some(map.next_value::<BorrowedData<'de>>()?);
                        }
                        "location" if !seen_location => {
                            seen_location = true;
                            directory = map.next_value::<LocationField<'de>>()?.0;
                        }
                        "id" if !seen_id => {
                            seen_id = true;
                            map.next_value::<IdField>()?;
                        }
                        "created" if !seen_created => {
                            seen_created = true;
                            map.next_value::<CreatedField>()?;
                        }
                        "durable" if !seen_durable => {
                            seen_durable = true;
                            map.next_value::<DurableField>()?;
                        }
                        _ => return Err(de::Error::custom("non-standard or duplicate envelope field")),
                    }
                }

                match kind {
                    Some(FastKind::Heartbeat) => {
                        if data.is_none_or(|d| d.is_empty()) {
                            Ok(BorrowedEvent::Ignore)
                        } else {
                            Err(de::Error::custom("non-empty heartbeat data"))
                        }
                    }
                    Some(k @ (FastKind::TextDelta | FastKind::ReasoningDelta)) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        let (Some(session_id), Some(assistant_message_id), Some(delta)) =
                            (d.session_id, d.assistant_message_id, d.delta)
                        else {
                            return Err(de::Error::custom("missing required delta field"));
                        };
                        let delta_kind = if k == FastKind::TextDelta { DeltaKind::Text } else { DeltaKind::Reasoning };
                        Ok(BorrowedEvent::Delta(BorrowedDelta {
                            kind: delta_kind,
                            directory,
                            session_id,
                            assistant_message_id,
                            ordinal: d.ordinal,
                            part_id: d.part_id,
                            delta,
                        }))
                    }
                    Some(FastKind::StepStreamed) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.ordinal.is_some() || d.part_id.is_some() || d.delta.is_some() {
                            return Err(de::Error::custom("unexpected field on step.streamed"));
                        }
                        let (Some(session_id), Some(assistant_message_id)) = (d.session_id, d.assistant_message_id) else {
                            return Err(de::Error::custom("missing required step.streamed field"));
                        };
                        Ok(BorrowedEvent::StepStreamed(BorrowedStepStreamed {
                            directory,
                            session_id,
                            assistant_message_id,
                        }))
                    }
                    None => Err(de::Error::custom("missing type")),
                }
            }
        }
        deserializer.deserialize_map(EnvelopeVisitor)
    }
}
