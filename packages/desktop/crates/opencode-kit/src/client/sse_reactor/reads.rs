//! Non-blocking socket reads: TLS flush, bounded per-turn read loop, and wire-byte decoding
//! into SSE frames.

use std::io::ErrorKind;

use rune_core::time::Instant;

use super::{ActiveSse, MAX_READS_PER_TURN};
use super::machines::{ReadBudget, SseExit, SseSocketEffect, SseSocketEvent, TlsWriteState};
use crate::client::sse::{ChunkState, ChunkStep, FrameOutcome, down};
use crate::client::worker::{FrameDelivery, deliver_frame_effects};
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

pub(super) fn drive_reads(conn: &mut ActiveSse, read_buf: &mut [u8]) -> (bool, Option<SseExit>) {
    let mut worked = false;
    let mut needs_wake = false;

    if !conn.leftover.is_empty() {
        worked = true;
        let leftover = std::mem::take(&mut conn.leftover);
        if let Some(exit) = feed_wire_bytes(conn, &leftover, &mut needs_wake) {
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
                if let Some(exit) = feed_wire_bytes(conn, &read_buf[..n], &mut needs_wake) {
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

fn feed_wire_bytes(conn: &mut ActiveSse, raw: &[u8], needs_wake: &mut bool) -> Option<SseExit> {
    let ActiveSse { chunk_state, line_buf, accumulator, stream, epoch, stream_state, socket_state, .. } = conn;
    let epoch = *epoch;
    let mut stop_exit: Option<SseExit> = None;

    let res = chunk_state.feed(raw, &mut |decoded| {
        if !stream.live(epoch) {
            stop_exit = Some(SseExit::Closed);
            return Ok(false);
        }
        if !decoded.is_empty() {
            let now = Instant::now();
            stream.heard(epoch, now);
            if socket_state.step(SseSocketEvent::BytesHeard { now }) == SseSocketEffect::TimedOut {
                return Err(down(WireKind::TimedOut));
            }
        }
        line_buf.feed(decoded, &mut |line| {
            if !stream.live(epoch) {
                stop_exit = Some(SseExit::Closed);
                return Ok(false);
            }
            if socket_state.step(SseSocketEvent::Tick { now: Instant::now() }) == SseSocketEffect::TimedOut {
                return Err(down(WireKind::TimedOut));
            }
            let event = match accumulator.step(line) {
                FrameOutcome::None => return Ok(true),
                FrameOutcome::Event(event) => event,
                FrameOutcome::Error(err) => return Err(err),
            };
            let idle_limit = stream.idle;
            match deliver_frame_effects(stream_state, event, &stream.inbox, || {
                let _ = socket_state.step(SseSocketEvent::Connected { now: Instant::now(), idle_limit });
            })? {
                FrameDelivery::InboxClosed => {
                    stream.close();
                    stop_exit = Some(SseExit::Closed);
                    Ok(false)
                }
                FrameDelivery::Delivered(sent) => {
                    if sent { *needs_wake = true; }
                    Ok(true)
                }
            }
        })
    });

    if let Some(exit) = stop_exit { return Some(exit); }
    match res {
        Ok(ChunkStep::Continue) => None,
        Ok(ChunkStep::Stopped) => Some(SseExit::Closed),
        Ok(ChunkStep::Eof) => Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))),
        Err(err) => Some(SseExit::Failed(err)),
    }
}
