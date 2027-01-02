//! Native client MCP WebSocket dialing (TCP/TLS or direct `blood-p2p`) and graceful close helpers.

use std::io::ErrorKind;
use std::time::Duration;

use serde_json::Value;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;

use super::super::CONNECT_TIMEOUT;
use crate::client::polled::McpReactorWebSocket;
use crate::client::{ClientWebSocket, Server, p2p};

pub(super) type RawWebSocket = ClientWebSocket;

pub(super) enum ConnectOutcome {
    Connected(Box<RawWebSocket>),
    Unsupported,
    LocationNotFound,
    Failed,
}

pub(super) fn dial(server: &Server, url: &str) -> ConnectOutcome {
    match p2p::connect_websocket(server, url, None, CONNECT_TIMEOUT, true) {
        Ok(ws) => ConnectOutcome::Connected(Box::new(ws)),
        Err(tungstenite::Error::Http(resp))
            if matches!(resp.status().as_u16(), 404 | 405 | 501) =>
        {
            if resp.status().as_u16() == 404
                && resp
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                    .is_some_and(|v| v["_tag"].as_str() == Some("LocationNotFoundError"))
            {
                ConnectOutcome::LocationNotFound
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
    } else if let Some(p2p) = ws.p2p_ref() {
        p2p.half_close();
    }
}

pub(super) fn close_polled_gracefully(mut ws: McpReactorWebSocket) {
    ws.delete();
    let wb = |r: tungstenite::Result<()>| matches!(r, Err(tungstenite::Error::Io(ref e)) if e.kind() == ErrorKind::WouldBlock);
    let (c, f) = (ws.close(normal_close_frame()), ws.flush());
    if wb(c) || wb(f) {
        drop(rune_core::task::spawn("opencode-mcp-close", move || ws.close_blocking(normal_close_frame())));
    } else {
        ws.half_close_p2p();
    }
}

pub(super) fn send_normal_close(ws: &mut RawWebSocket) {
    ws.set_nonblocking(false).ok();
    ws.set_write_timeout(Some(Duration::from_millis(250))).ok();
    ws.close(normal_close_frame()).ok();
    ws.flush().ok();
    if let Some(p2p) = ws.p2p_ref() {
        p2p.half_close();
    }
}