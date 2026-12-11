//! AWS binary event-stream (`application/vnd.amazon.eventstream`) incremental decoder.
//!
//! Port of `packages/ai/src/protocols/bedrock-event-stream.ts` — validates IEEE CRC-32
//! prelude and message checksums, decodes all 10 AWS event-stream header types, strips
//! padding (`p`), and rewraps each JSON payload under its `:event-type` or `exception` key.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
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
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Decoded single AWS event-stream frame ready for protocol-level interpretation.
#[derive(Debug, Clone, PartialEq)]
pub struct EventStreamFrame {
    /// Rewrapped JSON object (`{ "<event-type>": { ... } }` or `{ "exception": { "type": ..., "details": ... } }`).
    pub event: Value,
    /// Diagnostic JSON envelope `{"headers": ..., "body": "<utf8>"}` matching TS `rawBody`.
    pub raw_body: String,
}

/// Decoded raw frame before JSON payload parsing.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedRawFrame {
    pub headers: Map<String, Value>,
    pub payload: Vec<u8>,
}

/// Encode string headers and payload bytes into a valid AWS binary event-stream frame with CRC-32 checksums.
pub fn encode_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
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

/// Decode one complete AWS event-stream frame slice, verifying length bounds and both CRC-32 checksums.
pub fn decode_raw_frame(frame: &[u8]) -> std::result::Result<DecodedRawFrame, String> {
    if frame.len() < MIN_FRAME_LEN {
        return Err(format!(
            "Frame length {} is smaller than minimum {MIN_FRAME_LEN}",
            frame.len()
        ));
    }
    let total_len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    if total_len != frame.len() {
        return Err(format!(
            "Frame length mismatch: header says {total_len}, slice has {}",
            frame.len()
        ));
    }
    let headers_len = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]) as usize;
    let prelude_crc = u32::from_be_bytes([frame[8], frame[9], frame[10], frame[11]]);
    let computed_prelude = crc32(&frame[0..8]);
    if prelude_crc != computed_prelude {
        return Err(format!(
            "Prelude CRC mismatch: expected {prelude_crc:#010x}, computed {computed_prelude:#010x}"
        ));
    }

    if headers_len > total_len - MIN_FRAME_LEN {
        return Err(format!(
            "Headers length {headers_len} exceeds frame capacity {}",
            total_len - MIN_FRAME_LEN
        ));
    }

    let message_crc = u32::from_be_bytes([
        frame[total_len - 4],
        frame[total_len - 3],
        frame[total_len - 2],
        frame[total_len - 1],
    ]);
    let computed_message = crc32(&frame[0..total_len - 4]);
    if message_crc != computed_message {
        return Err(format!(
            "Message CRC mismatch: expected {message_crc:#010x}, computed {computed_message:#010x}"
        ));
    }

    let headers_slice = &frame[12..12 + headers_len];
    let headers = decode_headers(headers_slice)?;
    let payload = frame[12 + headers_len..total_len - 4].to_vec();
    Ok(DecodedRawFrame { headers, payload })
}

fn decode_headers(bytes: &[u8]) -> std::result::Result<Map<String, Value>, String> {
    let mut pos = 0usize;
    let mut headers = Map::new();
    while pos < bytes.len() {
        let name_len = bytes[pos] as usize;
        pos += 1;
        if pos + name_len + 1 > bytes.len() {
            return Err("Truncated event-stream header name".into());
        }
        let name = std::str::from_utf8(&bytes[pos..pos + name_len])
            .map_err(|e| format!("Invalid UTF-8 in header name: {e}"))?
            .to_owned();
        pos += name_len;
        let value_type = bytes[pos];
        pos += 1;

        let entry = match value_type {
            0 => json!({ "type": "boolean", "value": true }),
            1 => json!({ "type": "boolean", "value": false }),
            2 => {
                let b = take_bytes(bytes, &mut pos, 1)?[0] as i8;
                json!({ "type": "byte", "value": b })
            }
            3 => {
                let b = take_bytes(bytes, &mut pos, 2)?;
                let v = i16::from_be_bytes([b[0], b[1]]);
                json!({ "type": "short", "value": v })
            }
            4 => {
                let b = take_bytes(bytes, &mut pos, 4)?;
                let v = i32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                json!({ "type": "integer", "value": v })
            }
            5 => {
                let b = take_bytes(bytes, &mut pos, 8)?;
                let v = i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                json!({ "type": "long", "value": v })
            }
            6 => {
                let len_b = take_bytes(bytes, &mut pos, 2)?;
                let len = u16::from_be_bytes([len_b[0], len_b[1]]) as usize;
                let data = take_bytes(bytes, &mut pos, len)?;
                json!({ "type": "binary", "value": STANDARD.encode(data) })
            }
            7 => {
                let len_b = take_bytes(bytes, &mut pos, 2)?;
                let len = u16::from_be_bytes([len_b[0], len_b[1]]) as usize;
                let data = take_bytes(bytes, &mut pos, len)?;
                let text = std::str::from_utf8(data)
                    .map_err(|e| format!("Invalid UTF-8 in string header `{name}`: {e}"))?;
                json!({ "type": "string", "value": text })
            }
            8 => {
                let b = take_bytes(bytes, &mut pos, 8)?;
                let ms = i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                json!({ "type": "timestamp", "value": ms })
            }
            9 => {
                let b = take_bytes(bytes, &mut pos, 16)?;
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
            other => return Err(format!("Unsupported event-stream header type {other}")),
        };
        headers.insert(name, entry);
    }
    Ok(headers)
}

fn take_bytes<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    len: usize,
) -> std::result::Result<&'a [u8], String> {
    if *pos + len > bytes.len() {
        return Err("Truncated event-stream header value".into());
    }
    let slice = &bytes[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn header_str<'a>(headers: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    headers
        .get(key)
        .and_then(Value::as_object)
        .and_then(|o| o.get("value"))
        .and_then(Value::as_str)
}

/// Incremental AWS binary event-stream decoder over an async [`TimedBodyStream`].
pub struct AwsEventStream {
    inner: TimedBodyStream,
    route: &'static str,
    http: Option<HttpContext>,
    buf: Vec<u8>,
    offset: usize,
    pending: VecDeque<EventStreamFrame>,
    done: bool,
}

impl AwsEventStream {
    pub fn new(inner: TimedBodyStream, route: &'static str, http: Option<HttpContext>) -> Self {
        Self {
            inner,
            route,
            http,
            buf: Vec::new(),
            offset: 0,
            pending: VecDeque::new(),
            done: false,
        }
    }

    fn append_chunk(&mut self, chunk: &[u8]) {
        if self.offset > 0 {
            self.buf.drain(..self.offset);
            self.offset = 0;
        }
        self.buf.extend_from_slice(chunk);
    }

    fn drain_frames(&mut self) -> Result<()> {
        while self.buf.len() - self.offset >= 4 {
            let view = &self.buf[self.offset..];
            let total_len = u32::from_be_bytes([view[0], view[1], view[2], view[3]]) as usize;
            if total_len < MIN_FRAME_LEN {
                return Err(self.invalid_output(
                    format!(
                        "Failed to decode Bedrock Converse event-stream frame: invalid total length {total_len}"
                    ),
                    Some(STANDARD.encode(&view[..view.len().min(64)])),
                ));
            }
            if view.len() < total_len {
                break;
            }
            let frame_slice = &view[..total_len];
            let decoded = decode_raw_frame(frame_slice).map_err(|err| {
                self.invalid_output(
                    format!("Failed to decode Bedrock Converse event-stream frame: {err}"),
                    Some(STANDARD.encode(frame_slice)),
                )
            })?;
            self.offset += total_len;

            let payload = String::from_utf8_lossy(&decoded.payload).into_owned();
            let raw_body = serde_json::to_string(&json!({
                "headers": decoded.headers,
                "body": payload,
            }))
            .unwrap_or_default();

            let message_type = header_str(&decoded.headers, ":message-type");
            if message_type == Some("error") {
                let code = header_str(&decoded.headers, ":error-code");
                let message = header_str(&decoded.headers, ":error-message");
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
                return Err(self.invalid_output(err_msg, Some(raw_body)));
            }

            let event_type = match message_type {
                Some("event") => header_str(&decoded.headers, ":event-type"),
                Some("exception") => header_str(&decoded.headers, ":exception-type"),
                _ => None,
            };
            let Some(event_type) = event_type else {
                continue;
            };
            if payload.is_empty() {
                continue;
            }

            let parsed: Value = serde_json::from_str(&payload).map_err(|err| {
                self.invalid_output(
                    format!("Failed to parse Bedrock Converse event-stream payload: {err}"),
                    Some(raw_body.clone()),
                )
            })?;
            let Value::Object(mut obj) = parsed else {
                return Err(self.invalid_output(
                    "Failed to parse Bedrock Converse event-stream payload".to_owned(),
                    Some(raw_body),
                ));
            };
            // Drop AWS event-stream short-payload padding field `p`.
            obj.remove("p");

            let wrapped = if message_type == Some("exception") {
                json!({
                    "exception": {
                        "type": event_type,
                        "details": Value::Object(obj),
                    }
                })
            } else {
                let mut outer = Map::new();
                outer.insert(event_type.to_owned(), Value::Object(obj));
                Value::Object(outer)
            };

            self.pending.push_back(EventStreamFrame {
                event: wrapped,
                raw_body,
            });
        }
        Ok(())
    }

    fn invalid_output(&self, message: String, body: Option<String>) -> AiError {
        let code = reported_code(body.as_deref(), self.http.as_ref());
        AiError::new(AiErrorReason::InvalidOutput {
            message,
            body,
            http: self.http.clone(),
            code,
            route: Some(self.route.to_owned()),
        })
    }
}

impl Stream for AwsEventStream {
    type Item = Result<EventStreamFrame>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(frame) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(frame)));
            }
            if this.done {
                return Poll::Ready(None);
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    this.append_chunk(&chunk);
                    if let Err(err) = this.drain_frames() {
                        this.done = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    let remaining = &this.buf[this.offset..];
                    if !remaining.is_empty() {
                        return Poll::Ready(Some(Err(AiError::new(AiErrorReason::Provider {
                            message: format!(
                                "Incomplete Bedrock Converse event-stream frame: {} buffered bytes remain at end of stream",
                                remaining.len()
                            ),
                            body: Some(STANDARD.encode(remaining)),
                            http: this.http.clone(),
                            code: None,
                            problem: ProviderProblem::IncompleteStream,
                            retry_after_ms: None,
                        }))));
                    }
                    return Poll::Ready(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures_util::StreamExt;

    fn body_from_chunks(chunks: Vec<Vec<u8>>) -> TimedBodyStream {
        Box::pin(futures_util::stream::iter(
            chunks.into_iter().map(|c| Ok(Bytes::from(c))),
        ))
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
                .contains("Prelude CRC")
        );

        // Corrupt message CRC
        let mut bad_msg = frame;
        let last = bad_msg.len() - 1;
        bad_msg[last] ^= 0x01;
        assert!(
            decode_raw_frame(&bad_msg)
                .unwrap_err()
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
        assert_eq!(err.reason().message(), "BadStream: Stream failed");

        let bad_json = encode_frame(
            &[(":message-type", "event"), (":event-type", "messageStart")],
            br#"{"malformed":"#,
        );
        let mut stream =
            AwsEventStream::new(body_from_chunks(vec![bad_json]), "bedrock-converse", None);
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::InvalidOutput { body: Some(_), .. }
        ));
    }
}
