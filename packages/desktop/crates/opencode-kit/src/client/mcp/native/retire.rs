//! Native MCP connection retirement: outbox draining checks, closing finished connections, and
//! unwind-safe reactor teardown.

use std::sync::atomic::Ordering;

use rustc_hash::FxHashMap;

use super::dial::{close_polled_gracefully, close_raw_gracefully};
use super::io::{OutboundDrain, drain_outbound};
use super::machines::{ConnExit, McpIdle, mark_worked};
use super::{ActiveConn, PendingAttach, ReactorState, reactor_mutex, schedule_retry, schedule_waiting};
use crate::client::mcp::{Conn, lock, transition};

pub(super) fn check_outbox(conn: &mut ActiveConn, idle: &mut McpIdle) -> Option<ConnExit> {
    if !conn.outbox_pending.swap(false, Ordering::AcqRel) { return None; }
    if conn.ctx.is_closed() { return Some(ConnExit::HandleClosed); }
    match drain_outbound(conn) {
        OutboundDrain::Closed => Some(ConnExit::SocketClosed),
        OutboundDrain::Sent => { mark_worked(idle); None }
        OutboundDrain::Empty => None,
    }
}

pub(super) fn remove_closed(conns: &mut FxHashMap<usize, ActiveConn>, to_remove: &mut Vec<(usize, ConnExit)>, idle: &mut McpIdle) {
    for (key, exit) in to_remove.drain(..) {
        if let Some(conn) = conns.remove(&key) {
            mark_worked(idle);
            finish_conn(conn, exit);
        }
    }
}

pub(super) fn teardown_reactor_on_error(conns: &mut FxHashMap<usize, ActiveConn>) {
    let stranded: Vec<PendingAttach> = {
        let mut state = lock(reactor_mutex());
        match std::mem::replace(&mut *state, ReactorState::Stopped) {
            ReactorState::Running { incoming, .. } => incoming.into_iter().collect(),
            ReactorState::Stopped => Vec::new(),
        }
    };
    for (_, conn) in conns.drain() {
        let exit = if conn.ctx.is_closed() { ConnExit::HandleClosed } else { ConnExit::SocketClosed };
        finish_conn(conn, exit);
    }
    for pending in stranded {
        if pending.ctx.is_closed() { close_raw_gracefully(*pending.ws); }
        else { drop(pending.ws); schedule_retry(pending.ctx); }
    }
}

fn finish_conn(mut conn: ActiveConn, exit: ConnExit) {
    conn.ws.delete();
    match exit {
        ConnExit::HandleClosed | ConnExit::ReceiverDropped => {
            lock(&conn.ctx.shared.state).conn = Conn::Closed;
            close_polled_gracefully(conn.ws);
            if matches!(exit, ConnExit::ReceiverDropped) { (conn.ctx.waker)(); }
        }
        ConnExit::SocketClosed => {
            let wait = if conn.ready.initialized() { conn.ctx.options.reconnect_min } else { conn.ctx.delay };
            let next = wait.saturating_mul(2).min(conn.ctx.options.reconnect_max);
            if !transition(&conn.ctx.shared, |_| Some(Conn::Waiting { unsupported: false }), &conn.ctx.waker) {
                close_polled_gracefully(conn.ws);
                return;
            }
            drop((conn.ws, conn.out, conn.out_rx, conn.pending_writes));
            schedule_waiting(conn.ctx, wait, next);
        }
    }
}
