//! Native client MCP WebSocket dialing, address resolution, and graceful close helpers.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;
use tungstenite::WebSocket;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;

use super::super::CONNECT_TIMEOUT;
use crate::client::Server;
use crate::client::polled::{PolledWebSocket, tcp_ref};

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
    if let Ok(a) = host_port.parse() { return Some(a); }
    host_port.to_socket_addrs().ok()?.next()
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
