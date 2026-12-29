//! Incremental UTF-8 + Server-Sent Events (SSE) parser mirroring `packages/ai/src/route/framing.ts`.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt;

use crate::error::{AiError, Result};

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Maximum pending SSE event size (64 MiB), matching `@opencode/ai`.
pub(crate) const MAX_SSE_EVENT_SIZE: usize = 64 * 1024 * 1024;

#[inline]
fn decode_utf8_lossy(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(bytes),
    }
}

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
#[derive(Debug)]
pub struct SseDecoder {
    options: SseOptions,
    max_event_size: usize,
    bom: BomState,
    line_ending: LineEnding,
    /// Only populated when a line spans multiple incoming chunks.
    partial_line: Vec<u8>,
    event_name: Option<String>,
    data_buf: String,
    data_state: DataState,
    last_id: Option<String>,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self {
            options: SseOptions::default(),
            max_event_size: MAX_SSE_EVENT_SIZE,
            bom: BomState::default(),
            line_ending: LineEnding::Normal,
            partial_line: Vec::new(),
            event_name: None,
            data_buf: String::new(),
            data_state: DataState::Empty,
            last_id: None,
        }
    }
}

impl SseDecoder {
    pub fn new(options: SseOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    #[cfg(test)]
    fn with_max_event_size(options: SseOptions, max_event_size: usize) -> Self {
        Self {
            options,
            max_event_size,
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

        self.scan_bytes(chunk, &mut emit)
    }

    fn finish_with(&mut self, mut emit: impl FnMut(SseEvent)) -> Result<()> {
        if let BomState::Pending { buf, len } = self.bom {
            self.bom = BomState::Done;
            if len > 0 {
                self.check_pending_len(len as usize)?;
                self.partial_line.extend_from_slice(&buf[..len as usize]);
            }
        }

        if !self.partial_line.is_empty() {
            let line_bytes = std::mem::take(&mut self.partial_line);
            let line = decode_utf8_lossy(&line_bytes);
            self.handle_line(&line, &mut emit)?;
        }

        self.dispatch(&mut emit);
        Ok(())
    }

    fn check_pending_len(&mut self, extra: usize) -> Result<()> {
        if self
            .data_buf
            .len()
            .saturating_add(self.partial_line.len())
            .saturating_add(extra)
            > self.max_event_size
        {
            return Err(self.event_too_large());
        }
        Ok(())
    }

    fn event_too_large(&mut self) -> AiError {
        self.reset();
        AiError::invalid_output(
            "sse",
            format!(
                "Pending SSE event exceeded the maximum size of {}",
                self.max_event_size
            ),
            None,
        )
    }

    fn reset(&mut self) {
        self.bom = BomState::default();
        self.line_ending = LineEnding::Normal;
        self.partial_line = Vec::new();
        self.event_name = None;
        self.data_buf = String::new();
        self.data_state = DataState::Empty;
        self.last_id = None;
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
                // Incomplete trailing line: buffer raw bytes until CR/LF or EOF. Because CR and LF
                // are ASCII and cannot appear inside multi-byte UTF-8 sequences, split codepoints
                // stay intact across chunks and are decoded lossily once the line completes.
                let tail = &bytes[start..];
                self.check_pending_len(tail.len())?;
                self.partial_line.extend_from_slice(tail);
                break;
            }

            let delim = bytes[pos];
            if delim == b'\r' {
                self.line_ending = LineEnding::AfterCr;
            }
            let slice = &bytes[start..pos];
            pos += 1;

            self.check_pending_len(slice.len())?;
            if self.partial_line.is_empty() {
                let line = decode_utf8_lossy(slice);
                self.handle_line(&line, emit)?;
            } else {
                self.partial_line.extend_from_slice(slice);
                let mut line_bytes = std::mem::take(&mut self.partial_line);
                let line = decode_utf8_lossy(&line_bytes);
                self.handle_line(&line, emit)?;
                drop(line);
                // Preserve buffer capacity across split lines to avoid reallocations.
                line_bytes.clear();
                self.partial_line = line_bytes;
            }
        }

        Ok(())
    }

    fn handle_line(&mut self, line: &str, emit: &mut impl FnMut(SseEvent)) -> Result<()> {
        if line.is_empty() {
            self.dispatch(emit);
            return Ok(());
        }
        if line.starts_with(':') {
            // SSE comment / keepalive
            return Ok(());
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
                let sep = usize::from(self.data_state == DataState::Present);
                if self
                    .data_buf
                    .len()
                    .saturating_add(sep)
                    .saturating_add(value.len())
                    > self.max_event_size
                {
                    return Err(self.event_too_large());
                }
                if sep == 1 {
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
        Ok(())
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

const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const DRAIN_MAX_BYTES: usize = 64 * 1024;

enum SseStreamState<S> {
    Reading(Pin<Box<S>>),
    Draining,
    Done,
}

/// Stream adapter converting a byte stream into [`SseEvent`]s.
pub struct SseStream<S> {
    decoder: SseDecoder,
    buffer: VecDeque<SseEvent>,
    state: SseStreamState<S>,
}

impl<S> SseStream<S>
where
    S: Stream<Item = Result<Bytes>> + Send + 'static,
{
    pub fn new(inner: S, options: SseOptions) -> Self {
        Self {
            decoder: SseDecoder::new(options),
            buffer: VecDeque::new(),
            state: SseStreamState::Reading(Box::pin(inner)),
        }
    }

    /// Stop decoding and drain any remaining raw body bytes in the background so an HTTP/1.1
    /// keep-alive connection returns to the pool when the final chunk arrives after a terminal
    /// SSE frame.
    #[allow(dead_code)]
    pub(crate) fn drain_in_background(&mut self) {
        self.buffer.clear();
        if let SseStreamState::Reading(mut inner) =
            std::mem::replace(&mut self.state, SseStreamState::Done)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = tokio::time::timeout(DRAIN_TIMEOUT, async {
                    let mut drained = 0usize;
                    while drained < DRAIN_MAX_BYTES {
                        match inner.next().await {
                            Some(Ok(chunk)) => drained = drained.saturating_add(chunk.len()),
                            Some(Err(_)) | None => break,
                        }
                    }
                })
                .await;
            });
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
            match &mut this.state {
                SseStreamState::Done => return Poll::Ready(None),
                SseStreamState::Draining => {
                    this.state = SseStreamState::Done;
                    return Poll::Ready(None);
                }
                SseStreamState::Reading(inner) => match inner.as_mut().poll_next(cx) {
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
    fn replaces_invalid_and_truncated_utf8_lossily() {
        let mut decoder = SseDecoder::new(SseOptions::default());
        assert!(decoder.push(b"data: \xFF\xFE").unwrap().is_empty());
        assert!(decoder.push(&[0xF0, 0x9F]).unwrap().is_empty());
        let events = decoder.push(&[0x8C, 0x8D, b'!', b'\n', b'\n']).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "\u{FFFD}\u{FFFD}🌍!");

        let mut truncated = SseDecoder::new(SseOptions::default());
        assert!(
            truncated
                .push(&[b'd', b'a', b't', b'a', b':', b' ', 0xF0, 0x9F])
                .unwrap()
                .is_empty()
        );
        let events = truncated.finish().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "\u{FFFD}");
    }

    #[test]
    fn rejects_events_exceeding_max_size_and_resets() {
        use crate::error::AiErrorReason;

        assert_eq!(MAX_SSE_EVENT_SIZE, 64 * 1024 * 1024);
        assert_eq!(
            SseDecoder::new(SseOptions::default()).max_event_size,
            MAX_SSE_EVENT_SIZE
        );

        // Single unterminated line across chunks.
        let mut decoder = SseDecoder::with_max_event_size(SseOptions::default(), 16);
        assert!(decoder.push(b"data: 0123456789").unwrap().is_empty());
        let err = decoder.push(b"a").unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::InvalidOutput { route, .. } if route.as_deref() == Some("sse")
        ));
        assert_eq!(decoder.partial_line.capacity(), 0);
        assert_eq!(decoder.data_buf.capacity(), 0);

        // Accumulated data lines without a blank line, then recovery after reset.
        assert!(decoder.push(b"data: 123456\n").unwrap().is_empty());
        let err = decoder.push(b"data: 12345\n").unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::InvalidOutput { route, .. } if route.as_deref() == Some("sse")
        ));
        let events = decoder.push(b"data: ok\n\n").unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "ok");

        // Lossy replacement expanding 1-byte invalid sequences to 3-byte U+FFFD.
        let mut expanding = SseDecoder::with_max_event_size(SseOptions::default(), 12);
        assert!(expanding.push(b"data: \xFF\xFF\xFF\xFF\xFF\n\n").is_err());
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
        let inner = futures_util::stream::iter(vec![Ok(Bytes::from_static(
            b"data: first\n\ndata: 0123456789a\n\n",
        ))]);
        let mut stream = SseStream::new(inner, SseOptions::default());
        stream.decoder.max_event_size = 16;
        assert!(stream.next().await.unwrap().is_err());
        assert!(stream.next().await.is_none());
    }

    struct DropFlag(
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        Option<tokio::sync::oneshot::Sender<()>>,
    );

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(tx) = self.1.take() {
                let _ = tx.send(());
            }
        }
    }

    #[tokio::test]
    async fn drop_before_drain_drops_inner_immediately() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(dropped.clone(), None);
        let inner = futures_util::stream::unfold(flag, |flag| async move {
            std::future::pending::<()>().await;
            Some((Ok(Bytes::new()), flag))
        });
        let stream = SseStream::new(inner, SseOptions::default());
        drop(stream);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn drain_in_background_stops_at_byte_cap_and_drops_inner() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let pulls = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let flag = DropFlag(dropped.clone(), Some(tx));
        let pulls_clone = pulls.clone();
        let inner = futures_util::stream::unfold((0usize, flag), move |(step, flag)| {
            let pulls = pulls_clone.clone();
            async move {
                if step == 0 {
                    return Some((Ok(Bytes::from_static(b"data: [DONE]\n\n")), (1, flag)));
                }
                pulls.fetch_add(1, Ordering::SeqCst);
                Some((Ok(Bytes::from(vec![b'x'; 16 * 1024])), (step + 1, flag)))
            }
        });
        let mut stream = SseStream::new(
            inner,
            SseOptions {
                include_done: true,
                allowed_events: None,
            },
        );
        let ev = stream.next().await.unwrap().unwrap();
        assert_eq!(ev.data, "[DONE]");
        stream.drain_in_background();
        assert!(stream.next().await.is_none());
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("drain task did not finish")
            .unwrap();
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(pulls.load(Ordering::SeqCst), 4);
    }

    #[cfg(all(
        feature = "reqwest-transport",
        any(feature = "openai-compatible", feature = "google")
    ))]
    async fn spawn_chunked_sse_server(
        payload: &'static str,
        trailer: Option<&'static str>,
        delay: Duration,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        tokio::sync::mpsc::UnboundedReceiver<()>,
        tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let conns = connections.clone();
        let (ended_tx, ended_rx) = tokio::sync::mpsc::unbounded_channel();
        let (closed_tx, closed_rx) = tokio::sync::mpsc::unbounded_channel();

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                conns.fetch_add(1, Ordering::SeqCst);
                let ended_tx = ended_tx.clone();
                let closed_tx = closed_tx.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        let req_end = loop {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let head =
                                    String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                                let len = head
                                    .lines()
                                    .find_map(|line| line.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                                    .unwrap_or(0);
                                if buf.len() >= pos + 4 + len {
                                    break Some(pos + 4 + len);
                                }
                            }
                            match socket.read(&mut tmp).await {
                                Ok(0) | Err(_) => break None,
                                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                            }
                        };
                        let Some(end) = req_end else {
                            let _ = closed_tx.send(());
                            return;
                        };
                        buf.drain(..end);
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: keep-alive\r\n\r\n{:x}\r\n{payload}\r\n",
                            payload.len()
                        );
                        if socket.write_all(head.as_bytes()).await.is_err() {
                            let _ = closed_tx.send(());
                            return;
                        }
                        if let Some(extra) = trailer {
                            tokio::time::sleep(delay).await;
                            let tail = if extra.is_empty() {
                                "0\r\n\r\n".to_owned()
                            } else {
                                format!("{:x}\r\n{extra}\r\n0\r\n\r\n", extra.len())
                            };
                            let _ = socket.write_all(tail.as_bytes()).await;
                            let _ = ended_tx.send(());
                        }
                    }
                });
            }
        });

        (url, connections, ended_rx, closed_rx)
    }

    #[cfg(all(
        feature = "reqwest-transport",
        any(feature = "openai-compatible", feature = "google")
    ))]
    fn eof_tracking_client() -> (crate::Client, tokio::sync::mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mw = crate::transport::middleware_fn(move |req, next| {
            let tx = tx.clone();
            async move {
                let mut resp = next.run(req).await?;
                let inner = resp.body;
                resp.body = Box::pin(futures_util::stream::unfold(
                    (inner, Some(tx)),
                    |(mut inner, mut tx)| async move {
                        match inner.next().await {
                            Some(item) => Some((item, (inner, tx))),
                            None => {
                                drop(inner);
                                if let Some(tx) = tx.take() {
                                    let _ = tx.send(());
                                }
                                None
                            }
                        }
                    },
                ));
                Ok(resp)
            }
        });
        let client = crate::Client::builder().middleware(mw).build().unwrap();
        (client, rx)
    }

    #[cfg(all(feature = "reqwest-transport", feature = "openai-compatible"))]
    const CHAT_PAYLOAD: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    #[cfg(all(feature = "reqwest-transport", feature = "openai-compatible"))]
    #[tokio::test]
    async fn http1_reuses_connection_after_delayed_done_eof() {
        use std::sync::atomic::Ordering;

        let (url, connections, _ended_rx, _closed_rx) =
            spawn_chunked_sse_server(CHAT_PAYLOAD, Some(""), Duration::from_millis(20)).await;
        let (client, mut eof_rx) = eof_tracking_client();
        let model = crate::providers::OpenAiCompatible::new(format!("{url}/v1"))
            .api_key("test")
            .model("m");
        for _ in 0..5 {
            let res = client
                .generate(crate::TextRequest::prompt(model.clone(), "hi"))
                .await
                .unwrap();
            assert_eq!(res.finish.reason, crate::FinishReason::Stop);
            tokio::time::timeout(Duration::from_secs(5), eof_rx.recv())
                .await
                .expect("client did not finish draining response body")
                .unwrap();
            tokio::task::yield_now().await;
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[cfg(all(feature = "reqwest-transport", feature = "google"))]
    #[tokio::test]
    async fn http1_reuses_connection_for_google_interactions() {
        use std::sync::atomic::Ordering;

        const PAYLOAD: &str = "event: interaction.created\ndata: {\"event_type\":\"interaction.created\",\"interaction\":{\"object\":\"interaction\",\"model\":\"gemini-3.8-flash\"}}\n\nevent: step.start\ndata: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\nevent: step.delta\ndata: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"hi\"}}\n\nevent: step.stop\ndata: {\"event_type\":\"step.stop\",\"index\":0}\n\nevent: interaction.completed\ndata: {\"event_type\":\"interaction.completed\",\"interaction\":{\"object\":\"interaction\",\"status\":\"completed\",\"model\":\"gemini-3.8-flash\"}}\n\n";
        let (url, connections, _ended_rx, _closed_rx) = spawn_chunked_sse_server(
            PAYLOAD,
            Some("event: done\ndata: [DONE]\n\n"),
            Duration::from_millis(20),
        )
        .await;
        let (client, mut eof_rx) = eof_tracking_client();
        let model = crate::providers::Google::from_env()
            .base_url(format!("{url}/v1beta"))
            .api_key("test")
            .interactions("gemini-3.8-flash");
        for _ in 0..5 {
            let res = client
                .generate(crate::TextRequest::prompt(model.clone(), "hi"))
                .await
                .unwrap();
            assert_eq!(res.finish.reason, crate::FinishReason::Stop);
            tokio::time::timeout(Duration::from_secs(5), eof_rx.recv())
                .await
                .expect("client did not finish draining response body")
                .unwrap();
            tokio::task::yield_now().await;
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[cfg(all(feature = "reqwest-transport", feature = "openai-compatible"))]
    #[tokio::test]
    async fn http1_returns_immediately_and_closes_after_drain_timeout() {
        let (url, _connections, _ended_rx, mut closed_rx) =
            spawn_chunked_sse_server(CHAT_PAYLOAD, None, Duration::ZERO).await;
        let client = crate::Client::default();
        let model = crate::providers::OpenAiCompatible::new(format!("{url}/v1"))
            .api_key("test")
            .model("m");
        let res = client
            .generate(crate::TextRequest::prompt(model, "hi"))
            .await
            .unwrap();
        assert_eq!(res.finish.reason, crate::FinishReason::Stop);
        assert!(closed_rx.try_recv().is_err());
        tokio::time::timeout(Duration::from_secs(5), closed_rx.recv())
            .await
            .expect("connection was not closed after drain timeout")
            .unwrap();
    }
}
