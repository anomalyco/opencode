//! Reactor connection retirement: closing finished sockets and unwind-safe teardown that
//! reschedules every live stream.

use std::collections::{HashMap, VecDeque};

use super::machines::{SseExit, SseIdle, SseIdleEvent, SseSocketState, step_sse_idle};
use super::schedule::{FailedStream, current_wake_epoch, handle_failure, notify_failures_isolated};
use super::{ActiveSse, PendingAttach, ReactorState, lock_reactor};
use crate::client::sse::down;
use crate::client::worker::{StreamEvent, stream_step};
use crate::wire_error::WireKind;

pub(super) fn remove_closed(conns: &mut HashMap<usize, ActiveSse>, to_remove: &mut Vec<(usize, SseExit)>, idle: &mut SseIdle) {
    for (key, exit) in to_remove.drain(..) {
        if let Some(conn) = conns.remove(&key) {
            let _ = step_sse_idle(idle, SseIdleEvent::Worked);
            finish_conn(conn, exit);
        }
    }
}

fn finish_conn(mut conn: ActiveSse, exit: SseExit) {
    // Always deregister from the OS poller BEFORE closing/dropping the socket FD.
    conn.sock.delete();
    drop(conn.sock);
    match exit {
        SseExit::Closed => {
            stream_step(&mut conn.stream_state, StreamEvent::Closed);
        }
        SseExit::Failed(err) => {
            let wake_epoch = match conn.socket_state {
                SseSocketState::AwaitingConnected { .. } => conn.dial_wake_epoch,
                SseSocketState::Open { .. } => current_wake_epoch(),
            };
            handle_failure(conn.stream, conn.epoch, conn.stream_state, err, wake_epoch);
        }
    }
}

pub(super) fn teardown_reactor_on_error(conns: &mut HashMap<usize, ActiveSse>, pending_attach: &mut VecDeque<PendingAttach>) {
    let stranded: Vec<PendingAttach> = {
        let mut state = lock_reactor();
        match std::mem::replace(&mut *state, ReactorState::Stopped) {
            ReactorState::Running { incoming, .. } => incoming.into_iter().collect(),
            ReactorState::Stopped => Vec::new(),
        }
    };

    // Deregister and close every active, pending, and stranded socket FD FIRST, before invoking
    // any external callbacks or scheduling retries.
    let mut failures = Vec::new();
    for (_, mut conn) in conns.drain() {
        conn.sock.delete();
        drop(conn.sock);
        if conn.stream.live(conn.epoch) {
            let wake_epoch = match conn.socket_state {
                SseSocketState::AwaitingConnected { .. } => conn.dial_wake_epoch,
                SseSocketState::Open { .. } => current_wake_epoch(),
            };
            failures.push(FailedStream {
                stream: conn.stream,
                epoch: conn.epoch,
                state: conn.stream_state,
                error: down(WireKind::Dropped("SSE reactor restarted".into())),
                dial_wake_epoch: wake_epoch,
            });
        } else {
            stream_step(&mut conn.stream_state, StreamEvent::Closed);
        }
    }
    for pending in pending_attach.drain(..).chain(stranded) {
        drop(pending.connected);
        if pending.stream.live(pending.epoch) {
            failures.push(FailedStream {
                stream: pending.stream,
                epoch: pending.epoch,
                state: pending.stream_state,
                error: down(WireKind::Dropped("SSE reactor restarted".into())),
                dial_wake_epoch: pending.dial_wake_epoch,
            });
        }
    }

    if failures.is_empty() {
        return;
    }
    if std::thread::panicking() {
        // Never invoke external `Waker` callbacks synchronously during panic unwind (a second
        // panic inside `Drop` would abort the whole process). Offload to the task pool instead.
        rune_core::task::spawn("opencode-sse-recover", move || notify_failures_isolated(failures)).ok();
    } else {
        notify_failures_isolated(failures);
    }
}
