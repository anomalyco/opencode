//! Incremental UTF-8 + Server-Sent Events (SSE) parser mirroring `packages/ai/src/route/framing.ts`.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;

use crate::error::{AiError, Result};

/// One parsed SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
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

/// Incremental byte-to-SSE decoder that tolerates UTF-8 codepoints and line breaks
/// split across arbitrary TCP chunk boundaries.
#[derive(Debug, Default)]
pub struct SseDecoder {
    options: SseOptions,
    utf8_tail: Vec<u8>,
    line_buf: String,
    pending_cr: bool,
    event_name: Option<String>,
    data_lines: Vec<String>,
    last_id: Option<String>,
    bom_stripped: bool,
}

impl SseDecoder {
    pub fn new(options: SseOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    /// Feed a chunk of response bytes and return all complete, filtered SSE events.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>> {
        let text = self.decode_utf8_incremental(chunk)?;
        let mut out = Vec::new();
        self.process_str(&text, &mut out);
        Ok(out)
    }

    /// Flush any trailing buffered bytes/event at EOF.
    pub fn finish(&mut self) -> Result<Vec<SseEvent>> {
        if !self.utf8_tail.is_empty() {
            let bad = String::from_utf8_lossy(&self.utf8_tail).into_owned();
            self.utf8_tail.clear();
            return Err(AiError::invalid_output(
                "sse",
                "Incomplete UTF-8 sequence at end of SSE stream",
                Some(bad),
            ));
        }
        let mut out = Vec::new();
        if !self.line_buf.is_empty() {
            let line = std::mem::take(&mut self.line_buf);
            self.handle_line(&line, &mut out);
        }
        self.dispatch(&mut out);
        Ok(out)
    }

    fn decode_utf8_incremental(&mut self, chunk: &[u8]) -> Result<String> {
        let mut combined = if self.utf8_tail.is_empty() {
            chunk.to_vec()
        } else {
            let mut buf = std::mem::take(&mut self.utf8_tail);
            buf.extend_from_slice(chunk);
            buf
        };
        if !self.bom_stripped {
            self.bom_stripped = true;
            if combined.starts_with(&[0xEF, 0xBB, 0xBF]) {
                combined.drain(..3);
            }
        }
        match std::str::from_utf8(&combined) {
            Ok(s) => Ok(s.to_owned()),
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                let valid = std::str::from_utf8(&combined[..valid_up_to])
                    .expect("prefix is valid utf-8")
                    .to_owned();
                if err.error_len().is_none() {
                    // Incomplete multi-byte character at the end of this chunk; keep it for the next chunk.
                    self.utf8_tail.extend_from_slice(&combined[valid_up_to..]);
                    Ok(valid)
                } else {
                    let preview = String::from_utf8_lossy(&combined).into_owned();
                    Err(AiError::invalid_output(
                        "sse",
                        format!("Invalid UTF-8 in SSE stream: {err}"),
                        Some(preview),
                    ))
                }
            }
        }
    }

    fn process_str(&mut self, input: &str, out: &mut Vec<SseEvent>) {
        for ch in input.chars() {
            if self.pending_cr {
                self.pending_cr = false;
                if ch == '\n' {
                    continue;
                }
            }
            match ch {
                '\r' => {
                    self.pending_cr = true;
                    let line = std::mem::take(&mut self.line_buf);
                    self.handle_line(&line, out);
                }
                '\n' => {
                    let line = std::mem::take(&mut self.line_buf);
                    self.handle_line(&line, out);
                }
                other => self.line_buf.push(other),
            }
        }
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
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
            "event" => self.event_name = Some(value.to_owned()),
            "data" => self.data_lines.push(value.to_owned()),
            "id" => {
                if !value.contains('\0') {
                    self.last_id = Some(value.to_owned());
                }
            }
            "retry" => {}
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        if self.data_lines.is_empty() {
            self.event_name = None;
            return;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = self
            .event_name
            .take()
            .unwrap_or_else(|| "message".to_owned());

        if let Some(allowed) = &self.options.allowed_events
            && !allowed.contains(&event.as_str())
        {
            return;
        }
        // Mirror `packages/ai/src/route/framing.ts`: drop empty payloads, bare `null`, and proxy keepalives.
        if data.is_empty() || data == "null" || data == ": keepalive" {
            return;
        }
        if data == "[DONE]"
            && !self.options.include_done
            && !(self.options.allowed_events.is_some() && event != "message")
        {
            return;
        }

        out.push(SseEvent {
            event,
            data,
            id: self.last_id.clone(),
        });
    }
}

/// Stream adapter converting a byte stream into [`SseEvent`]s.
pub struct SseStream<S> {
    inner: Pin<Box<S>>,
    decoder: SseDecoder,
    buffer: VecDeque<SseEvent>,
    done: bool,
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
            done: false,
        }
    }
}

impl<S> Stream for SseStream<S>
where
    S: Stream<Item = Result<Bytes>> + Send + 'static,
{
    type Item = Result<SseEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(ev) = self.buffer.pop_front() {
                return Poll::Ready(Some(Ok(ev)));
            }
            if self.done {
                return Poll::Ready(None);
            }
            match self.inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => match self.decoder.push(&chunk) {
                    Ok(events) => self.buffer.extend(events),
                    Err(err) => {
                        self.done = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Poll::Ready(Some(Err(err))) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    match self.decoder.finish() {
                        Ok(events) => self.buffer.extend(events),
                        Err(err) => return Poll::Ready(Some(Err(err))),
                    }
                }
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
            ": keepalive comment\r\n\r\n",
            "data: null\n\n",
            "data: : keepalive\n\n",
            "event: custom\r\ndata: hello 🌍\r\ndata: line2\r\n\r\n",
            "data: [DONE]\n\n"
        );
        let bytes = raw.as_bytes();
        // Feed 1 byte at a time to verify multi-byte UTF-8 and CRLF boundary splitting.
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
}
