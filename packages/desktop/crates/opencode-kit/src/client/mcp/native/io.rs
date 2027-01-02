//! Native MCP socket I/O: outbound draining, bounded per-turn reads, frame dispatch, and
//! write-buffer flushing.

use std::collections::VecDeque;
use std::io::ErrorKind;

use tungstenite::Message;

use super::ActiveConn;
use super::machines::{ConnExit, ReadBudget, WriteState};
use crate::client::mcp::mark_ready;
use crate::client::mcp::protocol::{FrameAction, SendOutcome, handle_frame, outbound_message};
use crate::client::polled::McpReactorWebSocket;

/// Maximum WebSocket frames read per connection per reactor turn before yielding to sibling sockets.
const MAX_READS_PER_TURN: usize = 64;

pub(super) enum OutboundDrain { Empty, Sent, Closed }

pub(super) fn drain_outbound(conn: &mut ActiveConn) -> OutboundDrain {
    let mut queued = false;
    while let Ok(out) = conn.out_rx.try_recv() {
        let msg = outbound_message(out, &mut conn.in_flight);
        conn.pending_writes.push_back(Message::Text(msg.to_string().into()));
        queued = true;
    }
    if !queued && conn.write_state == WriteState::Idle { return OutboundDrain::Empty; }
    if flush_conn(conn) {
        if queued { OutboundDrain::Sent } else { OutboundDrain::Empty }
    } else {
        OutboundDrain::Closed
    }
}

fn maybe_mark_ready(conn: &mut ActiveConn) {
    if conn.write_state == WriteState::Idle
        && let Some(listed_gen) = conn.ready.on_write_idle()
    {
        mark_ready(&conn.ctx.shared, listed_gen, &conn.ctx.waker);
    }
}

pub(super) fn flush_conn(conn: &mut ActiveConn) -> bool {
    if !flush_writes(&mut conn.ws, &mut conn.pending_writes, &mut conn.write_state) { return false; }
    maybe_mark_ready(conn);
    true
}

fn is_retryable_io(err: &tungstenite::Error, allow_timeout: bool) -> bool {
    matches!(
        err,
        tungstenite::Error::Io(e)
            if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
                || (allow_timeout && e.kind() == ErrorKind::TimedOut)
    )
}

pub(super) fn drive_reads(conn: &mut ActiveConn) -> (bool, Option<ConnExit>) {
    let mut worked = false;
    for _ in 0..MAX_READS_PER_TURN {
        if conn.ctx.is_closed() { return (worked, Some(ConnExit::HandleClosed)); }
        let msg = match conn.ws.read() {
            Ok(msg) => msg,
            Err(ref err) if is_retryable_io(err, true) => {
                if conn.ws.tls_wants_write() { conn.write_state = WriteState::WantWrite; }
                conn.read_budget = ReadBudget::Drained;
                return (worked, None);
            }
            Err(_) => return (worked, Some(ConnExit::SocketClosed)),
        };
        if matches!(msg, Message::Close(_)) { return (worked, Some(ConnExit::SocketClosed)); }
        worked = true;
        let exit = match msg {
            Message::Text(text) => dispatch_text_frame(conn, text.as_str()),
            Message::Binary(bytes) => std::str::from_utf8(&bytes).ok().and_then(|t| dispatch_text_frame(conn, t)),
            Message::Ping(_) if !flush_conn(conn) => Some(ConnExit::SocketClosed),
            _ => None,
        };
        if let Some(exit) = exit { return (worked, Some(exit)); }
    }
    conn.read_budget = ReadBudget::Continue;
    (worked, None)
}

fn dispatch_text_frame(conn: &mut ActiveConn, text: &str) -> Option<ConnExit> {
    let mut write_failed = false;
    let action = handle_frame(
        &conn.ctx.server,
        &mut |m| {
            let outcome = enqueue_write(&mut conn.ws, &mut conn.pending_writes, &mut conn.write_state, Message::Text(m.to_string().into()));
            if outcome == SendOutcome::Failed { write_failed = true; }
            outcome
        },
        text, &conn.ctx.options, &conn.ctx.calls, &conn.ctx.waker, &conn.ctx.shared, &conn.out, &mut conn.in_flight,
    );
    match action {
        FrameAction::Initialized => conn.ready.on_initialized(),
        FrameAction::ToolsQueued(listed_gen) => conn.ready.on_tools_queued(listed_gen),
        FrameAction::ToolsFlushed => conn.ready.on_tools_flushed(),
        FrameAction::ReceiverDropped => return Some(ConnExit::ReceiverDropped),
        FrameAction::Continue => {}
    }
    if write_failed { return Some(ConnExit::SocketClosed); }
    maybe_mark_ready(conn);
    None
}

fn enqueue_write(ws: &mut McpReactorWebSocket, pending_writes: &mut VecDeque<Message>, write_state: &mut WriteState, msg: Message) -> SendOutcome {
    pending_writes.push_back(msg);
    if !flush_writes(ws, pending_writes, write_state) { return SendOutcome::Failed; }
    match *write_state {
        WriteState::Idle => SendOutcome::Flushed,
        WriteState::WantWrite => SendOutcome::Queued,
    }
}

fn flush_writes(ws: &mut McpReactorWebSocket, pending_writes: &mut VecDeque<Message>, write_state: &mut WriteState) -> bool {
    loop {
        let before = pending_writes.len();
        while let Some(msg) = pending_writes.pop_front() {
            match ws.write(msg) {
                Ok(()) => {}
                Err(tungstenite::Error::WriteBufferFull(back)) => { pending_writes.push_front(*back); break; }
                Err(ref err) if is_retryable_io(err, false) => { *write_state = WriteState::WantWrite; return true; }
                Err(_) => return false,
            }
        }
        match ws.flush() {
            Ok(()) => {
                if pending_writes.is_empty() {
                    *write_state = if ws.tls_wants_write() { WriteState::WantWrite } else { WriteState::Idle };
                    return true;
                }
                // `flush()` succeeded yet could not drain a queued frame: fail cleanly rather than spin.
                if pending_writes.len() == before { return false; }
            }
            Err(ref err) if is_retryable_io(err, false) => { *write_state = WriteState::WantWrite; return true; }
            Err(_) => return false,
        }
    }
}
