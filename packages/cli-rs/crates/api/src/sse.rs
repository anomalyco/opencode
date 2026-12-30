//! SSE `data:` lines join with newlines; blank lines end a block. The last `event:` line names the block; the
//! reserved failure event ends the stream with `StreamFailure`. The 16 MiB buffer limit counts UTF-16 code units.
//! Every chunk, including a keepalive, signals activity.

use std::collections::VecDeque;
use std::fmt;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use opencode_api_types::de::well_formed;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The largest buffered event, as `maxSseEventBytes` in the TypeScript client.
pub const MAX_EVENT_UNITS: usize = 16 * 1024 * 1024;

/// Effect's HttpApi server ends a failed stream with this reserved event, carrying the encoded Cause.
const STREAM_FAILURE_EVENT: &str = "effect/http-api/stream/failure";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Reading the body failed. Displays as the TypeScript `ClientError` does: `Transport: <cause>`.
    #[error("Transport: {0}")]
    Transport(String),
    /// A `data:` payload is not valid JSON for the event type.
    #[error("MalformedResponse: {0}")]
    MalformedResponse(String),
    #[error("SseEventTooLarge")]
    EventTooLarge,
    /// The server ended the stream with the reserved stream failure event, carrying its encoded Cause.
    #[error("StreamFailure{}", .message.as_deref().filter(|value| !value.is_empty()).map(|value| format!(": {value}")).unwrap_or_default())]
    StreamFailure { cause: Value, message: Option<String> },
}

/// Buffers bytes until a complete line is available, so a UTF-8 code point split across chunks is decoded only once.
#[derive(Default)]
pub struct Decoder {
    /// Bytes of the unterminated last line.
    line: Vec<u8>,
    /// Its length in UTF-16 code units, and the continuation bytes its last lead byte still expects.
    line_units: usize,
    owed: u8,
    /// `data:` values of the open block, joined with newlines.
    data: String,
    /// Whether the open block has a `data:` line, so an empty value still adds a newline.
    has_data: bool,
    /// The `event:` value of the open block; the last `event:` line wins, as the TypeScript reader's `findLast`.
    event: String,
    /// Length of the open block's complete lines, newlines included, in bytes.
    block_bytes: usize,
    /// The same length in UTF-16 code units.
    block_units: usize,
    /// A trailing CR held back because the next chunk may start with LF.
    carriage_return: bool,
    started: bool,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a chunk and appends the frames of the blocks it completes to `payloads`: a payload, or the error
    /// of a reserved stream failure event.
    pub fn push(&mut self, chunk: &[u8], payloads: &mut VecDeque<Result<String, Error>>) -> Result<(), Error> {
        // As the TypeScript reader, check the open text plus the raw chunk before normalizing it. A UTF-16
        // unit count never exceeds the byte count, so the units are counted only when the bytes pass the limit.
        let carriage_return = usize::from(self.carriage_return);
        if self.block_bytes + self.line.len() + carriage_return + chunk.len() > MAX_EVENT_UNITS
            && self.block_units + self.line_units + carriage_return + utf16_units(chunk, &mut self.owed.clone())
                > MAX_EVENT_UNITS
        {
            return Err(Error::EventTooLarge);
        }
        let mut rest = chunk;
        if self.carriage_return && !rest.is_empty() {
            self.carriage_return = false;
            rest = rest.strip_prefix(b"\n").unwrap_or(rest);
            self.end_line(&[], payloads);
        }
        while let Some(index) = memchr::memchr2(b'\n', b'\r', rest) {
            if rest[index] == b'\r' && index + 1 == rest.len() {
                self.extend_line(&rest[..index]);
                self.carriage_return = true;
                return Ok(());
            }
            let crlf = rest[index] == b'\r' && rest[index + 1] == b'\n';
            self.end_line(&rest[..index], payloads);
            rest = &rest[index + 1 + usize::from(crlf)..];
        }
        self.extend_line(rest);
        Ok(())
    }

    fn extend_line(&mut self, bytes: &[u8]) {
        self.line_units += utf16_units(bytes, &mut self.owed);
        self.line.extend_from_slice(bytes);
    }

    /// Ends the stream: an unterminated last block still counts, as in the TypeScript reader.
    pub fn finish(&mut self, payloads: &mut VecDeque<Result<String, Error>>) {
        if std::mem::take(&mut self.carriage_return) || !self.line.is_empty() {
            self.end_line(&[], payloads);
        }
        self.dispatch(payloads);
    }

    /// Ends the line made of the buffered bytes and `tail`, keeping the buffer's capacity.
    fn end_line(&mut self, tail: &[u8], payloads: &mut VecDeque<Result<String, Error>>) {
        (self.line_units, self.owed) = (0, 0);
        if self.line.is_empty() {
            return self.decode_line(tail, payloads);
        }
        let mut line = std::mem::take(&mut self.line);
        line.extend_from_slice(tail);
        self.decode_line(&line, payloads);
        line.clear();
        self.line = line;
    }

    /// Decodes a complete line: an empty one ends the block, a `data:` line adds to it, an `event:` line
    /// names it.
    fn decode_line(&mut self, line: &[u8], payloads: &mut VecDeque<Result<String, Error>>) {
        let mut bytes = line;
        if !std::mem::replace(&mut self.started, true) {
            bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        }
        if bytes.is_empty() {
            self.dispatch(payloads);
            return;
        }
        self.block_bytes += line.len() + 1;
        self.block_units += utf16_units(line, &mut 0) + 1;
        // The prefix is ASCII, so decoding only the value gives the same text as decoding the whole line.
        if let Some(value) = bytes.strip_prefix(b"data:") {
            let value = String::from_utf8_lossy(value);
            if std::mem::replace(&mut self.has_data, true) {
                self.data.push('\n');
            }
            self.data.push_str(value.trim_start_matches(js_whitespace));
        }
        if let Some(value) = bytes.strip_prefix(b"event:") {
            let value = String::from_utf8_lossy(value);
            self.event.clear();
            self.event.push_str(value.trim_matches(js_whitespace));
        }
    }

    fn dispatch(&mut self, payloads: &mut VecDeque<Result<String, Error>>) {
        self.block_bytes = 0;
        self.block_units = 0;
        self.has_data = false;
        let event = std::mem::take(&mut self.event);
        if self.data.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.data);
        if event != STREAM_FAILURE_EVENT {
            payloads.push_back(Ok(data));
            return;
        }
        let cause = match decode::<Value>(&data) {
            Ok(cause) => cause,
            Err(error) => {
                payloads.push_back(Err(error));
                return;
            }
        };
        payloads.push_back(Err(Error::StreamFailure { message: failure_message(&cause), cause }));
    }
}

/// JavaScript's `trim` and `trimStart` white space: Unicode white space without U+0085, and the BOM.
fn js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// UTF-16 code units of UTF-8 bytes, counted per lead byte so a split code point counts once. `owed` carries the
/// continuation bytes the last lead byte still expects; any other continuation byte counts as the U+FFFD it decodes to.
fn utf16_units(bytes: &[u8], owed: &mut u8) -> usize {
    if bytes.is_ascii() {
        if !bytes.is_empty() {
            *owed = 0;
        }
        return bytes.len();
    }
    bytes
        .iter()
        .map(|byte| {
            let (units, next) = match byte {
                0x80..=0xbf if *owed > 0 => (0, *owed - 1),
                0xc2..=0xdf => (1, 1),
                0xe0..=0xef => (1, 2),
                0xf0..=0xf4 => (2, 3),
                _ => (1, 0),
            };
            *owed = next;
            units
        })
        .sum()
}

/// Decodes a response body into events. `activity` runs for every chunk, including keepalive comments
/// that yield no event. The stream ends after the first error.
pub fn events<T, S, E>(body: S, activity: impl FnMut() + Send + 'static) -> impl Stream<Item = Result<T, Error>> + Send
where
    T: DeserializeOwned + Send,
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin,
    E: fmt::Display,
{
    read(body, activity, |payload| decode(&payload))
}

/// Decodes one event's payload. A lone UTF-16 surrogate escape, which `JSON.parse` keeps, decodes as U+FFFD.
pub fn decode<T: DeserializeOwned>(payload: &str) -> Result<T, Error> {
    serde_json::from_str(payload)
        .or_else(|error| match well_formed(payload.as_bytes()) {
            Some(text) => serde_json::from_slice(&text),
            None => Err(error),
        })
        .map_err(|error| Error::MalformedResponse(error.to_string()))
}

/// The first failure's message in an encoded Cause, as the TypeScript client's `streamFailure`: a `Fail`'s
/// error, else a `Die`'s defect, with its string value or its `message` field.
fn failure_message(cause: &Value) -> Option<String> {
    let reasons = cause.as_array().map(Vec::as_slice).unwrap_or_default();
    let tagged = |tag: &str| reasons.iter().find(|item| item.get("_tag").and_then(Value::as_str) == Some(tag));
    let reason = tagged("Fail").or_else(|| tagged("Die"))?;
    let value = match reason.get("_tag").and_then(Value::as_str) {
        Some("Fail") => reason.get("error"),
        _ => reason.get("defect"),
    }?;
    match value {
        Value::String(message) => Some(message.clone()),
        value => value.get("message").and_then(Value::as_str).map(str::to_owned),
    }
}

/// [`events`] with each event's payload, its `data:` text, made an item by `item` instead of [`decode`]. The stream ends
/// after the first error, `item`'s included.
pub fn read<T, S, E, A, F>(body: S, activity: A, item: F) -> impl Stream<Item = Result<T, Error>> + Send
where
    T: Send,
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin,
    E: fmt::Display,
    A: FnMut() + Send + 'static,
    F: FnMut(String) -> Result<T, Error> + Send + 'static,
{
    struct State<S, A, F> {
        body: S,
        activity: A,
        item: F,
        decoder: Decoder,
        ready: VecDeque<Result<String, Error>>,
        ended: bool,
    }
    let state = State { body, activity, item, decoder: Decoder::new(), ready: VecDeque::new(), ended: false };
    futures_util::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(payload) = state.ready.pop_front() {
                let item = match payload {
                    Ok(data) => (state.item)(data),
                    Err(error) => Err(error),
                };
                if item.is_err() {
                    state.ended = true;
                    state.ready.clear();
                }
                return Some((item, state));
            }
            if state.ended {
                return None;
            }
            let decoded = match state.body.next().await {
                Some(Ok(chunk)) => {
                    (state.activity)();
                    state.decoder.push(&chunk, &mut state.ready)
                }
                Some(Err(error)) => Err(Error::Transport(error.to_string())),
                None => {
                    state.ended = true;
                    state.decoder.finish(&mut state.ready);
                    Ok(())
                }
            };
            if let Err(error) = decoded {
                state.ended = true;
                return Some((Err(error), state));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(decoder: &mut Decoder, chunk: &[u8]) -> Result<Vec<Result<String, Error>>, Error> {
        let mut payloads = VecDeque::new();
        decoder.push(chunk, &mut payloads).map(|()| payloads.into())
    }

    #[test]
    fn the_size_limit_counts_utf16_units_of_the_open_event() {
        // 4-byte code points are 2 UTF-16 units each, so this is 2 units per 4 bytes.
        let mut decoder = Decoder::new();
        let emoji = "\u{1f600}".repeat(MAX_EVENT_UNITS / 2 - 3);
        assert!(push(&mut decoder, format!("data:{emoji}").as_bytes()).is_ok());
        assert_eq!(push(&mut decoder, b"xx"), Err(Error::EventTooLarge));
        // Completed blocks no longer count.
        let mut decoder = Decoder::new();
        let half = "x".repeat(MAX_EVENT_UNITS / 2);
        assert!(push(&mut decoder, format!("data:{half}\n\n").as_bytes()).is_ok());
        assert!(push(&mut decoder, format!("data:{half}\n\n").as_bytes()).is_ok());
    }

    #[test]
    fn invalid_utf8_counts_toward_the_limit() {
        // Each stray continuation byte decodes to one U+FFFD; the rest of a sequence started in an earlier chunk does not.
        for (filler, units, chunk) in
            [(&b"\x80"[..], 1, 4096), (b"\xff", 1, 4096), (b"\xe2\x98", 1, 4096), (b"\xf0\x9f\x98\x80", 2, 4093)]
        {
            let mut decoder = Decoder::new();
            let open = [b"data:".as_slice(), &filler.repeat(MAX_EVENT_UNITS / units)].concat();
            let error = open.chunks(chunk).find_map(|chunk| push(&mut decoder, chunk).err());
            assert_eq!(error, Some(Error::EventTooLarge), "{filler:?}");
        }
    }

    #[test]
    fn a_chunk_that_reaches_the_limit_exactly_is_accepted() {
        // A complete line, an open line, and a held CR count; the CR brings the open event to the limit.
        let quarter = MAX_EVENT_UNITS / 4;
        let mut decoder = Decoder::new();
        assert!(push(&mut decoder, format!("data:{}\n", "x".repeat(quarter - 6)).as_bytes()).is_ok());
        assert!(push(&mut decoder, format!("data:{}", "x".repeat(MAX_EVENT_UNITS - quarter - 6)).as_bytes()).is_ok());
        assert_eq!(push(&mut decoder, b"\r"), Ok(Vec::new()));
        assert_eq!(push(&mut decoder, b"\n"), Err(Error::EventTooLarge));
        // Past the limit in bytes but not in units: 2-byte code points are 1 unit each.
        let mut decoder = Decoder::new();
        assert!(push(&mut decoder, format!("data:{}\n", "\u{e9}".repeat(quarter * 2 - 6)).as_bytes()).is_ok());
        let rest = MAX_EVENT_UNITS - quarter * 2 - 5;
        let open = format!("data:{}", "\u{e9}".repeat(rest));
        let (first, second) = open.as_bytes().split_at(open.len() / 2 + 1);
        assert!(push(&mut decoder, first).is_ok());
        assert!(push(&mut decoder, second).is_ok());
        assert_eq!(push(&mut decoder, b"\n"), Err(Error::EventTooLarge));
    }
}
