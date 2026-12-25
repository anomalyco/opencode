//! Explicit HTTP/1.1 transfer-encoding decoder (`ChunkState`), incremental SSE line scanner
//! (`SseLineBuffer`), and zero-DOM borrowed deserialization for hot SSE streaming frames
//! (`session.text.delta`, `session.reasoning.delta`, `session.step.streamed`,
//! `session.tool.progress`, `server.heartbeat`).

mod deserialize;
mod fields;

use std::borrow::Cow;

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
    #[inline]
    pub(in crate::client) fn feed(
        &mut self,
        input: &[u8],
        on_bytes: &mut impl FnMut(&[u8]) -> Result<bool, WireError>,
    ) -> Result<ChunkStep, WireError> {
        self.feed_in(input, on_bytes)
    }

    #[inline(never)]
    fn feed_in(
        &mut self,
        mut input: &[u8],
        on_bytes: &mut dyn FnMut(&[u8]) -> Result<bool, WireError>,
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

    pub(in crate::client) fn estimated_bytes(&self) -> usize {
        self.buf.capacity()
    }

    /// Splits `bytes` on `\n`, calling `on_line` for each complete line (with trailing `\r`
    /// stripped) and enforcing [`FRAME_LIMIT`] (`32 MiB`) per line.
    #[inline]
    pub(in crate::client) fn feed(
        &mut self,
        bytes: &[u8],
        on_line: &mut impl FnMut(&str) -> Result<bool, WireError>,
    ) -> Result<bool, WireError> {
        self.feed_in(bytes, on_line)
    }

    #[inline(never)]
    fn feed_in(
        &mut self,
        mut bytes: &[u8],
        on_line: &mut dyn FnMut(&str) -> Result<bool, WireError>,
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
                            .and_then(&mut *on_line);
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

pub(in crate::client) use crate::client::{DeltaKind, PartLifecycleKind, ToolEventKind};

/// Zero-DOM borrowed representation of top-level `"location"` (`packages/schema/src/location.ts`).
pub(in crate::client) struct BorrowedLocation<'a> {
    pub directory: Cow<'a, str>,
    pub workspace_id: Option<Cow<'a, str>>,
}

/// Zero-DOM borrowed representation of a standard `session.text.delta` or
/// `session.reasoning.delta` SSE frame. Any frame carrying unknown, duplicated, or non-standard
/// fields is rejected by [`try_parse_borrowed`] so the caller falls back losslessly to `Value`.
pub(in crate::client) struct BorrowedDelta<'a> {
    pub kind: DeltaKind,
    pub location: Option<BorrowedLocation<'a>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
    pub ordinal: Option<u64>,
    pub part_id: Option<Cow<'a, str>>,
    pub delta: Cow<'a, str>,
}

/// Apply the same timestamp conversion to events parsed through the JSON fallback.
pub(super) fn created_ms(value: &serde_json::Value) -> Option<i64> {
    use serde::Deserialize;
    fields::CreatedField::deserialize(value).ok()?.0
}

/// Zero-DOM borrowed representation of a standard `session.step.streamed` SSE frame.
pub(in crate::client) struct BorrowedStepStreamed<'a> {
    pub event_created: Option<i64>,
    pub location: Option<BorrowedLocation<'a>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
}

/// Zero-DOM borrowed representation of a standard `session.tool.progress` SSE frame whose
/// `data.metadata` is a JSON object kept as a raw JSON slice without building a `Value` DOM.
pub(in crate::client) struct BorrowedToolProgress<'a> {
    pub location: Option<BorrowedLocation<'a>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
    pub id: Cow<'a, str>,
    pub raw_metadata: &'a str,
}

/// Zero-DOM borrowed representation of a standard `session.{text,reasoning}.{started,ended}`
/// SSE frame keeping optional `native` as a raw JSON slice without building a `Value` DOM.
pub(in crate::client) struct BorrowedPartLifecycle<'a> {
    pub kind: PartLifecycleKind,
    pub location: Option<BorrowedLocation<'a>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
    pub ordinal: Option<u64>,
    pub part_id: Option<Cow<'a, str>>,
    pub text: Option<Cow<'a, str>>,
    pub raw_native: Option<&'a str>,
}

/// Zero-DOM borrowed representation of a standard `session.usage.updated` SSE frame.
pub(in crate::client) struct BorrowedUsageUpdated<'a> {
    pub location: Option<BorrowedLocation<'a>>,
    pub session_id: Cow<'a, str>,
    pub cost: Option<serde_json::Number>,
    pub tokens: Option<crate::model::Tokens>,
}

/// Zero-DOM borrowed representation of a standard `session.tool.input.started`,
/// `session.tool.called`, `session.tool.success`, or `session.tool.failed` SSE frame keeping
/// `input`, `metadata`, `content`, and `error` as raw JSON slices for worker-side `wire_scan`
/// + `ColdStr` compression.
pub(in crate::client) struct BorrowedToolEvent<'a> {
    pub kind: ToolEventKind,
    pub location: Option<BorrowedLocation<'a>>,
    pub session_id: Cow<'a, str>,
    pub assistant_message_id: Cow<'a, str>,
    pub id: Cow<'a, str>,
    pub name: Option<Cow<'a, str>>,
    pub raw_data: &'a str,
    pub raw_input: Option<&'a str>,
    pub raw_metadata: Option<&'a str>,
    pub raw_content: Option<&'a str>,
    pub raw_error: Option<&'a str>,
}

/// Outcome of the zero-DOM fast parser for hot SSE payloads.
pub(super) enum BorrowedEvent<'a> {
    /// Ignored `server.heartbeat` frame (zero heap allocations).
    Ignore,
    Delta(BorrowedDelta<'a>),
    StepStreamed(BorrowedStepStreamed<'a>),
    PartLifecycle(BorrowedPartLifecycle<'a>),
    UsageUpdated(BorrowedUsageUpdated<'a>),
    ToolProgress(BorrowedToolProgress<'a>),
    ToolEvent(BorrowedToolEvent<'a>),
}

/// Attempts to deserialize a hot SSE payload (`session.text.delta`, `session.reasoning.delta`,
/// `session.step.streamed`, `session.tool.progress`, or `server.heartbeat`) directly into
/// borrowed slices with zero `serde_json::Value` DOM allocation. Returns `None` for any
/// non-matching event type, unknown or nested field, lone UTF-16 surrogate escape in string
/// fields, out-of-range number, or malformed JSON so the caller runs the lossless `Value` parser
/// with identical error semantics.
pub(super) fn try_parse_borrowed(payload: &str) -> Option<BorrowedEvent<'_>> {
    if !may_be_fast_event(payload) {
        return None;
    }
    serde_json::from_str::<BorrowedEvent<'_>>(payload).ok()
}

#[inline]
fn is_fast_event_tail(tail: &[u8]) -> bool {
    let Some(after) = tail.strip_prefix(b"session.") else {
        return tail.starts_with(b"server.heartbeat\"");
    };
    match after.first().copied() {
        Some(b't') => {
            if let Some(rest) = after.strip_prefix(b"text.") {
                rest.starts_with(b"delta\"")
                    || rest.starts_with(b"started\"")
                    || rest.starts_with(b"ended\"")
            } else if let Some(rest) = after.strip_prefix(b"tool.") {
                rest.starts_with(b"progress\"")
                    || rest.starts_with(b"called\"")
                    || rest.starts_with(b"success\"")
                    || rest.starts_with(b"failed\"")
                    || rest.starts_with(b"input.started\"")
            } else {
                false
            }
        }
        Some(b'r') => after.strip_prefix(b"reasoning.").is_some_and(|rest| {
            rest.starts_with(b"delta\"")
                || rest.starts_with(b"started\"")
                || rest.starts_with(b"ended\"")
        }),
        Some(b'u') => after.starts_with(b"usage.updated\""),
        Some(b's') => after.starts_with(b"step.streamed\""),
        _ => false,
    }
}

fn has_fast_event_marker(s: &str) -> bool {
    // Shortest marker is `"server.heartbeat"` (18 bytes); any `"` at or past `limit` cannot start one.
    const MIN_MARKER_LEN: usize = b"\"server.heartbeat\"".len();
    let bytes = s.as_bytes();
    if bytes.len() < MIN_MARKER_LEN {
        return false;
    }
    let limit = bytes.len() - (MIN_MARKER_LEN - 1);
    let mut pos = 0;
    while let Some(off) = memchr::memchr(b'"', &bytes[pos..limit]) {
        pos += off + 1;
        let tail = &bytes[pos..];
        if tail.first() == Some(&b's') && is_fast_event_tail(tail) {
            return true;
        }
    }
    false
}

fn may_be_fast_event(payload: &str) -> bool {
    const FULL_SCAN_LIMIT: usize = 2048;
    const HEAD_SCAN_BYTES: usize = 1024;
    const TAIL_SCAN_BYTES: usize = 256;
    if payload.len() <= FULL_SCAN_LIMIT {
        has_fast_event_marker(payload)
    } else {
        let head = &payload[..payload.floor_char_boundary(HEAD_SCAN_BYTES)];
        let tail = &payload[payload.ceil_char_boundary(payload.len() - TAIL_SCAN_BYTES)..];
        has_fast_event_marker(head) || has_fast_event_marker(tail)
    }
}
