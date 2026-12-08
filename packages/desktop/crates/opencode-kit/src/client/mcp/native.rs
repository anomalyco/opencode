//! Native client MCP WebSocket worker: dials, polls socket + outbox, and reconnects with backoff.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;
use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::protocol::{handle_frame, outbound_message};
use super::{CONNECT_TIMEOUT, ClientMcpOptions, Conn, McpCall, Outbound, Outbox, Shared, lock, transition};
use crate::client::Server;

/// How long a read waits for the rest of a frame once the socket said it has data.
const READ_TIMEOUT: Duration = Duration::from_millis(200);
/// Idle grace period before an `opencode-mcp-*` thread drains its thread-local mimalloc heap.
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune::task::idle()` runs on an `opencode-mcp-*` thread.
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);
/// Floor below which a remaining cooling delay collects immediately so millisecond-resolution
/// OS wait APIs cannot round a sub-millisecond timeout down to `0` and spin.
const MIN_WAIT_SLICE: Duration = Duration::from_millis(1);

/// Explicit idle-heap collection state machine for an `opencode-mcp-*` worker thread (matching
/// Wave 3 `#2592`: `2 s` quiet grace, `30 s` minimum cooldown, zero extra wakeups once `Clean`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpIdle {
    Clean { last: Option<Instant> },
    Dirty { last: Option<Instant> },
    Cooling { last: Option<Instant>, deadline: Instant },
}

enum McpIdleEvent {
    Worked,
    Quiet { now: Instant, timed_out: bool },
}

enum McpIdleStep {
    Wait(Duration),
    Collect,
    Park,
}

fn step_mcp_idle(state: &mut McpIdle, event: McpIdleEvent) -> McpIdleStep {
    match (*state, event) {
        (
            McpIdle::Clean { last } | McpIdle::Dirty { last } | McpIdle::Cooling { last, .. },
            McpIdleEvent::Worked,
        ) => {
            *state = McpIdle::Dirty { last };
            McpIdleStep::Park
        }
        (McpIdle::Dirty { last }, McpIdleEvent::Quiet { now, .. }) => {
            let quiet = now + IDLE_COLLECT_DELAY;
            let deadline = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            *state = McpIdle::Cooling { last, deadline };
            McpIdleStep::Wait(deadline.saturating_duration_since(now))
        }
        (McpIdle::Cooling { .. }, McpIdleEvent::Quiet { now, timed_out: true }) => {
            *state = McpIdle::Clean { last: Some(now) };
            McpIdleStep::Collect
        }
        (McpIdle::Cooling { deadline, .. }, McpIdleEvent::Quiet { now, timed_out: false }) => {
            match deadline.checked_duration_since(now) {
                Some(rem) if rem >= MIN_WAIT_SLICE => McpIdleStep::Wait(rem),
                _ => {
                    *state = McpIdle::Clean { last: Some(now) };
                    McpIdleStep::Collect
                }
            }
        }
        (McpIdle::Clean { .. }, McpIdleEvent::Quiet { .. }) => McpIdleStep::Park,
    }
}

enum OutboundDrain {
    Empty,
    Sent,
    Closed,
}

/// Waits out `delay` before the next dial; false when the socket was closed meanwhile.
/// If the thread heap is dirty and `delay` outlasts the grace/cooldown deadline, drains the heap
/// once with no locks held before sleeping the rest of the backoff.
fn wait_backoff(shared: &Shared, delay: Duration, unsupported: bool, waker: &Waker, idle: &mut McpIdle) -> bool {
    if !transition(shared, |_| Some(Conn::Waiting { unsupported }), waker) {
        return false;
    }
    let until = rune::time::now() + delay;
    let mut timed_out = false;
    loop {
        let now = rune::time::now();
        let Some(rem) = until.checked_duration_since(now) else {
            return !lock(&shared.state).conn.closed();
        };
        if rem.is_zero() {
            return !lock(&shared.state).conn.closed();
        }
        let wait = match step_mcp_idle(idle, McpIdleEvent::Quiet { now, timed_out }) {
            McpIdleStep::Collect => {
                timed_out = false;
                rune::task::idle();
                continue;
            }
            McpIdleStep::Wait(grace) => grace.min(rem),
            McpIdleStep::Park => rem,
        };
        let st = lock(&shared.state);
        if st.conn.closed() {
            return false;
        }
        let (st, res) = shared.cv.wait_timeout(st, wait).unwrap_or_else(|e| e.into_inner());
        let closed = st.conn.closed();
        drop(st);
        if closed {
            return false;
        }
        timed_out = res.timed_out() && wait < rem;
    }
}

enum ConnectOutcome {
    Connected(Box<WebSocket<MaybeTlsStream<TcpStream>>>),
    Unsupported,
    Failed,
}

fn dial(server: &Server, url: &str) -> ConnectOutcome {
    let Ok(mut req) = url.into_client_request() else { return ConnectOutcome::Failed };
    if let Some(auth) = &server.auth
        && let Ok(val) = HeaderValue::from_str(auth)
    {
        req.headers_mut().insert("Authorization", val);
    }
    let Some(addr) = resolve_ws_addr(url) else { return ConnectOutcome::Failed };
    let Ok(tcp) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) else { return ConnectOutcome::Failed };
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
    tcp.set_write_timeout(Some(CONNECT_TIMEOUT)).ok();
    // A `wss://` server's certificate is checked as the operating system checks it (`net_trust`);
    // a `ws://` one (the local server) builds no TLS configuration.
    let tls = url.starts_with("wss:");
    match tungstenite::client_tls_with_config(req, tcp, None, tls.then(net_trust::rustls_client_config).flatten().map(tungstenite::Connector::Rustls)) {
        Ok((ws, _)) => ConnectOutcome::Connected(Box::new(ws)),
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp)))
            if matches!(resp.status().as_u16(), 404 | 405 | 501) =>
        {
            // A 404 tagged `LocationNotFoundError` means the route exists but the location is
            // missing, not that the server lacks the client-MCP endpoint.
            if resp.status().as_u16() == 404
                && resp
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                    .is_some_and(|v| v["_tag"].as_str() == Some("LocationNotFoundError"))
            {
                ConnectOutcome::Failed
            } else {
                ConnectOutcome::Unsupported
            }
        }
        Err(_) => ConnectOutcome::Failed,
    }
}

fn resolve_ws_addr(url: &str) -> Option<SocketAddr> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?']).next()?;
    let default_port = if scheme == "wss" || scheme == "https" { 443 } else { 80 };
    let host_port = if authority.starts_with('[') {
        if authority.contains("]:") { authority.to_owned() } else { format!("{authority}:{default_port}") }
    } else if authority.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        authority.replace("localhost", "127.0.0.1")
    } else {
        format!("{}:{default_port}", authority.replace("localhost", "127.0.0.1"))
    };
    if let Ok(a) = host_port.parse() {
        return Some(a);
    }
    host_port.to_socket_addrs().ok()?.next()
}

fn tcp_ref(ws: &WebSocket<MaybeTlsStream<TcpStream>>) -> &TcpStream {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

pub(super) fn run_worker(server: Server, options: ClientMcpOptions, calls: Sender<McpCall>, waker: Waker, shared: Arc<Shared>) {
    let url = server.client_mcp_url(&options.directory, &options.name);
    let mut delay = options.reconnect_min;
    let mut idle = McpIdle::Clean { last: None };

    loop {
        if !transition(&shared, |_| Some(Conn::Dialing), &waker) {
            return;
        }
        let outcome = dial(&server, &url);
        let _ = step_mcp_idle(&mut idle, McpIdleEvent::Worked);

        let mut ws = match outcome {
            ConnectOutcome::Connected(ws) => *ws,
            ConnectOutcome::Unsupported => {
                if !wait_backoff(&shared, options.unsupported_retry, true, &waker, &mut idle) {
                    return;
                }
                continue;
            }
            ConnectOutcome::Failed => {
                if !wait_backoff(&shared, delay, false, &waker, &mut idle) {
                    return;
                }
                delay = delay.saturating_mul(2).min(options.reconnect_max);
                continue;
            }
        };

        // The worker sleeps on the socket and on this poller's nudge: a reply or notice queued by
        // the app wakes it, as data arriving does; nothing else does.
        let Ok(wake) = polling::Poller::new() else {
            send_normal_close(&mut ws);
            drop(ws);
            if !wait_backoff(&shared, delay, false, &waker, &mut idle) {
                return;
            }
            continue;
        };
        let wake = Arc::new(wake);
        // SAFETY: the socket is removed from the poller (`delete` below) before `ws` closes it.
        #[allow(unsafe_code)]
        let added = unsafe { wake.add(tcp_ref(&ws), polling::Event::readable(0)) };
        if added.is_err() {
            send_normal_close(&mut ws);
            drop(ws);
            drop(wake);
            if !wait_backoff(&shared, delay, false, &waker, &mut idle) {
                return;
            }
            continue;
        }
        let (tx, out_rx) = channel::<Outbound>();
        let out = Outbox { tx, wake: wake.clone() };
        let tcp = tcp_ref(&ws).try_clone().ok();
        let open = out.clone();
        if !transition(&shared, move |_| Some(Conn::Open { tcp, out: open, ready: None, list_changed: true }), &waker) {
            wake.delete(tcp_ref(&ws)).ok();
            send_normal_close(&mut ws);
            return;
        }

        let mut initialized = false;
        let disconnected = serve_socket(&mut ws, &options, &calls, &waker, &shared, &out, &out_rx, &mut initialized, &mut idle);
        wake.delete(tcp_ref(&ws)).ok();
        if initialized {
            delay = options.reconnect_min;
        }

        let stopping = matches!(disconnected, LoopExit::ReceiverDropped) || !transition(&shared, |_| Some(Conn::Waiting { unsupported: false }), &waker);
        if stopping {
            lock(&shared.state).conn = Conn::Closed;
            send_normal_close(&mut ws);
            waker();
            return;
        }

        // Release WebSocket/TLS buffers before backoff and mark the heap dirty so idle heap
        // collection reclaims them if the backoff outlasts the grace/cooldown window.
        drop(ws);
        drop(out);
        drop(out_rx);
        drop(wake);
        let _ = step_mcp_idle(&mut idle, McpIdleEvent::Worked);
        if !wait_backoff(&shared, delay, false, &waker, &mut idle) {
            return;
        }
        delay = delay.saturating_mul(2).min(options.reconnect_max);
    }
}

enum LoopExit {
    SocketClosed,
    ReceiverDropped,
}

#[allow(clippy::too_many_arguments)]
fn serve_socket(
    ws: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    options: &ClientMcpOptions,
    calls: &Sender<McpCall>,
    waker: &Waker,
    shared: &Shared,
    out: &Outbox,
    out_rx: &Receiver<Outbound>,
    initialized: &mut bool,
    idle: &mut McpIdle,
) -> LoopExit {
    let mut in_flight: usize = 0;
    tcp_ref(ws).set_write_timeout(Some(CONNECT_TIMEOUT)).ok();
    tcp_ref(ws).set_read_timeout(Some(READ_TIMEOUT)).ok();
    let mut events = polling::Events::new();

    loop {
        if lock(&shared.state).conn.closed() {
            return LoopExit::SocketClosed;
        }
        match drain_outbound(ws, out_rx, &mut in_flight) {
            OutboundDrain::Closed => return LoopExit::SocketClosed,
            OutboundDrain::Sent => {
                let _ = step_mcp_idle(idle, McpIdleEvent::Worked);
            }
            OutboundDrain::Empty => {}
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                let _ = step_mcp_idle(idle, McpIdleEvent::Worked);
                if !handle_frame(&mut |m| send_json(ws, m), text.as_str(), options, calls, waker, shared, out, &mut in_flight, initialized) {
                    return LoopExit::ReceiverDropped;
                }
            }
            Ok(Message::Binary(bytes)) => {
                let _ = step_mcp_idle(idle, McpIdleEvent::Worked);
                if let Ok(text) = std::str::from_utf8(&bytes)
                    && !handle_frame(&mut |m| send_json(ws, m), text, options, calls, waker, shared, out, &mut in_flight, initialized)
                {
                    return LoopExit::ReceiverDropped;
                }
            }
            Ok(Message::Ping(_)) => {
                if ws.flush().is_err() {
                    return LoopExit::SocketClosed;
                }
            }
            Ok(Message::Pong(_) | Message::Frame(_)) => {}
            Ok(Message::Close(_)) => return LoopExit::SocketClosed,
            Err(tungstenite::Error::Io(ref err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) =>
            {
                if !wait_socket(ws, shared, out, out_rx, &mut in_flight, &mut events, idle) {
                    return LoopExit::SocketClosed;
                }
            }
            Err(_) => return LoopExit::SocketClosed,
        }
    }
}

/// Sleeps until `ws` is readable, flushing any outbound replies pushed via `out.wake.notify()`
/// without stalling on a `200 ms` read timeout, and draining the thread-local mimalloc heap once
/// after the `2 s` quiet grace (`30 s` cooldown) with no locks held before parking indefinitely.
fn wait_socket(
    ws: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    shared: &Shared,
    out: &Outbox,
    out_rx: &Receiver<Outbound>,
    in_flight: &mut usize,
    events: &mut polling::Events,
    idle: &mut McpIdle,
) -> bool {
    loop {
        if lock(&shared.state).conn.closed() {
            return false;
        }
        match drain_outbound(ws, out_rx, in_flight) {
            OutboundDrain::Closed => return false,
            OutboundDrain::Sent => {
                let _ = step_mcp_idle(idle, McpIdleEvent::Worked);
            }
            OutboundDrain::Empty => {}
        }
        let timeout = match step_mcp_idle(idle, McpIdleEvent::Quiet { now: rune::time::now(), timed_out: false }) {
            McpIdleStep::Collect => {
                rune::task::idle();
                continue;
            }
            McpIdleStep::Wait(rem) => Some(rem),
            McpIdleStep::Park => None,
        };
        // Everything read: sleep until the socket has data, the app queued a reply, or the grace
        // deadline fires. `modify` re-arms the one-shot interest; a nudge sent meanwhile is kept.
        events.clear();
        if out.wake.modify(tcp_ref(ws), polling::Event::readable(0)).is_err() {
            return false;
        }
        let Ok(ready) = out.wake.wait(events, timeout) else {
            return false;
        };
        if ready > 0 {
            return true;
        }
    }
}

fn drain_outbound(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>, out_rx: &Receiver<Outbound>, in_flight: &mut usize) -> OutboundDrain {
    let mut wrote = false;
    loop {
        let Ok(out) = out_rx.try_recv() else { break };
        let msg = outbound_message(out, in_flight);
        if ws.write(Message::Text(msg.to_string().into())).is_err() {
            return OutboundDrain::Closed;
        }
        wrote = true;
    }
    if !wrote {
        return OutboundDrain::Empty;
    }
    if ws.flush().is_ok() { OutboundDrain::Sent } else { OutboundDrain::Closed }
}

fn send_json(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>, msg: &Value) -> bool {
    ws.send(Message::Text(msg.to_string().into())).is_ok()
}

fn send_normal_close(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>) {
    tcp_ref(ws).set_write_timeout(Some(Duration::from_millis(250))).ok();
    ws.close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })).ok();
    ws.flush().ok();
}
