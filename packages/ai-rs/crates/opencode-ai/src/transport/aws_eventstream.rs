//! AWS binary event-stream (`application/vnd.amazon.eventstream`) incremental decoder.
//!
//! Port of `packages/ai/src/protocols/bedrock-event-stream.ts` — validates IEEE CRC-32
//! prelude and message checksums, decodes all 10 AWS event-stream header types, strips
//! padding (`p`), and yields typed zero-copy frames (with lazy JSON wrapping only when requested).

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use serde_json::{Map, Value, json};

use crate::classify::reported_code;
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::transport::TimedBodyStream;

const MIN_FRAME_LEN: usize = 16;

/// Precomputed IEEE 802.3 CRC-32 lookup table (polynomial `0xEDB8_8320`, reflected).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute standard IEEE CRC-32 matching AWS Event-Stream prelude and message checksums.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Typed AWS binary event-stream decode error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EventStreamError {
    #[error("Frame length {len} is smaller than minimum {MIN_FRAME_LEN}")]
    TooShort { len: usize },
    #[error("Frame length mismatch: header says {declared}, slice has {actual}")]
    LengthMismatch { declared: usize, actual: usize },
    #[error("Prelude CRC mismatch: expected {expected:#010x}, computed {computed:#010x}")]
    PreludeCrcMismatch { expected: u32, computed: u32 },
    #[error("Headers length {headers_len} exceeds frame capacity {capacity}")]
    HeadersOutOfBounds { headers_len: usize, capacity: usize },
    #[error("Message CRC mismatch: expected {expected:#010x}, computed {computed:#010x}")]
    MessageCrcMismatch { expected: u32, computed: u32 },
    #[error("Truncated event-stream header name")]
    TruncatedHeaderName,
    #[error("Invalid UTF-8 in header name: {0}")]
    InvalidHeaderNameUtf8(String),
    #[error("Truncated event-stream header value")]
    TruncatedHeaderValue,
    #[error("Invalid UTF-8 in string header `{name}`: {detail}")]
    InvalidHeaderStringUtf8 { name: String, detail: String },
    #[error("Unsupported event-stream header type {0}")]
    UnsupportedHeaderType(u8),
}

/// Typed AWS binary event-stream header value (all 10 wire types, without JSON allocations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeaderValue {
    Boolean(bool),
    Byte(i8),
    Short(i16),
    Integer(i32),
    Long(i64),
    Binary(Bytes),
    String(String),
    Timestamp(i64),
    Uuid([u8; 16]),
}

impl HeaderValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Boolean(v) => json!({ "type": "boolean", "value": v }),
            Self::Byte(v) => json!({ "type": "byte", "value": v }),
            Self::Short(v) => json!({ "type": "short", "value": v }),
            Self::Integer(v) => json!({ "type": "integer", "value": v }),
            Self::Long(v) => json!({ "type": "long", "value": v }),
            Self::Binary(v) => json!({ "type": "binary", "value": STANDARD.encode(v) }),
            Self::String(v) => json!({ "type": "string", "value": v }),
            Self::Timestamp(v) => json!({ "type": "timestamp", "value": v }),
            Self::Uuid(b) => {
                let uuid = format!(
                    "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    b[0],
                    b[1],
                    b[2],
                    b[3],
                    b[4],
                    b[5],
                    b[6],
                    b[7],
                    b[8],
                    b[9],
                    b[10],
                    b[11],
                    b[12],
                    b[13],
                    b[14],
                    b[15]
                );
                json!({ "type": "uuid", "value": uuid })
            }
        }
    }
}

fn headers_to_json_map(headers: &[(String, HeaderValue)]) -> Map<String, Value> {
    headers
        .iter()
        .map(|(name, value)| (name.clone(), value.to_json()))
        .collect()
}

fn find_header_str<'a>(headers: &'a [(String, HeaderValue)], key: &str) -> Option<&'a str> {
    headers
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.as_str())
}

/// Decoded single AWS event-stream frame ready for protocol-level interpretation.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub struct EventStreamFrame {
    /// Rewrapped JSON object (`{ "<event-type>": { ... } }` or `{ "exception": { "type": ..., "details": ... } }`).
    pub event: Value,
    /// Diagnostic JSON envelope `{"headers": ..., "body": "<utf8>"}` matching TS `rawBody`.
    pub raw_body: String,
}

/// Decoded raw frame before JSON payload parsing.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedRawFrame {
    pub headers: Map<String, Value>,
    pub payload: Vec<u8>,
}

/// Zero-copy typed event-stream frame for hot-path protocol decoders (such as Bedrock Converse).
#[derive(Debug, Clone)]
pub(crate) enum TypedEventKind {
    Event { event_type: String },
    Exception { exception_type: String },
}

#[derive(Debug, Clone)]
pub(crate) struct TypedEventStreamFrame {
    pub kind: TypedEventKind,
    pub headers: Vec<(String, HeaderValue)>,
    pub payload: Bytes,
}

impl TypedEventStreamFrame {
    /// Build the diagnostic `{"headers": ..., "body": "<utf8>"}` envelope lazily (error paths only).
    pub(crate) fn diagnostic_raw_body(&self) -> String {
        let payload = String::from_utf8_lossy(&self.payload);
        serde_json::to_string(&json!({
            "headers": headers_to_json_map(&self.headers),
            "body": payload.as_ref(),
        }))
        .unwrap_or_default()
    }

    /// Build the wrapped JSON value lazily (only when `include_raw` is requested or on error).
    pub(crate) fn to_wrapped_json(&self) -> std::result::Result<Value, serde_json::Error> {
        let mut obj: Map<String, Value> = serde_json::from_slice(&self.payload)?;
        obj.remove("p");
        Ok(match &self.kind {
            TypedEventKind::Exception { exception_type } => json!({
                "exception": {
                    "type": exception_type,
                    "details": Value::Object(obj),
                }
            }),
            TypedEventKind::Event { event_type } => {
                let mut outer = Map::with_capacity(1);
                outer.insert(event_type.clone(), Value::Object(obj));
                Value::Object(outer)
            }
        })
    }
}

/// Encode string headers and payload bytes into a valid AWS binary event-stream frame with CRC-32 checksums.
#[cfg(test)]
pub(crate) fn encode_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut header_bytes = Vec::new();
    for (name, value) in headers {
        let name_b = name.as_bytes();
        let val_b = value.as_bytes();
        debug_assert!(name_b.len() <= u8::MAX as usize);
        debug_assert!(val_b.len() <= u16::MAX as usize);
        header_bytes.push(name_b.len() as u8);
        header_bytes.extend_from_slice(name_b);
        header_bytes.push(7u8); // string header type
        header_bytes.extend_from_slice(&(val_b.len() as u16).to_be_bytes());
        header_bytes.extend_from_slice(val_b);
    }

    let total_len = (MIN_FRAME_LEN + header_bytes.len() + payload.len()) as u32;
    let headers_len = header_bytes.len() as u32;

    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&headers_len.to_be_bytes());
    let prelude_crc = crc32(&frame[0..8]);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(payload);
    let message_crc = crc32(&frame);
    frame.extend_from_slice(&message_crc.to_be_bytes());
    frame
}

pub(crate) fn decode_typed_frame(
    frame: &Bytes,
) -> std::result::Result<(Vec<(String, HeaderValue)>, Bytes), EventStreamError> {
    if frame.len() < MIN_FRAME_LEN {
        return Err(EventStreamError::TooShort { len: frame.len() });
    }
    let total_len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    if total_len != frame.len() {
        return Err(EventStreamError::LengthMismatch {
            declared: total_len,
            actual: frame.len(),
        });
    }
    let headers_len = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]) as usize;
    let prelude_crc = u32::from_be_bytes([frame[8], frame[9], frame[10], frame[11]]);
    let computed_prelude = crc32(&frame[0..8]);
    if prelude_crc != computed_prelude {
        return Err(EventStreamError::PreludeCrcMismatch {
            expected: prelude_crc,
            computed: computed_prelude,
        });
    }

    let capacity = total_len - MIN_FRAME_LEN;
    if headers_len > capacity {
        return Err(EventStreamError::HeadersOutOfBounds {
            headers_len,
            capacity,
        });
    }

    let message_crc = u32::from_be_bytes([
        frame[total_len - 4],
        frame[total_len - 3],
        frame[total_len - 2],
        frame[total_len - 1],
    ]);
    let computed_message = crc32(&frame[0..total_len - 4]);
    if message_crc != computed_message {
        return Err(EventStreamError::MessageCrcMismatch {
            expected: message_crc,
            computed: computed_message,
        });
    }

    let headers = decode_typed_headers(frame, 12, 12 + headers_len)?;
    let payload = frame.slice(12 + headers_len..total_len - 4);
    Ok((headers, payload))
}

/// Decode one complete AWS event-stream frame slice, verifying length bounds and both CRC-32 checksums.
#[cfg(test)]
pub(crate) fn decode_raw_frame(frame: &[u8]) -> crate::error::Result<DecodedRawFrame> {
    let bytes = Bytes::copy_from_slice(frame);
    let (headers, payload) = decode_typed_frame(&bytes).map_err(|err| {
        crate::error::AiError::invalid_output("aws-eventstream", err.to_string(), None)
    })?;
    Ok(DecodedRawFrame {
        headers: headers_to_json_map(&headers),
        payload: payload.to_vec(),
    })
}

fn decode_typed_headers(
    frame: &Bytes,
    start: usize,
    end: usize,
) -> std::result::Result<Vec<(String, HeaderValue)>, EventStreamError> {
    let bytes = &frame[start..end];
    let mut pos = 0usize;
    let mut headers = Vec::with_capacity(4);
    while let Some(&name_len_byte) = bytes.get(pos) {
        let name_len = name_len_byte as usize;
        pos += 1;
        let Some(name_and_type) = bytes.get(pos..).and_then(|rest| rest.get(..name_len + 1)) else {
            return Err(EventStreamError::TruncatedHeaderName);
        };
        let (&value_type, name_bytes) = name_and_type
            .split_last()
            .ok_or(EventStreamError::TruncatedHeaderName)?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|e| EventStreamError::InvalidHeaderNameUtf8(e.to_string()))?
            .to_owned();
        pos += name_len + 1;

        let value = match value_type {
            0 => HeaderValue::Boolean(true),
            1 => HeaderValue::Boolean(false),
            2 => HeaderValue::Byte(take_bytes(bytes, &mut pos, 1)?[0] as i8),
            3 => {
                let b = take_bytes(bytes, &mut pos, 2)?;
                HeaderValue::Short(i16::from_be_bytes([b[0], b[1]]))
            }
            4 => {
                let b = take_bytes(bytes, &mut pos, 4)?;
                HeaderValue::Integer(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            }
            5 => {
                let b = take_bytes(bytes, &mut pos, 8)?;
                HeaderValue::Long(i64::from_be_bytes([
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                ]))
            }
            6 => {
                let len_b = take_bytes(bytes, &mut pos, 2)?;
                let len = u16::from_be_bytes([len_b[0], len_b[1]]) as usize;
                let value_start = start + pos;
                let _ = take_bytes(bytes, &mut pos, len)?;
                HeaderValue::Binary(frame.slice(value_start..value_start + len))
            }
            7 => {
                let len_b = take_bytes(bytes, &mut pos, 2)?;
                let len = u16::from_be_bytes([len_b[0], len_b[1]]) as usize;
                let data = take_bytes(bytes, &mut pos, len)?;
                let text = std::str::from_utf8(data).map_err(|e| {
                    EventStreamError::InvalidHeaderStringUtf8 {
                        name: name.clone(),
                        detail: e.to_string(),
                    }
                })?;
                HeaderValue::String(text.to_owned())
            }
            8 => {
                let b = take_bytes(bytes, &mut pos, 8)?;
                HeaderValue::Timestamp(i64::from_be_bytes([
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                ]))
            }
            9 => {
                let b = take_bytes(bytes, &mut pos, 16)?;
                let mut uuid = [0u8; 16];
                uuid.copy_from_slice(b);
                HeaderValue::Uuid(uuid)
            }
            other => return Err(EventStreamError::UnsupportedHeaderType(other)),
        };
        headers.push((name, value));
    }
    Ok(headers)
}

fn take_bytes<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    len: usize,
) -> std::result::Result<&'a [u8], EventStreamError> {
    let slice = bytes
        .get(*pos..)
        .and_then(|rest| rest.get(..len))
        .ok_or(EventStreamError::TruncatedHeaderValue)?;
    *pos += len;
    Ok(slice)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventStreamPhase {
    Reading,
    Done,
}

/// Zero-copy incremental AWS binary event-stream decoder yielding typed frames without
/// allocating JSON objects for binary headers or cloning payloads.
pub(crate) struct TypedAwsEventStream {
    inner: TimedBodyStream,
    route: &'static str,
    http: Option<HttpContext>,
    buf: BytesMut,
    pending: VecDeque<TypedEventStreamFrame>,
    phase: EventStreamPhase,
}

impl TypedAwsEventStream {
    pub(crate) fn new(
        inner: TimedBodyStream,
        route: &'static str,
        http: Option<HttpContext>,
    ) -> Self {
        Self {
            inner,
            route,
            http,
            buf: BytesMut::new(),
            pending: VecDeque::new(),
            phase: EventStreamPhase::Reading,
        }
    }

    fn drain_frames(&mut self) -> Result<()> {
        while self.buf.len() >= 4 {
            let total_len =
                u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
            if total_len < MIN_FRAME_LEN {
                let preview_len = self.buf.len().min(64);
                return Err(self.invalid_output(
                    format!(
                        "Failed to decode Bedrock Converse event-stream frame: invalid total length {total_len}"
                    ),
                    Some(STANDARD.encode(&self.buf[..preview_len])),
                ));
            }
            if self.buf.len() < total_len {
                break;
            }
            let frame_bytes = self.buf.split_to(total_len).freeze();
            let (headers, payload) = decode_typed_frame(&frame_bytes).map_err(|err| {
                self.invalid_output(
                    format!("Failed to decode Bedrock Converse event-stream frame: {err}"),
                    Some(STANDARD.encode(&frame_bytes)),
                )
            })?;

            let message_type = find_header_str(&headers, ":message-type");
            if message_type == Some("error") {
                let code = find_header_str(&headers, ":error-code");
                let message = find_header_str(&headers, ":error-message");
                let combined = [code, message]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(": ");
                let err_msg = if combined.is_empty() {
                    "Bedrock Converse event-stream error".to_owned()
                } else {
                    combined
                };
                let raw_body = serde_json::to_string(&json!({
                    "headers": headers_to_json_map(&headers),
                    "body": String::from_utf8_lossy(&payload).as_ref(),
                }))
                .unwrap_or_default();
                return Err(self.invalid_output(err_msg, Some(raw_body)));
            }

            let kind = match message_type {
                Some("event") => match find_header_str(&headers, ":event-type") {
                    Some(et) => TypedEventKind::Event {
                        event_type: et.to_owned(),
                    },
                    None => continue,
                },
                Some("exception") => match find_header_str(&headers, ":exception-type") {
                    Some(et) => TypedEventKind::Exception {
                        exception_type: et.to_owned(),
                    },
                    None => continue,
                },
                _ => continue,
            };
            if payload.is_empty() {
                continue;
            }

            self.pending.push_back(TypedEventStreamFrame {
                kind,
                headers,
                payload,
            });
        }
        Ok(())
    }

    fn invalid_output(&self, message: String, body: Option<String>) -> AiError {
        let code = reported_code(body.as_deref(), self.http.as_ref());
        AiError::new(
            AiErrorReason::InvalidOutput {
                route: Some(self.route.to_owned()),
            },
            message,
        )
        .with_body(body)
        .with_http(self.http.clone())
        .with_code(code)
    }
}

impl Stream for TypedAwsEventStream {
    type Item = Result<TypedEventStreamFrame>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(frame) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(frame)));
            }
            if this.phase == EventStreamPhase::Done {
                return Poll::Ready(None);
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    this.buf.extend_from_slice(&chunk);
                    if let Err(err) = this.drain_frames() {
                        this.pending.clear();
                        this.phase = EventStreamPhase::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    this.pending.clear();
                    this.phase = EventStreamPhase::Done;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.phase = EventStreamPhase::Done;
                    if !this.buf.is_empty() {
                        return Poll::Ready(Some(Err(AiError::new(AiErrorReason::Provider { problem: ProviderProblem::IncompleteStream, retry_after: None }, format!(
                                "Incomplete Bedrock Converse event-stream frame: {} buffered bytes remain at end of stream",
                                this.buf.len()
                            )).with_body(Some(STANDARD.encode(&this.buf))).with_http(this.http.clone()))));
                    }
                    return Poll::Ready(None);
                }
            }
        }
    }
}

/// Incremental AWS binary event-stream decoder over an async [`TimedBodyStream`].
#[cfg(test)]
pub struct AwsEventStream {
    inner: TypedAwsEventStream,
}

#[cfg(test)]
impl AwsEventStream {
    pub fn new(inner: TimedBodyStream, route: &'static str, http: Option<HttpContext>) -> Self {
        Self {
            inner: TypedAwsEventStream::new(inner, route, http),
        }
    }
}

#[cfg(test)]
impl Stream for AwsEventStream {
    type Item = Result<EventStreamFrame>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Some(Ok(typed))) => {
                let raw_body = typed.diagnostic_raw_body();
                match typed.to_wrapped_json() {
                    Ok(event) => Poll::Ready(Some(Ok(EventStreamFrame { event, raw_body }))),
                    Err(err) => {
                        this.inner.pending.clear();
                        this.inner.phase = EventStreamPhase::Done;
                        Poll::Ready(Some(Err(this.inner.invalid_output(
                            format!("Failed to parse Bedrock Converse event-stream payload: {err}"),
                            Some(raw_body),
                        ))))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    fn body_from_chunks(chunks: Vec<Vec<u8>>) -> TimedBodyStream {
        Box::pin(futures_util::stream::iter(
            chunks.into_iter().map(|c| Ok(Bytes::from(c))),
        ))
    }

    fn header_str<'a>(headers: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
        headers
            .get(key)
            .and_then(Value::as_object)
            .and_then(|o| o.get("value"))
            .and_then(Value::as_str)
    }

    #[test]
    fn crc32_matches_standard_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn round_trips_encoded_frame_and_detects_crc_corruption() {
        let frame = encode_frame(
            &[
                (":message-type", "event"),
                (":event-type", "messageStart"),
                (":content-type", "application/json"),
            ],
            br#"{"role":"assistant"}"#,
        );
        let decoded = decode_raw_frame(&frame).unwrap();
        assert_eq!(
            header_str(&decoded.headers, ":event-type"),
            Some("messageStart")
        );
        assert_eq!(decoded.payload, br#"{"role":"assistant"}"#);

        // Corrupt prelude CRC
        let mut bad_prelude = frame.clone();
        bad_prelude[9] ^= 0xFF;
        assert!(
            decode_raw_frame(&bad_prelude)
                .unwrap_err()
                .message()
                .contains("Prelude CRC")
        );

        // Corrupt message CRC
        let mut bad_msg = frame;
        let last = bad_msg.len() - 1;
        bad_msg[last] ^= 0x01;
        assert!(
            decode_raw_frame(&bad_msg)
                .unwrap_err()
                .message()
                .contains("Message CRC")
        );
    }

    #[tokio::test]
    async fn decodes_split_1_byte_chunks_strips_padding_and_wraps_events() {
        let f1 = encode_frame(
            &[
                (":message-type", "event"),
                (":event-type", "contentBlockDelta"),
            ],
            br#"{"contentBlockIndex":0,"delta":{"text":"Hi"},"p":"padding"}"#,
        );
        let f2 = encode_frame(
            &[
                (":message-type", "exception"),
                (":exception-type", "throttlingException"),
            ],
            br#"{"message":"Slow down"}"#,
        );
        let mut all = f1;
        all.extend_from_slice(&f2);
        let chunks: Vec<Vec<u8>> = all.chunks(1).map(|c| c.to_vec()).collect();

        let mut stream = AwsEventStream::new(body_from_chunks(chunks), "bedrock-converse", None);
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(
            first.event,
            json!({ "contentBlockDelta": { "contentBlockIndex": 0, "delta": { "text": "Hi" } } })
        );
        let second = stream.next().await.unwrap().unwrap();
        assert_eq!(
            second.event,
            json!({ "exception": { "type": "throttlingException", "details": { "message": "Slow down" } } })
        );
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn rejects_truncated_trailing_bytes_as_incomplete_stream() {
        let mut frame = encode_frame(
            &[(":message-type", "event"), (":event-type", "messageStop")],
            br#"{"stopReason":"end_turn"}"#,
        );
        frame.extend_from_slice(&[0, 0, 0, 40, 0, 0]);
        let mut stream =
            AwsEventStream::new(body_from_chunks(vec![frame]), "bedrock-converse", None);
        assert!(stream.next().await.unwrap().is_ok());
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::IncompleteStream,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn rejects_unmodeled_error_frame_and_malformed_json_with_headers() {
        let err_frame = encode_frame(
            &[
                (":message-type", "error"),
                (":error-code", "BadStream"),
                (":error-message", "Stream failed"),
            ],
            b"",
        );
        let mut stream =
            AwsEventStream::new(body_from_chunks(vec![err_frame]), "bedrock-converse", None);
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        assert_eq!(err.message(), "BadStream: Stream failed");

        let bad_json = encode_frame(
            &[(":message-type", "event"), (":event-type", "messageStart")],
            br#"{"malformed":"#,
        );
        let mut stream =
            AwsEventStream::new(body_from_chunks(vec![bad_json]), "bedrock-converse", None);
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        assert!(err.body().is_some());
    }

    #[tokio::test]
    async fn stream_does_not_yield_buffered_frames_after_error() {
        let valid = encode_frame(
            &[(":message-type", "event"), (":event-type", "messageStart")],
            br#"{"role":"assistant"}"#,
        );
        let err_frame = encode_frame(
            &[
                (":message-type", "error"),
                (":error-code", "BadStream"),
                (":error-message", "boom"),
            ],
            b"",
        );
        let mut chunk = valid.clone();
        chunk.extend_from_slice(&err_frame);
        let mut typed =
            TypedAwsEventStream::new(body_from_chunks(vec![chunk]), "bedrock-converse", None);
        assert!(typed.next().await.unwrap().is_err());
        assert!(typed.next().await.is_none());

        let bad_json = encode_frame(
            &[(":message-type", "event"), (":event-type", "messageStart")],
            br#"{"malformed":"#,
        );
        let mut wrapped_chunk = bad_json;
        wrapped_chunk.extend_from_slice(&valid);
        let mut wrapped = AwsEventStream::new(
            body_from_chunks(vec![wrapped_chunk]),
            "bedrock-converse",
            None,
        );
        assert!(wrapped.next().await.unwrap().is_err());
        assert!(wrapped.next().await.is_none());
    }
}
