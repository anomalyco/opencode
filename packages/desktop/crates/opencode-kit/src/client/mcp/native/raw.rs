//! Safe, zero-idle-poll raw text WebSocket helpers for native callers (`#![forbid(unsafe_code)]`
//! feature crates):
//! - [`Server::dial_client_mcp_raw`] reuses `client/mcp/native/dial.rs` (auth, `net_trust`, and
//!   `404` `LocationNotFoundError` vs `Unsupported` classification) for raw JSON-RPC passthrough.
//! - [`dial_loopback_ws`] opens a plain `ws://127.0.0.1:<port><path>` socket with
//!   `Authorization: Bearer <token>` and **no** `Origin` header.
//! - [`RawWsConn::run`] drives full-duplex non-blocking I/O over [`PolledWebSocket`] so callers
//!   sleep with zero CPU when idle and wake immediately on outbound frames or close.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Duration;

use polling::{Event, Events, Poller};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, HandshakeError, Message};

use super::dial::{ConnectOutcome, RawWebSocket, dial, send_normal_close};
use crate::client::{ClientWebSocket, Server};
use crate::client::polled::{McpReactorWebSocket, PolledSocket};

const SOCKET_KEY: usize = 1;
const MAX_READS_PER_TURN: usize = 64;

/// Outbound command queued for a running [`RawWsConn`].
pub enum RawWsOut {
    Text(String),
    Close,
}

/// Inbound event delivered by [`RawWsConn::run`].
pub enum RawWsEvent {
    Text(String),
    Closed { code: Option<u16>, reason: String },
}

/// Result of dialing a raw text WebSocket.
pub enum RawDialOutcome {
    Connected(RawWsConn),
    /// Server responded 404/405/501 (not `LocationNotFoundError`).
    Unsupported,
    /// Server responded 404 with `_tag == "LocationNotFoundError"`.
    LocationNotFound,
    /// Server responded with another non-101 HTTP status.
    Http(u16),
    /// Transport, DNS, timeout, or handshake failure.
    Failed(String),
}

/// Cloneable sender that wakes the [`RawWsConn`] poller immediately on enqueue or close.
#[derive(Clone)]
pub struct RawWsSender {
    tx: SyncSender<RawWsOut>,
    poller: Arc<Poller>,
    closed: Arc<AtomicBool>,
}

impl RawWsSender {
    /// Queues a text frame without blocking. Returns `false` if the bounded queue is full or closed.
    pub fn try_send_text(&self, text: String) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        match self.tx.try_send(RawWsOut::Text(text)) {
            Ok(()) => {
                self.poller.notify().ok();
                true
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
        }
    }

    /// Queues a text frame, blocking briefly only if the bounded queue is full.
    pub fn send_text(&self, text: String) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        if self.tx.send(RawWsOut::Text(text)).is_ok() {
            self.poller.notify().ok();
            true
        } else {
            false
        }
    }

    /// Requests a graceful `1000 Normal` close and wakes the poller without blocking.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.tx.try_send(RawWsOut::Close).ok();
        self.poller.notify().ok();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// An upgraded, not-yet-running raw text WebSocket paired with its bounded outbound channel.
pub struct RawWsConn {
    ws: Box<RawWebSocket>,
    poller: Arc<Poller>,
    out_rx: Receiver<RawWsOut>,
    sender: RawWsSender,
}

impl RawWsConn {
    fn from_raw(mut ws: Box<RawWebSocket>, queue_cap: usize) -> Result<Self, String> {
        if let Some(tcp) = ws.tcp_ref() {
            tcp.set_nodelay(true).ok();
        }
        ws.set_read_timeout(None).ok();
        ws.set_write_timeout(None).ok();
        if let Err(err) = ws.set_nonblocking(true) {
            send_normal_close(&mut ws);
            return Err(format!("set_nonblocking failed: {err}"));
        }
        let poller = match Poller::new() {
            Ok(p) => Arc::new(p),
            Err(err) => {
                send_normal_close(&mut ws);
                return Err(format!("poller init failed: {err}"));
            }
        };
        let (tx, out_rx) = sync_channel(queue_cap.max(1));
        let closed = Arc::new(AtomicBool::new(false));
        let sender = RawWsSender { tx, poller: Arc::clone(&poller), closed };
        Ok(Self { ws, poller, out_rx, sender })
    }

    /// Returns a cloneable sender handle for outbound frames and shutdown.
    pub fn sender(&self) -> RawWsSender {
        self.sender.clone()
    }

    /// Drives the socket until closed, errored, or `on_event` returns `false`.
    /// Always emits at most one terminal [`RawWsEvent::Closed`] (unless `on_event` stopped early).
    pub fn run(self, mut on_event: impl FnMut(RawWsEvent) -> bool) {
        let Self { ws, poller, out_rx, sender } = self;
        let closed_flag = sender.closed;
        let attached = match *ws {
            ClientWebSocket::Tcp(raw) => {
                PolledSocket::add(Arc::clone(&poller), *raw, Event::readable(SOCKET_KEY))
                    .map(McpReactorWebSocket::Polled)
                    .map_err(|(w, e)| (ClientWebSocket::Tcp(Box::new(w)), e))
            }
            ClientWebSocket::P2p(raw) => {
                let wake_poller = Arc::clone(&poller);
                raw.get_ref().set_readiness_waker(Some(Arc::new(move || {
                    wake_poller.notify().ok();
                })));
                Ok(McpReactorWebSocket::P2p(raw))
            }
        };
        let mut polled = match attached {
            Ok(p) => p,
            Err((mut raw, err)) => {
                closed_flag.store(true, Ordering::Release);
                send_normal_close(&mut raw);
                let _ = on_event(RawWsEvent::Closed { code: None, reason: err.to_string() });
                return;
            }
        };

        let mut pending: VecDeque<Message> = VecDeque::new();
        let mut want_write = false;
        let mut events = Events::with_capacity(std::num::NonZeroUsize::new(8).unwrap_or(std::num::NonZeroUsize::MIN));
        let mut close_info: (Option<u16>, String) = (None, String::new());
        let mut graceful = false;

        'outer: loop {
            if closed_flag.load(Ordering::Acquire) {
                graceful = true;
                break;
            }
            while let Ok(item) = out_rx.try_recv() {
                match item {
                    RawWsOut::Text(text) => pending.push_back(Message::Text(text.into())),
                    RawWsOut::Close => {
                        graceful = true;
                        break 'outer;
                    }
                }
            }
            if (!pending.is_empty() || want_write) && !flush_pending(&mut polled, &mut pending, &mut want_write) {
                close_info = (None, "WebSocket write failed".into());
                break;
            }

            let mut read_more = false;
            for idx in 0..MAX_READS_PER_TURN {
                if closed_flag.load(Ordering::Acquire) {
                    graceful = true;
                    break 'outer;
                }
                match polled.read() {
                    Ok(Message::Text(text)) => {
                        if !on_event(RawWsEvent::Text(text.as_str().to_owned())) {
                            graceful = true;
                            break 'outer;
                        }
                    }
                    Ok(Message::Binary(bytes)) => {
                        if let Ok(text) = std::str::from_utf8(&bytes)
                            && !on_event(RawWsEvent::Text(text.to_owned()))
                        {
                            graceful = true;
                            break 'outer;
                        }
                    }
                    Ok(Message::Ping(_)) => {
                        if !flush_pending(&mut polled, &mut pending, &mut want_write) {
                            close_info = (None, "WebSocket pong flush failed".into());
                            break 'outer;
                        }
                    }
                    Ok(Message::Close(frame)) => {
                        close_info = match frame {
                            Some(f) => (Some(u16::from(f.code)), f.reason.to_string()),
                            None => (Some(1000), String::new()),
                        };
                        break 'outer;
                    }
                    Ok(Message::Pong(_) | Message::Frame(_)) => {}
                    Err(ref err) if is_would_block(err) => {
                        if polled.tls_wants_write() {
                            want_write = true;
                        }
                        break;
                    }
                    Err(err) => {
                        close_info = (None, err.to_string());
                        break 'outer;
                    }
                }
                if idx + 1 == MAX_READS_PER_TURN {
                    read_more = true;
                }
            }
            if read_more {
                continue;
            }
            if !pending.is_empty() && !flush_pending(&mut polled, &mut pending, &mut want_write) {
                close_info = (None, "WebSocket write failed".into());
                break;
            }
            if polled.is_p2p() {
                if polled.p2p_has_readable() {
                    continue;
                }
            } else {
                let interest = if want_write || !pending.is_empty() {
                    Event::all(SOCKET_KEY)
                } else {
                    Event::readable(SOCKET_KEY)
                };
                if let Err(err) = polled.modify(interest) {
                    close_info = (None, err.to_string());
                    break;
                }
            }
            events.clear();
            if let Err(err) = poller.wait(&mut events, None)
                && err.kind() != ErrorKind::Interrupted
            {
                close_info = (None, err.to_string());
                break;
            }
        }

        closed_flag.store(true, Ordering::Release);
        if graceful {
            polled.close_blocking(Some(tungstenite::protocol::CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Normal,
                reason: "".into(),
            }));
        } else {
            polled.delete();
        }
        let _ = on_event(RawWsEvent::Closed { code: close_info.0, reason: close_info.1 });
    }
}

fn is_would_block(err: &WsError) -> bool {
    matches!(err, WsError::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted | ErrorKind::TimedOut))
}

fn flush_pending(ws: &mut McpReactorWebSocket, pending: &mut VecDeque<Message>, want_write: &mut bool) -> bool {
    loop {
        let before = pending.len();
        while let Some(msg) = pending.pop_front() {
            match ws.write(msg) {
                Ok(()) => {}
                Err(WsError::WriteBufferFull(back)) => {
                    pending.push_front(*back);
                    break;
                }
                Err(ref err) if is_would_block(err) => {
                    *want_write = true;
                    return true;
                }
                Err(_) => return false,
            }
        }
        match ws.flush() {
            Ok(()) => {
                if pending.is_empty() {
                    *want_write = ws.tls_wants_write();
                    return true;
                }
                if pending.len() == before {
                    return false;
                }
            }
            Err(ref err) if is_would_block(err) => {
                *want_write = true;
                return true;
            }
            Err(_) => return false,
        }
    }
}

/// Dials a plain loopback `ws://127.0.0.1:<port><path>` WebSocket with `Host: 127.0.0.1:<port>`,
/// `Authorization: Bearer <bearer_token>`, and **no** `Origin` header.
pub fn dial_loopback_ws(
    port: u16,
    path: &str,
    bearer_token: &str,
    max_message_bytes: usize,
    queue_cap: usize,
    timeout: Duration,
) -> RawDialOutcome {
    let host = format!("127.0.0.1:{port}");
    let url = format!("ws://{host}{path}");
    let mut req = match url.as_str().into_client_request() {
        Ok(r) => r,
        Err(err) => return RawDialOutcome::Failed(err.to_string()),
    };
    req.headers_mut().remove("Origin");
    req.headers_mut().remove("origin");
    if let Ok(val) = HeaderValue::from_str(&host) {
        req.headers_mut().insert("Host", val);
    }
    let auth = format!("Bearer {bearer_token}");
    let Ok(auth_val) = HeaderValue::from_str(&auth) else {
        return RawDialOutcome::Failed("invalid bearer token header".into());
    };
    req.headers_mut().insert("Authorization", auth_val);

    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let tcp = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(err) => return RawDialOutcome::Failed(err.to_string()),
    };
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(timeout)).ok();
    tcp.set_write_timeout(Some(timeout)).ok();

    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(max_message_bytes);
    cfg.max_frame_size = Some(max_message_bytes);
    cfg.read_buffer_size = 64 * 1024;
    cfg.write_buffer_size = 64 * 1024;

    match tungstenite::client::client_with_config(req, MaybeTlsStream::Plain(tcp), Some(cfg)) {
        Ok((ws, _)) => match RawWsConn::from_raw(Box::new(ClientWebSocket::Tcp(Box::new(ws))), queue_cap) {
            Ok(conn) => RawDialOutcome::Connected(conn),
            Err(err) => RawDialOutcome::Failed(err),
        },
        Err(HandshakeError::Failure(WsError::Http(resp))) => {
            let status = resp.status().as_u16();
            if matches!(status, 404 | 405 | 501) {
                RawDialOutcome::Unsupported
            } else {
                RawDialOutcome::Http(status)
            }
        }
        Err(HandshakeError::Failure(err)) => RawDialOutcome::Failed(err.to_string()),
        Err(HandshakeError::Interrupted(_)) => RawDialOutcome::Failed("handshake interrupted".into()),
    }
}

impl Server {
    /// Dials `/api/experimental/client-mcp?location[directory]=…&name=…` once for raw JSON-RPC
    /// text-frame passthrough, reusing [`Server::client_mcp_url`], auth, `net_trust`, and `404`
    /// `LocationNotFoundError` vs `Unsupported` classification.
    pub fn dial_client_mcp_raw(&self, directory: &str, name: &str, queue_cap: usize) -> RawDialOutcome {
        let url = self.client_mcp_url(directory, name);
        match dial(self, &url) {
            ConnectOutcome::Connected(ws) => match RawWsConn::from_raw(ws, queue_cap) {
                Ok(conn) => RawDialOutcome::Connected(conn),
                Err(err) => RawDialOutcome::Failed(err),
            },
            ConnectOutcome::Unsupported => RawDialOutcome::Unsupported,
            ConnectOutcome::LocationNotFound => RawDialOutcome::LocationNotFound,
            ConnectOutcome::Failed => RawDialOutcome::Failed("client-mcp dial failed".into()),
        }
    }
}
