//! Non-blocking socket reads: TLS flush, bounded per-turn read loop, and wire-byte decoding
//! into SSE frames with per-read-chunk delta coalescing.

use std::io::ErrorKind;

use flate2::{Decompress, FlushDecompress, Status};
use rune_core::time::Instant;

use super::machines::{ReadBudget, SseExit, SseSocketEffect, SseSocketEvent, SseSocketState, TlsWriteState};
use super::{ActiveSse, MAX_READS_PER_TURN};
use crate::client::Incoming;
use crate::client::sse::{ChunkState, ChunkStep, FrameAccumulator, OwnedDelta, ParsedFrame, SseLineBuffer, down};
use crate::client::streams;
use crate::client::worker::{FrameDelivery, StreamState, deliver_frame_effects};
use crate::wire_error::{WireError, WireKind, read_failure};

pub(super) fn flush_tls(conn: &mut ActiveSse) -> Result<(), WireError> {
    match conn.sock.flush() {
        Ok(()) => {
            conn.tls_write = if conn.sock.tls_wants_write() { TlsWriteState::WantWrite } else { TlsWriteState::Idle };
            Ok(())
        }
        Err(ref err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            conn.tls_write = TlsWriteState::WantWrite;
            Ok(())
        }
        Err(err) => Err(down(read_failure(err))),
    }
}

fn wake_if_needed(conn: &ActiveSse, needs_wake: bool) {
    // Gate on `!is_closed()` rather than `live(epoch)` so frames already enqueued into `inbox`
    // before a mid-batch `streams::verify` epoch takeover still wake `EventHub` to drain them.
    if needs_wake && !conn.stream.is_closed() {
        (conn.stream.wake)();
    }
}

/// Per-read-chunk SSE frame sink: coalesces consecutive same-`(location, kind, sessionID,
/// assistantMessageID, ordinal, partID)` deltas in place before emitting a single zero-DOM
/// `Incoming::Delta`, preserving strict event ordering and always flushing before the current
/// socket read chunk finishes.
struct ChunkSink<'a> {
    stream: &'a streams::Stream,
    stream_state: &'a mut StreamState,
    socket_state: &'a mut SseSocketState,
    needs_wake: &'a mut bool,
    stop_exit: Option<SseExit>,
    pending_delta: Option<OwnedDelta>,
}

impl ChunkSink<'_> {
    fn deliver(&mut self, event: Incoming) -> Result<bool, WireError> {
        let idle_limit = self.stream.idle;
        let socket_state = &mut *self.socket_state;
        match deliver_frame_effects(self.stream_state, event, &self.stream.inbox, || {
            let _ = socket_state.step(SseSocketEvent::Connected { now: Instant::now(), idle_limit });
        })? {
            FrameDelivery::InboxClosed => {
                self.stream.close();
                self.stop_exit = Some(SseExit::Closed);
                Ok(false)
            }
            FrameDelivery::Delivered(sent) => {
                if sent {
                    *self.needs_wake = true;
                }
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
                if matches!(self.stream_state, StreamState::Open { .. })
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

pub(super) fn drive_reads(conn: &mut ActiveSse, read_buf: &mut [u8], inflate_buf: &mut [u8]) -> (bool, Option<SseExit>) {
    let mut worked = false;
    let mut needs_wake = false;

    if !conn.leftover.is_empty() {
        worked = true;
        let leftover = std::mem::take(&mut conn.leftover);
        if let Some(exit) = feed_wire_bytes(conn, &leftover, inflate_buf, &mut needs_wake) {
            wake_if_needed(conn, needs_wake);
            return (worked, Some(exit));
        }
    }
    if matches!(conn.chunk_state, ChunkState::Identity { remaining: Some(0) } | ChunkState::Eof) {
        wake_if_needed(conn, needs_wake);
        return (worked, Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))));
    }

    for _ in 0..MAX_READS_PER_TURN {
        if !conn.stream.live(conn.epoch) {
            wake_if_needed(conn, needs_wake);
            return (worked, Some(SseExit::Closed));
        }
        match conn.sock.read(read_buf) {
            Ok(0) => {
                wake_if_needed(conn, needs_wake);
                return (worked, Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))));
            }
            Ok(n) => {
                worked = true;
                if let Some(exit) = feed_wire_bytes(conn, &read_buf[..n], inflate_buf, &mut needs_wake) {
                    wake_if_needed(conn, needs_wake);
                    return (worked, Some(exit));
                }
            }
            Err(ref err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(ref err) if err.kind() == ErrorKind::WouldBlock => {
                conn.tls_write = if conn.sock.tls_wants_write() { TlsWriteState::WantWrite } else { TlsWriteState::Idle };
                conn.read_budget = ReadBudget::Drained;
                wake_if_needed(conn, needs_wake);
                return (worked, None);
            }
            Err(err) => {
                wake_if_needed(conn, needs_wake);
                if !conn.stream.live(conn.epoch) { return (worked, Some(SseExit::Closed)); }
                return (worked, Some(SseExit::Failed(down(read_failure(err)))));
            }
        }
    }

    conn.read_budget = ReadBudget::Continue;
    wake_if_needed(conn, needs_wake);
    (worked, None)
}

fn feed_plain(
    decoded: &[u8],
    epoch: u64,
    line_buf: &mut SseLineBuffer,
    accumulator: &mut FrameAccumulator,
    sink: &mut ChunkSink<'_>,
) -> Result<bool, WireError> {
    if !sink.stream.live(epoch) {
        sink.stop_exit = Some(SseExit::Closed);
        return Ok(false);
    }
    if !decoded.is_empty() {
        let now = Instant::now();
        sink.stream.heard(epoch, now);
        if sink.socket_state.step(SseSocketEvent::BytesHeard { now }) == SseSocketEffect::TimedOut {
            return Err(down(WireKind::TimedOut));
        }
    }
    line_buf.feed(decoded, &mut |line| {
        if !sink.stream.live(epoch) {
            sink.stop_exit = Some(SseExit::Closed);
            return Ok(false);
        }
        if sink.socket_state.step(SseSocketEvent::Tick { now: Instant::now() }) == SseSocketEffect::TimedOut {
            return Err(down(WireKind::TimedOut));
        }
        Ok(accumulator.step_borrowed(line, |frame| sink.push_frame(frame))?.unwrap_or(true))
    })
}

fn inflate_chunk(
    decompressor: &mut Decompress,
    mut input: &[u8],
    scratch: &mut [u8],
    epoch: u64,
    line_buf: &mut SseLineBuffer,
    accumulator: &mut FrameAccumulator,
    sink: &mut ChunkSink<'_>,
) -> Result<bool, WireError> {
    if input.is_empty() {
        return Ok(true);
    }
    if scratch.is_empty() {
        return Err(down(WireKind::Other("missing gzip inflate buffer".into())));
    }
    loop {
        if !sink.stream.live(epoch) {
            sink.stop_exit = Some(SseExit::Closed);
            return Ok(false);
        }
        let before_in = decompressor.total_in();
        let before_out = decompressor.total_out();
        let status = decompressor
            .decompress(input, scratch, FlushDecompress::Sync)
            .map_err(|err| down(WireKind::Dropped(format!("invalid gzip in event stream: {err}"))))?;
        let consumed = usize::try_from(decompressor.total_in().saturating_sub(before_in)).unwrap_or(input.len());
        let produced = usize::try_from(decompressor.total_out().saturating_sub(before_out)).unwrap_or(scratch.len());
        input = &input[consumed.min(input.len())..];

        if produced > 0
            && !feed_plain(&scratch[..produced.min(scratch.len())], epoch, line_buf, accumulator, sink)?
        {
            return Ok(false);
        }

        match status {
            Status::StreamEnd => {
                if !input.is_empty() {
                    return Err(down(WireKind::Dropped("unexpected trailing bytes after gzip event stream".into())));
                }
                return Err(down(WireKind::Dropped("the stream ended".into())));
            }
            Status::BufError => {
                if input.is_empty() && produced < scratch.len() {
                    return Ok(true);
                }
                if consumed == 0 && produced == 0 {
                    return Err(down(WireKind::Dropped("gzip inflate stalled in event stream".into())));
                }
            }
            Status::Ok => {
                if input.is_empty() && produced < scratch.len() {
                    return Ok(true);
                }
                if consumed == 0 && produced == 0 {
                    return Err(down(WireKind::Dropped("gzip inflate made no progress in event stream".into())));
                }
            }
        }
    }
}

fn feed_wire_bytes(conn: &mut ActiveSse, raw: &[u8], inflate_buf: &mut [u8], needs_wake: &mut bool) -> Option<SseExit> {
    let ActiveSse { chunk_state, gzip, line_buf, accumulator, stream, epoch, stream_state, socket_state, .. } = conn;
    let epoch = *epoch;
    let mut sink = ChunkSink {
        stream,
        stream_state,
        socket_state,
        needs_wake,
        stop_exit: None,
        pending_delta: None,
    };

    let res = chunk_state.feed(raw, &mut |decoded| match gzip.as_deref_mut() {
        Some(decompressor) => inflate_chunk(decompressor, decoded, inflate_buf, epoch, line_buf, accumulator, &mut sink),
        None => feed_plain(decoded, epoch, line_buf, accumulator, &mut sink),
    });

    // Discard any unsent coalesced delta after an epoch takeover (`!live(epoch)` — `streams.rs`
    // may already have enqueued `Incoming::Unanswered`) or closed inbox, while still flushing
    // completed deltas on normal end-of-chunk, ordinary EOF, and parse errors while live.
    if sink.stop_exit.is_none() && sink.stream.live(epoch) && !sink.stream.is_closed() {
        if let Err(err) = sink.flush_pending() {
            return Some(SseExit::Failed(err));
        }
    } else {
        sink.pending_delta = None;
        if sink.stop_exit.is_none() && !sink.stream.live(epoch) {
            return Some(SseExit::Closed);
        }
    }

    if let Some(exit) = sink.stop_exit { return Some(exit); }
    match res {
        Ok(ChunkStep::Continue) => None,
        Ok(ChunkStep::Stopped) => Some(SseExit::Closed),
        Ok(ChunkStep::Eof) => Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))),
        Err(err) => Some(SseExit::Failed(err)),
    }
}
