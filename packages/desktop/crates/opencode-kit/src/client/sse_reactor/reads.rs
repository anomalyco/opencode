//! Non-blocking socket reads: TLS flush, bounded per-turn read loop, and wire-byte decoding
//! into SSE frames with per-read-chunk delta coalescing.

use std::cell::RefCell;
use std::io::{ErrorKind, Read};
use std::rc::Rc;

use rune_core::time::Instant;
use rune_deflate::{Decoder, Format};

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
        let exit = finalize_eof(conn, inflate_buf, &mut needs_wake);
        wake_if_needed(conn, needs_wake);
        return (worked, Some(exit));
    }

    for _ in 0..MAX_READS_PER_TURN {
        if !conn.stream.live(conn.epoch) {
            wake_if_needed(conn, needs_wake);
            return (worked, Some(SseExit::Closed));
        }
        match conn.sock.read(read_buf) {
            Ok(0) => {
                let exit = finalize_eof(conn, inflate_buf, &mut needs_wake);
                wake_if_needed(conn, needs_wake);
                return (worked, Some(exit));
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
        let stream = sink.stream;
        let filter = matches!(sink.stream_state, StreamState::Open { .. }).then_some(stream.filter.as_ref());
        Ok(accumulator.step_borrowed(line, filter, |frame| sink.push_frame(frame))?.unwrap_or(true))
    })
}

/// Approximate heap retained by one active `rune_deflate::Decoder` (`32 KiB` DEFLATE sliding
/// window + `8 KiB` internal input buffer).
const GZIP_DECODER_HEAP_BYTES: usize = 32 * 1024 + 8 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GzipFeedState {
    Open,
    Eof,
}

struct GzipFeedBuf {
    bytes: Vec<u8>,
    pos: usize,
    state: GzipFeedState,
}

struct GzipFeedReader(Rc<RefCell<GzipFeedBuf>>);

impl Read for GzipFeedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut feed = self.0.borrow_mut();
        let avail = feed.bytes.len().saturating_sub(feed.pos);
        if avail == 0 {
            feed.bytes.clear();
            feed.pos = 0;
            return match feed.state {
                GzipFeedState::Eof => Ok(0),
                GzipFeedState::Open => Err(ErrorKind::WouldBlock.into()),
            };
        }
        let take = avail.min(buf.len());
        buf[..take].copy_from_slice(&feed.bytes[feed.pos..feed.pos + take]);
        feed.pos += take;
        if feed.pos == feed.bytes.len() {
            feed.bytes.clear();
            feed.pos = 0;
        }
        Ok(take)
    }
}

/// Incremental gzip decoder owned by one `ActiveSse` on the single `opencode-events-rune` thread.
///
/// `rune_deflate::Decoder` owns its reader without exposing `get_mut()`, so each arriving chunk is
/// staged into a single-threaded `GzipFeedBuf` that yields `ErrorKind::WouldBlock` once drained
/// (or `Ok(0)` after `stage_eof`), keeping the decoder's phase, sliding window, and buffered bytes
/// intact across SSE frames and letting EOF surface truncated members or trailer/trailing errors.
pub(super) struct SseGzipDecoder {
    feed: Rc<RefCell<GzipFeedBuf>>,
    decoder: Decoder<GzipFeedReader>,
}

impl SseGzipDecoder {
    pub(super) fn new() -> Self {
        let feed = Rc::new(RefCell::new(GzipFeedBuf { bytes: Vec::new(), pos: 0, state: GzipFeedState::Open }));
        let decoder = Decoder::new(GzipFeedReader(Rc::clone(&feed)), Format::Gzip);
        Self { feed, decoder }
    }

    fn stage(&mut self, input: &[u8]) {
        let mut feed = self.feed.borrow_mut();
        feed.bytes.clear();
        feed.pos = 0;
        feed.bytes.extend_from_slice(input);
    }

    fn stage_eof(&mut self) {
        let mut feed = self.feed.borrow_mut();
        feed.bytes.clear();
        feed.pos = 0;
        feed.state = GzipFeedState::Eof;
    }

    fn is_eof(&self) -> bool {
        self.feed.borrow().state == GzipFeedState::Eof
    }

    fn clear_feed(&mut self) {
        let mut feed = self.feed.borrow_mut();
        feed.bytes.clear();
        feed.pos = 0;
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let feed_cap = self.feed.borrow().bytes.capacity();
        size_of::<Self>()
            .saturating_add(size_of::<RefCell<GzipFeedBuf>>())
            .saturating_add(feed_cap)
            .saturating_add(GZIP_DECODER_HEAP_BYTES)
    }

    pub(super) fn shrink_idle(&mut self) {
        let mut feed = self.feed.borrow_mut();
        if feed.pos == feed.bytes.len() {
            feed.bytes.clear();
            feed.pos = 0;
            feed.bytes.shrink_to(0);
        }
    }
}

fn drain_gzip(
    decompressor: &mut SseGzipDecoder,
    scratch: &mut [u8],
    epoch: u64,
    line_buf: &mut SseLineBuffer,
    accumulator: &mut FrameAccumulator,
    sink: &mut ChunkSink<'_>,
) -> Result<bool, WireError> {
    if scratch.is_empty() {
        decompressor.clear_feed();
        return Err(down(WireKind::Other("missing gzip inflate buffer".into())));
    }
    let at_eof = decompressor.is_eof();
    loop {
        if !sink.stream.live(epoch) {
            decompressor.clear_feed();
            sink.stop_exit = Some(SseExit::Closed);
            return Ok(false);
        }
        match decompressor.decoder.read(scratch) {
            Ok(0) => {
                decompressor.clear_feed();
                if at_eof {
                    return Ok(true);
                }
                return Err(down(WireKind::Dropped("the stream ended".into())));
            }
            Ok(n) => {
                let keep = match feed_plain(&scratch[..n], epoch, line_buf, accumulator, sink) {
                    Ok(keep) => keep,
                    Err(err) => {
                        decompressor.clear_feed();
                        return Err(err);
                    }
                };
                if !keep {
                    decompressor.clear_feed();
                    return Ok(false);
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock && !at_eof => {
                decompressor.clear_feed();
                return Ok(true);
            }
            Err(err) => {
                decompressor.clear_feed();
                return Err(down(WireKind::Dropped(format!("invalid gzip in event stream: {err}"))));
            }
        }
    }
}

fn inflate_chunk(
    decompressor: &mut SseGzipDecoder,
    input: &[u8],
    scratch: &mut [u8],
    epoch: u64,
    line_buf: &mut SseLineBuffer,
    accumulator: &mut FrameAccumulator,
    sink: &mut ChunkSink<'_>,
) -> Result<bool, WireError> {
    if input.is_empty() {
        return Ok(true);
    }
    decompressor.stage(input);
    drain_gzip(decompressor, scratch, epoch, line_buf, accumulator, sink)
}

fn finish_gzip_eof(
    decompressor: &mut SseGzipDecoder,
    scratch: &mut [u8],
    epoch: u64,
    line_buf: &mut SseLineBuffer,
    accumulator: &mut FrameAccumulator,
    sink: &mut ChunkSink<'_>,
) -> Result<bool, WireError> {
    decompressor.stage_eof();
    drain_gzip(decompressor, scratch, epoch, line_buf, accumulator, sink)
}

fn flush_sink(sink: &mut ChunkSink<'_>, epoch: u64) -> Option<SseExit> {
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
    sink.stop_exit.take()
}

fn finalize_eof(conn: &mut ActiveSse, inflate_buf: &mut [u8], needs_wake: &mut bool) -> SseExit {
    let Some(decompressor) = conn.gzip.as_deref_mut() else {
        return SseExit::Failed(down(WireKind::Dropped("the stream ended".into())));
    };
    let mut sink = ChunkSink {
        stream: &conn.stream,
        stream_state: &mut conn.stream_state,
        socket_state: &mut conn.socket_state,
        needs_wake,
        stop_exit: None,
        pending_delta: None,
    };
    let res = finish_gzip_eof(decompressor, inflate_buf, conn.epoch, &mut conn.line_buf, &mut conn.accumulator, &mut sink);
    if let Some(exit) = flush_sink(&mut sink, conn.epoch) {
        return exit;
    }
    match res {
        Ok(true) => SseExit::Failed(down(WireKind::Dropped("the stream ended".into()))),
        Ok(false) => SseExit::Closed,
        Err(err) => SseExit::Failed(err),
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
    let res = match res {
        Ok(ChunkStep::Eof) => match gzip.as_deref_mut() {
            Some(decompressor) => match finish_gzip_eof(decompressor, inflate_buf, epoch, line_buf, accumulator, &mut sink) {
                Ok(true) => Ok(ChunkStep::Eof),
                Ok(false) => Ok(ChunkStep::Stopped),
                Err(err) => Err(err),
            },
            None => Ok(ChunkStep::Eof),
        },
        other => other,
    };

    if let Some(exit) = flush_sink(&mut sink, epoch) {
        return Some(exit);
    }
    match res {
        Ok(ChunkStep::Continue) => None,
        Ok(ChunkStep::Stopped) => Some(SseExit::Closed),
        Ok(ChunkStep::Eof) => Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))),
        Err(err) => Some(SseExit::Failed(err)),
    }
}
