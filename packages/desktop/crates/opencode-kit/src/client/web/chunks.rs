//! Strict UTF-8 browser SSE line scanning, delta coalescing, and cooperative main-thread yielding
//! for large (>256 KiB) Fetch stream chunks on `wasm32`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;

use rune_core::Waker;

use super::backoff::yield_main_thread;
use super::lifecycle::{PageControl, StreamGuard, is_closed};
use crate::client::{Incoming, SseStreamFilter};
use crate::client::sse::{
    FRAME_LIMIT, FrameAccumulator, LINE_SHRINK_FLOOR, LINE_SHRINK_TRIGGER, OwnedDelta, ParsedFrame,
};
use crate::client::worker::{FrameDelivery, StreamState, deliver_frame_effects};
use crate::wire_error::{WireError, WireKind};

/// Maximum SSE payload bytes processed synchronously on the browser main thread before yielding
/// one macrotask turn so rendering and input remain responsive on large reconnect bursts.
const CHUNK_YIELD_BYTES: usize = 256 * 1024;

fn down(kind: WireKind) -> WireError {
    WireError::new("GET", "/api/event", kind)
}

#[cold]
#[inline(never)]
fn invalid_utf8_err(err: std::str::Utf8Error) -> WireError {
    down(WireKind::Dropped(format!("invalid UTF-8 in event stream: {err}")))
}

/// Outcome of decoding one `ReadableStream` chunk.
pub(super) enum ChunkOutcome {
    Continue,
    InboxClosed,
}

/// Per-chunk SSE frame sink for the browser stream: coalesces consecutive same-key text/reasoning
/// deltas in place before emitting a single zero-DOM `Incoming::Delta` and waking the UI.
struct WebChunkSink<'a> {
    state: &'a mut StreamState,
    inbox: &'a Sender<Incoming>,
    guard: &'a StreamGuard,
    woke: bool,
    inbox_closed: bool,
    pending_delta: Option<OwnedDelta>,
}

impl WebChunkSink<'_> {
    fn deliver(&mut self, event: Incoming) -> Result<bool, WireError> {
        match deliver_frame_effects(self.state, event, self.inbox, || self.guard.mark_connected())? {
            FrameDelivery::InboxClosed => {
                self.inbox_closed = true;
                Ok(false)
            }
            FrameDelivery::Delivered(sent) => {
                self.woke |= sent;
                Ok(true)
            }
        }
    }

    fn flush_pending(&mut self) -> Result<bool, WireError> {
        let Some(delta) = self.pending_delta.take() else {
            return Ok(true);
        };
        self.deliver(delta.into_incoming())
    }

    fn push_frame(&mut self, frame: ParsedFrame<'_>) -> Result<bool, WireError> {
        match frame {
            ParsedFrame::Delta(delta)
                if matches!(self.state, StreamState::Open { .. })
                    && !delta.session_id.is_empty()
                    && !delta.assistant_message_id.is_empty() =>
            {
                if let Some(pending) = &mut self.pending_delta
                    && pending.matches(&delta)
                {
                    pending.push_delta(&delta.delta);
                    return Ok(true);
                }
                if !self.flush_pending()? {
                    return Ok(false);
                }
                self.pending_delta = Some(OwnedDelta::from_borrowed(delta));
                Ok(true)
            }
            other => {
                if !self.flush_pending()? {
                    return Ok(false);
                }
                self.deliver(other.into_incoming())
            }
        }
    }
}

struct ChunkSlice<'a> {
    data: &'a js_sys::Uint8Array,
    total_len: usize,
    off: &'a mut usize,
    pending: &'a mut Vec<u8>,
    scan_from: &'a mut usize,
    accumulator: &'a mut FrameAccumulator,
    filter: &'a SseStreamFilter,
}

#[inline(never)]
fn process_chunk_slice(
    slice: ChunkSlice<'_>,
    mut sink: WebChunkSink<'_>,
    wake: &Waker,
) -> Result<ChunkOutcome, WireError> {
    let slice_end = (*slice.off + CHUNK_YIELD_BYTES).min(slice.total_len);
    let mut parse_err: Option<WireError> = None;

    while *slice.off < slice_end && !sink.inbox_closed && parse_err.is_none() {
        let avail = FRAME_LIMIT.saturating_sub(slice.pending.len());
        if avail == 0 {
            parse_err = Some(down(WireKind::TooLarge { limit: FRAME_LIMIT as u64, length: None }));
            break;
        }
        let take = (slice_end - *slice.off).min(avail);
        let start = slice.pending.len();
        slice.pending.resize(start + take, 0);
        if *slice.off == 0 && take == slice.total_len {
            slice.data.copy_to(&mut slice.pending[start..]);
        } else {
            slice.data.subarray(*slice.off as u32, (*slice.off + take) as u32).copy_to(&mut slice.pending[start..]);
        }
        *slice.off += take;

        let mut cursor = 0usize;
        while let Some(rel) = slice.pending[*slice.scan_from..].iter().position(|&b| b == b'\n') {
            let nl = *slice.scan_from + rel;
            let line_bytes = &slice.pending[cursor..nl];
            // `+ 1` counts the terminating `\n`, matching `SseLineBuffer::feed`.
            if line_bytes.len().saturating_add(1) > FRAME_LIMIT {
                parse_err = Some(down(WireKind::TooLarge { limit: FRAME_LIMIT as u64, length: None }));
                break;
            }
            cursor = nl + 1;
            *slice.scan_from = cursor;
            let line_bytes = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
            let line = match std::str::from_utf8(line_bytes) {
                Ok(line) => line,
                Err(err) => {
                    parse_err = Some(invalid_utf8_err(err));
                    break;
                }
            };
            let filter = matches!(sink.state, StreamState::Open { .. }).then_some(slice.filter);
            match slice.accumulator.step_borrowed(line, filter, |frame| sink.push_frame(frame)) {
                Ok(Some(false)) => break,
                Ok(_) => {}
                Err(err) => {
                    parse_err = Some(err);
                    break;
                }
            }
        }
        if cursor > 0 {
            if cursor == slice.pending.len() {
                slice.pending.clear();
                *slice.scan_from = 0;
            } else {
                slice.pending.drain(..cursor);
                *slice.scan_from = slice.pending.len();
            }
        } else {
            *slice.scan_from = slice.pending.len();
        }
        if parse_err.is_none() && !sink.inbox_closed && slice.pending.len() >= FRAME_LIMIT {
            parse_err = Some(down(WireKind::TooLarge { limit: FRAME_LIMIT as u64, length: None }));
            break;
        }
    }

    if !sink.inbox_closed
        && let Err(err) = sink.flush_pending()
        && parse_err.is_none()
    {
        parse_err = Some(err);
    }
    if sink.woke {
        wake();
    }
    if sink.inbox_closed {
        return Ok(ChunkOutcome::InboxClosed);
    }
    if let Some(err) = parse_err {
        return Err(err);
    }
    Ok(ChunkOutcome::Continue)
}

/// Decodes one `Uint8Array` chunk from the browser `ReadableStream` with strict UTF-8 validation
/// (matching native `sse/framing.rs`), yielding to the event loop between `256 KiB` slices so
/// multi-megabyte SSE bursts never stall browser rendering or input.
#[allow(clippy::too_many_arguments)]
pub(super) async fn process_chunk(
    data: &js_sys::Uint8Array,
    pending: &mut Vec<u8>,
    scan_from: &mut usize,
    accumulator: &mut FrameAccumulator,
    state: &mut StreamState,
    inbox: &Sender<Incoming>,
    wake: &Waker,
    guard: &StreamGuard,
    control: &Rc<RefCell<PageControl>>,
    filter: &SseStreamFilter,
) -> Result<ChunkOutcome, WireError> {
    let total_len = data.length() as usize;
    let mut off: usize = 0;

    while off < total_len {
        let slice = ChunkSlice { data, total_len, off: &mut off, pending, scan_from, accumulator, filter };
        let sink = WebChunkSink {
            state,
            inbox,
            guard,
            woke: false,
            inbox_closed: false,
            pending_delta: None,
        };
        if let ChunkOutcome::InboxClosed = process_chunk_slice(slice, sink, wake)? {
            return Ok(ChunkOutcome::InboxClosed);
        }
        if off < total_len {
            yield_main_thread().await;
            if is_closed(control) || guard.abort().signal().aborted() {
                return Err(down(WireKind::Dropped("stream aborted".into())));
            }
        }
    }

    if pending.len() <= LINE_SHRINK_FLOOR && pending.capacity() > LINE_SHRINK_TRIGGER {
        pending.shrink_to(LINE_SHRINK_FLOOR);
    }
    Ok(ChunkOutcome::Continue)
}
