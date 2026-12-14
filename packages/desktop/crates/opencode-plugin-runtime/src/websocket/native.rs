//! Native WebSocket worker thread (`tungstenite` + `net-trust` TLS, backpressure, clean close).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::http::header::{HeaderName, HeaderValue};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, Message, WebSocket};

use super::{Control, OutboundCmd, WsEvent, WsPhase};

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_HANDSHAKE_WAIT: Duration = Duration::from_millis(250);
const BACKPRESSURE_WAIT: Duration = Duration::from_millis(50);
const MAX_MESSAGE_BYTES: usize = 16 << 20;
const MAX_FRAME_BYTES: usize = 4 << 20;

const RESERVED_HEADERS: &[&str] = &[
    "host",
    "upgrade",
    "connection",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-extensions",
];

pub(super) fn run(
    control: Control,
    url: String,
    headers: BTreeMap<String, String>,
    protocols: Vec<String>,
    rx: Receiver<OutboundCmd>,
) {
    let mut ws = match dial(&control, &url, &headers, &protocols) {
        Ok(ws) => ws,
        Err(err) => {
            if control.state() != WsPhase::Closed {
                control.apply_event(WsEvent::Failed(err));
            }
            return;
        }
    };

    match control.state() {
        WsPhase::Connecting => control.apply_event(WsEvent::Connected),
        WsPhase::Closing => {
            let (code, reason) = take_pending_close(&control);
            finish_close_handshake(&mut ws, &control, code, reason);
            return;
        }
        WsPhase::Closed | WsPhase::Open => {
            ws.close(None).ok();
            ws.flush().ok();
            return;
        }
    }

    let tcp = tcp_ref(&ws);
    tcp.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    let mut idle_polls: u32 = 0;
    let mut current_timeout = Duration::from_millis(5);
    tcp.set_read_timeout(Some(current_timeout)).ok();

    loop {
        let Some(sent_any) = drain_outbound(&mut ws, &rx, &control) else {
            return;
        };
        if sent_any {
            idle_polls = 0;
            set_poll_timeout(&ws, &mut current_timeout, Duration::from_millis(5));
        }

        // Backpressure: pause socket reads while the inbound queue is at capacity so TCP
        // pushes back on the peer instead of silently dropping frames.
        if !control.has_inbound_capacity(4096) {
            if let Ok(guard) = control.inbox.state.lock() {
                control.inbox.space_ready.wait_timeout(guard, BACKPRESSURE_WAIT).ok();
            }
            continue;
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                idle_polls = 0;
                set_poll_timeout(&ws, &mut current_timeout, Duration::from_millis(5));
                control.apply_event(WsEvent::MessageText(text.to_string()));
            }
            Ok(Message::Binary(bytes)) => {
                idle_polls = 0;
                set_poll_timeout(&ws, &mut current_timeout, Duration::from_millis(5));
                control.apply_event(WsEvent::MessageBinary(bytes.to_vec()));
            }
            Ok(Message::Ping(_)) => {
                if let Err(e) = ws.flush() {
                    control.apply_event(WsEvent::Failed(e.to_string()));
                    return;
                }
            }
            Ok(Message::Pong(_) | Message::Frame(_)) => {}
            Ok(Message::Close(frame)) => {
                let (code, reason) = frame.map_or((1000, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                control.apply_event(WsEvent::PeerClosed { code, reason });
                return;
            }
            Err(WsError::Io(ref err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) =>
            {
                idle_polls = idle_polls.saturating_add(1);
                let next = if idle_polls < 10 {
                    Duration::from_millis(5)
                } else if idle_polls < 30 {
                    Duration::from_millis(25)
                } else {
                    Duration::from_millis(100)
                };
                set_poll_timeout(&ws, &mut current_timeout, next);
            }
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
                control.apply_event(WsEvent::PeerClosed { code: 1000, reason: String::new() });
                return;
            }
            Err(e) => {
                control.apply_event(WsEvent::Failed(e.to_string()));
                return;
            }
        }
    }
}

fn set_poll_timeout(ws: &WebSocket<MaybeTlsStream<TcpStream>>, cur: &mut Duration, want: Duration) {
    if *cur != want {
        *cur = want;
        tcp_ref(ws).set_read_timeout(Some(want)).ok();
    }
}

fn take_pending_close(control: &Control) -> (u16, String) {
    control
        .pending_close
        .lock()
        .ok()
        .and_then(|mut s| s.take())
        .unwrap_or_else(|| (1000, String::new()))
}

/// Sends our Close frame and waits briefly for the peer's Close reply (RFC 6455 §7.1.2).
fn finish_close_handshake(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>, control: &Control, code: u16, reason: String) {
    let frame = CloseFrame { code: CloseCode::from(code), reason: reason.clone().into() };
    ws.close(Some(frame)).ok();
    ws.flush().ok();
    let deadline = Instant::now() + CLOSE_HANDSHAKE_WAIT;
    tcp_ref(ws).set_read_timeout(Some(Duration::from_millis(25))).ok();
    let mut final_close = (code, reason);
    while Instant::now() < deadline && control.state() == WsPhase::Closing {
        match ws.read() {
            Ok(Message::Close(Some(f))) => {
                final_close = (u16::from(f.code), f.reason.to_string());
                break;
            }
            Ok(Message::Close(None)) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => break,
            Err(WsError::Io(ref e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Ok(_) => {}
            Err(_) => break,
        }
    }
    control.apply_event(WsEvent::PeerClosed { code: final_close.0, reason: final_close.1 });
}

/// Returns `Some(wrote_any)` to continue serving, or `None` to exit the worker.
fn drain_outbound(
    ws: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    rx: &Receiver<OutboundCmd>,
    control: &Control,
) -> Option<bool> {
    if control.state() == WsPhase::Closed {
        ws.close(None).ok();
        ws.flush().ok();
        return None;
    }
    let mut wrote = false;
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            OutboundCmd::Text(text) => {
                if let Err(e) = ws.write(Message::Text(text.into())) {
                    control.apply_event(WsEvent::Failed(e.to_string()));
                    return None;
                }
                wrote = true;
            }
            OutboundCmd::Binary(bytes) => {
                if let Err(e) = ws.write(Message::Binary(bytes.into())) {
                    control.apply_event(WsEvent::Failed(e.to_string()));
                    return None;
                }
                wrote = true;
            }
            OutboundCmd::Close { code, reason } => {
                if wrote {
                    ws.flush().ok();
                }
                finish_close_handshake(ws, control, code, reason);
                return None;
            }
            OutboundCmd::Abort => {
                ws.close(None).ok();
                ws.flush().ok();
                return None;
            }
        }
    }
    if wrote && let Err(e) = ws.flush() {
        control.apply_event(WsEvent::Failed(e.to_string()));
        return None;
    }
    if control.state() == WsPhase::Closing {
        let (code, reason) = take_pending_close(control);
        finish_close_handshake(ws, control, code, reason);
        return None;
    }
    Some(wrote)
}

fn is_http_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'!' | b'#'..=b'\'' | b'*' | b'+' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'^'..=b'z' | b'|' | b'~'))
}

fn dial(
    control: &Control,
    url: &str,
    headers: &BTreeMap<String, String>,
    protocols: &[String],
) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let tls = if url.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("wss://")) {
        true
    } else if url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("ws://")) {
        false
    } else {
        return Err("WebSocket URL must start with ws:// or wss://".into());
    };
    let mut req = url.into_client_request().map_err(|e| fail(format_args!("invalid WebSocket URL: {e}")))?;
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if RESERVED_HEADERS.contains(&lower.as_str()) {
            return Err(fail(format_args!("header {k:?} is reserved by the WebSocket handshake")));
        }
        if lower == "sec-websocket-protocol" && !protocols.is_empty() {
            return Err("cannot set both Sec-WebSocket-Protocol header and opts.protocols".into());
        }
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| fail(format_args!("invalid header name {k:?}: {e}")))?;
        let value = HeaderValue::from_str(v).map_err(|e| fail(format_args!("invalid header value for {k:?}: {e}")))?;
        req.headers_mut().insert(name, value);
    }
    if !protocols.is_empty() {
        for proto in protocols {
            if !is_http_token(proto) {
                return Err(fail(format_args!("invalid WebSocket subprotocol token {proto:?}")));
            }
        }
        let joined = protocols.join(", ");
        let value = HeaderValue::from_str(&joined).map_err(|e| fail(format_args!("invalid protocols header: {e}")))?;
        req.headers_mut().insert("Sec-WebSocket-Protocol", value);
    }

    // Derive TCP destination directly from tungstenite's parsed URI to avoid parser differentials.
    let uri = req.uri();
    let host = uri.host().ok_or_else(|| "WebSocket URL is missing a host".to_owned())?;
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let addrs = resolve_host_port(host, port)?;

    let mut last_err = String::from("could not connect");
    let mut connected = None;
    for addr in addrs {
        if control.state() != WsPhase::Connecting {
            return Err("WebSocket closed while connecting".into());
        }
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(tcp) => {
                connected = Some(tcp);
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let tcp = connected.ok_or_else(|| fail(format_args!("WebSocket connect failed: {last_err}")))?;
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
    tcp.set_write_timeout(Some(CONNECT_TIMEOUT)).ok();

    let cfg = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES));
    match tungstenite::client_tls_with_config(req, tcp, Some(cfg), tls.then(net_trust::rustls_client_config).flatten().map(tungstenite::Connector::Rustls)) {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::HandshakeError::Failure(e)) => Err(fail(format_args!("WebSocket handshake failed: {e}"))),
        Err(tungstenite::HandshakeError::Interrupted(_)) => Err("WebSocket handshake interrupted".into()),
    }
}

fn resolve_host_port(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addrs: Vec<SocketAddr> = (bare, port)
        .to_socket_addrs()
        .map_err(|e| fail(format_args!("failed to resolve {host}:{port}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(fail(format_args!("no addresses resolved for {host}:{port}")));
    }
    Ok(addrs)
}

fn tcp_ref(ws: &WebSocket<MaybeTlsStream<TcpStream>>) -> &TcpStream {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}
