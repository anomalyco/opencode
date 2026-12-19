//! Native client MCP WebSocket dialing, address resolution, and graceful close helpers.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::time::Duration;

use rune_core::time::Instant;
use serde_json::Value;
use tungstenite::WebSocket;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;

use super::super::CONNECT_TIMEOUT;
use crate::client::polled::{PolledWebSocket, tcp_ref};
use crate::client::Server;

pub(super) type RawWebSocket = WebSocket<MaybeTlsStream<TcpStream>>;

pub(super) enum ConnectOutcome {
    Connected(Box<RawWebSocket>),
    Unsupported,
    Failed,
}

pub(super) fn dial(server: &Server, url: &str) -> ConnectOutcome {
    let Ok(mut req) = url.into_client_request() else { return ConnectOutcome::Failed };
    if let Some(auth) = &server.auth
        && let Ok(val) = HeaderValue::from_str(auth)
    {
        req.headers_mut().insert("Authorization", val);
    }
    // A `wss://` server's certificate is checked as the operating system checks it (`net_trust`);
    // a `ws://` one (the local server) builds no TLS configuration.
    let tls = url.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("wss:"));
    let Some(host) = req.uri().host().map(str::to_owned) else { return ConnectOutcome::Failed };
    let port = req.uri().port_u16().unwrap_or(if tls { 443 } else { 80 });
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    // Through the proxy Settings › Network names, so a remote MCP server is neither reached around
    // it nor looked up here (`crates/net-trust/src/proxy/socket.rs`).
    let Ok(tcp) = net_trust::proxy::dial(url, &host, port, CONNECT_TIMEOUT) else {
        return ConnectOutcome::Failed;
    };
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return ConnectOutcome::Failed;
    }
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(rem)).ok();
    tcp.set_write_timeout(Some(rem)).ok();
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

fn normal_close_frame() -> Option<CloseFrame> {
    Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })
}

fn try_nonblocking_close(ws: &mut RawWebSocket) -> bool {
    let wb = |r: tungstenite::Result<()>| matches!(r, Err(tungstenite::Error::Io(ref e)) if e.kind() == ErrorKind::WouldBlock);
    let (c, f) = (ws.close(normal_close_frame()), ws.flush());
    wb(c) || wb(f)
}

pub(super) fn close_raw_gracefully(mut ws: RawWebSocket) {
    if try_nonblocking_close(&mut ws) {
        drop(rune_core::task::spawn("opencode-mcp-close", move || send_normal_close(&mut ws)));
    }
}

pub(super) fn close_polled_gracefully(mut ws: PolledWebSocket) {
    if try_nonblocking_close(ws.deregister_mut()) {
        drop(rune_core::task::spawn("opencode-mcp-close", move || send_normal_close(ws.deregister_mut())));
    }
}

pub(super) fn send_normal_close(ws: &mut RawWebSocket) {
    let tcp = tcp_ref(ws);
    tcp.set_nonblocking(false).ok();
    tcp.set_write_timeout(Some(Duration::from_millis(250))).ok();
    ws.close(normal_close_frame()).ok();
    ws.flush().ok();
}
