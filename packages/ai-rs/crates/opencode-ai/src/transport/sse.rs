//! Incremental UTF-8 + Server-Sent Events (SSE) parser mirroring `packages/ai/src/route/framing.ts`.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;

use crate::error::{AiError, Result};

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// One parsed SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Cow<'static, str>,
    pub data: String,
    pub id: Option<String>,
}

/// Options controlling SSE frame filtering.
#[derive(Debug, Clone, Default)]
pub struct SseOptions {
    /// Retain `data: [DONE]` frames instead of dropping them (e.g. OpenAI Chat Completions).
    pub include_done: bool,
    /// When `Some`, keep only events whose `event:` name is in this list.
    pub allowed_events: Option<Vec<&'static str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BomState {
    Pending { buf: [u8; 3], len: u8 },
    Done,
}

impl Default for BomState {
    fn default() -> Self {
        Self::Pending {
            buf: [0; 3],
            len: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum LineEnding {
    #[default]
    Normal,
    AfterCr,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DataState {
    #[default]
    Empty,
    Present,
}

/// Incremental byte-to-SSE decoder that tolerates UTF-8 codepoints and line breaks
/// split across arbitrary TCP chunk boundaries without per-chunk copies or char-by-char decoding.
#[derive(Debug, Default)]
pub struct SseDecoder {
    options: SseOptions,
    bom: BomState,
    line_ending: LineEnding,
    /// Only populated when a line spans multiple incoming chunks.
    partial_line: Vec<u8>,
    /// Byte prefix of `partial_line` already validated as UTF-8 so long split lines stay O(n).
    partial_valid_up_to: usize,
    event_name: Option<String>,
    data_buf: String,
    data_state: DataState,
    last_id: Option<String>,
}

impl SseDecoder {
    pub fn new(options: SseOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    /// Feed a chunk of response bytes and return all complete, filtered SSE events.
    #[cfg(test)]
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>> {
        let mut out = Vec::new();
        self.push_with(chunk, |ev| out.push(ev))?;
        Ok(out)
    }

    /// Flush any trailing buffered bytes/event at EOF.
    #[cfg(test)]
    pub fn finish(&mut self) -> Result<Vec<SseEvent>> {
        let mut out = Vec::new();
        self.finish_with(|ev| out.push(ev))?;
        Ok(out)
    }

    pub(crate) fn push_into(&mut self, chunk: &[u8], out: &mut VecDeque<SseEvent>) -> Result<()> {
        self.push_with(chunk, |ev| out.push_back(ev))
    }

    pub(crate) fn finish_into(&mut self, out: &mut VecDeque<SseEvent>) -> Result<()> {
        self.finish_with(|ev| out.push_back(ev))
    }

    fn push_with(&mut self, mut chunk: &[u8], mut emit: impl FnMut(SseEvent)) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }

        // Strip an optional leading UTF-8 BOM even when split across 1-byte chunks.
        if let BomState::Pending { mut buf, mut len } = self.bom {
            while !chunk.is_empty() && (len as usize) < UTF8_BOM.len() {
                let byte = chunk[0];
                if byte == UTF8_BOM[len as usize] {
                    buf[len as usize] = byte;
                    len += 1;
                    chunk = &chunk[1..];
                } else {
                    self.bom = BomState::Done;
                    let prefix_len = len as usize;
                    if prefix_len > 0 {
                        self.scan_bytes(&buf[..prefix_len], &mut emit)?;
                    }
                    break;
                }
            }
            if let BomState::Pending { .. } = self.bom {
                if len as usize == UTF8_BOM.len() {
                    self.bom = BomState::Done;
                } else {
                    self.bom = BomState::Pending { buf, len };
                    return Ok(());
                }
            }
        }

        self.scan_bytes(chunk, &mut emit)?;

        // Incrementally validate only the unchecked tail of `partial_line` so long split lines
        // stay O(n) while still rejecting invalid UTF-8 promptly before a line break arrives.
        if self.partial_valid_up_to < self.partial_line.len() {
            match std::str::from_utf8(&self.partial_line[self.partial_valid_up_to..]) {
                Ok(_) => self.partial_valid_up_to = self.partial_line.len(),
                Err(err) if err.error_len().is_none() => {
                    self.partial_valid_up_to += err.valid_up_to();
                }
                Err(err) => {
                    let preview = String::from_utf8_lossy(&self.partial_line).into_owned();
                    self.partial_line.clear();
                    self.partial_valid_up_to = 0;
                    return Err(AiError::invalid_output(
                        "sse",
                        format!("Invalid UTF-8 in SSE stream: {err}"),
                        Some(preview),
                    ));
                }
            }
        }

        Ok(())
    }

    fn finish_with(&mut self, mut emit: impl FnMut(SseEvent)) -> Result<()> {
        if let BomState::Pending { buf, len } = self.bom {
            self.bom = BomState::Done;
            if len > 0 {
                self.partial_line.extend_from_slice(&buf[..len as usize]);
            }
        }

        if !self.partial_line.is_empty() {
            self.partial_valid_up_to = 0;
            let line_bytes = std::mem::take(&mut self.partial_line);
            let line = match std::str::from_utf8(&line_bytes) {
                Ok(s) => s,
                Err(err) => {
                    let bad = String::from_utf8_lossy(&line_bytes).into_owned();
                    let msg = if err.error_len().is_none() {
                        "Incomplete UTF-8 sequence at end of SSE stream".to_owned()
                    } else {
                        format!("Invalid UTF-8 in SSE stream: {err}")
                    };
                    return Err(AiError::invalid_output("sse", msg, Some(bad)));
                }
            };
            self.handle_line(line, &mut emit);
        }

        self.dispatch(&mut emit);
        Ok(())
    }

    fn scan_bytes(&mut self, bytes: &[u8], emit: &mut impl FnMut(SseEvent)) -> Result<()> {
        let mut pos = 0;
        let len = bytes.len();

        while pos < len {
            if self.line_ending == LineEnding::AfterCr {
                self.line_ending = LineEnding::Normal;
                if bytes[pos] == b'\n' {
                    pos += 1;
                    continue;
                }
            }

            let start = pos;
            while pos < len && bytes[pos] != b'\r' && bytes[pos] != b'\n' {
                pos += 1;
            }

            if pos == len {
                // Incomplete trailing line: buffer only the bytes remaining at the end of the chunk.
                self.partial_line.extend_from_slice(&bytes[start..]);
                break;
            }

            let delim = bytes[pos];
            if delim == b'\r' {
                self.line_ending = LineEnding::AfterCr;
            }
            let slice = &bytes[start..pos];
            pos += 1;

            if self.partial_line.is_empty() {
                let line = decode_line_utf8(slice)?;
                self.handle_line(line, emit);
            } else {
                self.partial_line.extend_from_slice(slice);
                self.partial_valid_up_to = 0;
                let mut line_bytes = std::mem::take(&mut self.partial_line);
                let result = decode_line_utf8(&line_bytes).map(|line| {
                    self.handle_line(line, emit);
                });
                // Preserve buffer capacity across split lines to avoid reallocations.
                line_bytes.clear();
                self.partial_line = line_bytes;
                result?;
            }
        }

        Ok(())
    }

    fn handle_line(&mut self, line: &str, emit: &mut impl FnMut(SseEvent)) {
        if line.is_empty() {
            self.dispatch(emit);
            return;
        }
        if line.starts_with(':') {
            // SSE comment / keepalive
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => {
                if value.is_empty() {
                    self.event_name = None;
                } else if let Some(existing) = &mut self.event_name {
                    existing.clear();
                    existing.push_str(value);
                } else {
                    self.event_name = Some(value.to_owned());
                }
            }
            "data" => {
                if self.data_state == DataState::Present {
                    self.data_buf.push('\n');
                }
                self.data_buf.push_str(value);
                self.data_state = DataState::Present;
            }
            "id" => {
                if !value.contains('\0') {
                    self.last_id = Some(value.to_owned());
                }
            }
            "retry" => {}
            _ => {}
        }
    }

    fn dispatch(&mut self, emit: &mut impl FnMut(SseEvent)) {
        if self.data_state == DataState::Empty {
            self.event_name = None;
            return;
        }
        self.data_state = DataState::Empty;
        let data = std::mem::take(&mut self.data_buf);
        let event_name = self.event_name.take();
        let event_str = event_name.as_deref().unwrap_or("message");

        if let Some(allowed) = &self.options.allowed_events
            && !allowed.contains(&event_str)
        {
            return;
        }
        // Mirror `packages/ai/src/route/framing.ts`: drop empty payloads, bare `null`, and proxy keepalives.
        if data.is_empty() || data == "null" || data == ": keepalive" {
            return;
        }
        if data == "[DONE]"
            && !self.options.include_done
            && !(self.options.allowed_events.is_some() && event_str != "message")
        {
            return;
        }

        let event = event_name.map_or(Cow::Borrowed("message"), Cow::Owned);
        emit(SseEvent {
            event,
            data,
            id: self.last_id.clone(),
        });
    }
}

fn decode_line_utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|err| {
        let preview = String::from_utf8_lossy(bytes).into_owned();
        AiError::invalid_output(
            "sse",
            format!("Invalid UTF-8 in SSE stream: {err}"),
            Some(preview),
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SseStreamState {
    Reading,
    Draining,
    Done,
}

/// Stream adapter converting a byte stream into [`SseEvent`]s.
pub struct SseStream<S> {
    inner: Pin<Box<S>>,
    decoder: SseDecoder,
    buffer: VecDeque<SseEvent>,
    state: SseStreamState,
}

impl<S> SseStream<S>
where
    S: Stream<Item = Result<Bytes>> + Send + 'static,
{
    pub fn new(inner: S, options: SseOptions) -> Self {
        Self {
            inner: Box::pin(inner),
            decoder: SseDecoder::new(options),
            buffer: VecDeque::new(),
            state: SseStreamState::Reading,
        }
    }
}

impl<S> Stream for SseStream<S>
where
    S: Stream<Item = Result<Bytes>> + Send + 'static,
{
    type Item = Result<SseEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        loop {
            if let Some(ev) = this.buffer.pop_front() {
                return Poll::Ready(Some(Ok(ev)));
            }
            match this.state {
                SseStreamState::Done => return Poll::Ready(None),
                SseStreamState::Draining => {
                    this.state = SseStreamState::Done;
                    return Poll::Ready(None);
                }
                SseStreamState::Reading => match this.inner.as_mut().poll_next(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Some(Ok(chunk))) => {
                        if let Err(err) = this.decoder.push_into(&chunk, &mut this.buffer) {
                            this.buffer.clear();
                            this.state = SseStreamState::Done;
                            return Poll::Ready(Some(Err(err)));
                        }
                    }
                    Poll::Ready(Some(Err(err))) => {
                        this.buffer.clear();
                        this.state = SseStreamState::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    Poll::Ready(None) => {
                        this.state = SseStreamState::Draining;
                        if let Err(err) = this.decoder.finish_into(&mut this.buffer) {
                            this.buffer.clear();
                            this.state = SseStreamState::Done;
                            return Poll::Ready(Some(Err(err)));
                        }
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_utf8_and_crlf_and_filters_noise() {
        let raw = concat!(
            "\u{feff}: keepalive comment\r\n\r\n",
            "data: null\n\n",
            "data: : keepalive\n\n",
            "event: custom\r\ndata: hello 🌍\r\ndata: line2\r\n\r\n",
            "data: [DONE]\n\n"
        );
        let bytes = raw.as_bytes();
        // Feed 1 byte at a time to verify split BOM, multi-byte UTF-8, and CRLF boundary splitting.
        let mut decoder = SseDecoder::new(SseOptions {
            include_done: true,
            allowed_events: None,
        });
        let mut events = Vec::new();
        for b in bytes {
            events.extend(decoder.push(std::slice::from_ref(b)).unwrap());
        }
        events.extend(decoder.finish().unwrap());
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event, "custom");
        assert_eq!(events[0].data, "hello 🌍\nline2");
        assert_eq!(events[1].event, "message");
        assert_eq!(events[1].data, "[DONE]");
    }

    #[test]
    fn drops_done_by_default() {
        let mut decoder = SseDecoder::new(SseOptions::default());
        let mut events = decoder
            .push(b"data: {\"ok\":true}\n\ndata: [DONE]\n\n")
            .unwrap();
        events.extend(decoder.finish().unwrap());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"ok\":true}");
    }

    #[test]
    fn rejects_invalid_and_truncated_utf8() {
        let mut decoder = SseDecoder::new(SseOptions::default());
        assert!(decoder.push(b"data: \xFF\xFE").is_err());

        let mut truncated = SseDecoder::new(SseOptions::default());
        assert!(
            truncated
                .push(&[b'd', b'a', b't', b'a', b':', b' ', 0xF0, 0x9F])
                .unwrap()
                .is_empty()
        );
        assert!(truncated.finish().is_err());
    }

    #[test]
    fn decodes_long_split_line_in_linear_time() {
        let payload = "a🌍".repeat(16_384);
        let raw = format!("data: {payload}\n\n");
        let mut decoder = SseDecoder::new(SseOptions::default());
        let mut events = Vec::new();
        for chunk in raw.as_bytes().chunks(257) {
            events.extend(decoder.push(chunk).unwrap());
        }
        events.extend(decoder.finish().unwrap());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, payload);
    }

    #[test]
    fn empty_event_field_defaults_to_message() {
        let mut decoder = SseDecoder::new(SseOptions::default());
        let events = decoder
            .push(b"event:\ndata: a\n\nevent: \ndata: b\n\nevent: custom\nevent:\ndata: c\n\nevent\ndata: d\n\n")
            .unwrap();
        assert_eq!(events.len(), 4);
        for (ev, expected) in events.iter().zip(["a", "b", "c", "d"]) {
            assert_eq!(ev.event, "message");
            assert_eq!(ev.data, expected);
        }

        let mut filtered = SseDecoder::new(SseOptions {
            include_done: false,
            allowed_events: Some(vec!["message"]),
        });
        let kept = filtered
            .push(b"event:\ndata: [DONE]\n\nevent:\ndata: ok\n\n")
            .unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].event, "message");
        assert_eq!(kept[0].data, "ok");
    }

    #[tokio::test]
    async fn stream_does_not_yield_buffered_events_after_error() {
        use futures_util::StreamExt;

        let inner = futures_util::stream::iter(vec![Ok(Bytes::from_static(
            b"data: first\n\ndata: \xFF\xFE\n\n",
        ))]);
        let mut stream = SseStream::new(inner, SseOptions::default());
        assert!(stream.next().await.unwrap().is_err());
        assert!(stream.next().await.is_none());
    }
}
