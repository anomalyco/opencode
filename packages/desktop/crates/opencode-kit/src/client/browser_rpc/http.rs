//! HTTP client for the `experimental.browser` v4 RPC routes
//! (`POST /api/rpc/experimental.browser/:method?location[directory]=...`).
//!
//! Short RPC calls (`state`, `command`, `result`, `tunnel.open`, `tunnel.write`, `tunnel.close`)
//! reuse [`Server`]'s pooled HTTP client. Long-lived held calls (`attach`, `tunnel.read`) run over
//! an abortable TCP connector so detaching or closing a session immediately shuts down the socket
//! on both HTTP and HTTPS without hanging worker threads.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;

use super::types::{
    AttachOutcome, BROWSER_TUNNEL_PATH, BrowserState, Command, LocationRef, Outcome,
    PROTOCOL_VERSION, RPC_ID, RpcCallError, RpcCallErrorKind, STREAM_PROTOCOL_VERSION,
    TUNNEL_CHUNK_BYTES,
    TunnelRead, TunnelTarget, TunnelTicket, TunnelUpgradeError, TunnelUpgradeFailureKind, WireFile,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::client::http;
use crate::client::{Server, encode_component};
#[cfg(not(target_arch = "wasm32"))]
use crate::wire_error::transport;
use crate::wire_error::{WireError, WireKind};

const SHORT_TIMEOUT: Duration = Duration::from_secs(30);
const TUNNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RPC_LIMIT: u64 = 256 << 10;
#[cfg(not(target_arch = "wasm32"))]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Registered(ureq::Agent),
    Aborted,
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Aborted,
}

/// Cancellation handle for one held `attach` or `tunnel.read` HTTP exchange.
#[derive(Clone, Default)]
pub struct AbortHandle {
    inner: Arc<Mutex<AbortState>>,
}

impl AbortHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_aborted(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(*g, AbortState::Aborted)
    }

    /// Cancels the in-flight request immediately via `ureq::Agent::shutdown`, interrupting any
    /// blocked socket I/O on HTTP, HTTPS, or proxied connections.
    pub fn abort(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        let agent = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match std::mem::replace(&mut *g, AbortState::Aborted) {
                AbortState::Registered(agent) => Some(agent),
                AbortState::Armed | AbortState::Aborted => None,
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(a) = agent {
            a.shutdown();
        }
        #[cfg(target_arch = "wasm32")]
        {
            *self.inner.lock().unwrap_or_else(PoisonError::into_inner) = AbortState::Aborted;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn register_agent(&self, agent: &ureq::Agent) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*g, AbortState::Aborted) {
            return false;
        }
        *g = AbortState::Registered(agent.clone());
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn clear_agent(&self) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*g, AbortState::Registered(_)) {
            *g = AbortState::Armed;
        }
    }
}

/// Builds `/api/rpc/experimental.browser/:method?location%5Bdirectory%5D=...`
/// (`packages/protocol/src/groups/location.ts:6-15`: `location` query carries only `directory`).
pub fn rpc_path(method: &str, location: &LocationRef) -> String {
    format!(
        "/api/rpc/{}/{}?location%5Bdirectory%5D={}",
        encode_component(RPC_ID),
        encode_component(method),
        encode_component(&location.directory),
    )
}

#[derive(Serialize)]
struct RpcInput<'a, I: Serialize + ?Sized> {
    input: &'a I,
}

#[derive(Serialize)]
struct EmptyInput {}

#[derive(Serialize)]
struct StateInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    state: &'a BrowserState,
}

#[derive(Serialize)]
struct CommandInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    #[serde(rename = "requestID")]
    request_id: &'a str,
}

#[derive(Serialize)]
struct ResultInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    #[serde(rename = "requestID")]
    request_id: &'a str,
    outcome: &'a Outcome,
}

#[derive(Serialize)]
struct TunnelTicketInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    protocol: u8,
}

#[derive(Serialize)]
struct TunnelGrantInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    target: &'a TunnelTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    ports: Option<&'a [u16]>,
}

#[derive(Serialize)]
struct TunnelOpenInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    target: &'a TunnelTarget,
}

#[derive(Serialize)]
struct TunnelWriteInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    #[serde(rename = "tunnelID")]
    tunnel_id: &'a str,
    data: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<bool>,
}

#[derive(Serialize)]
struct TunnelIdInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    #[serde(rename = "tunnelID")]
    tunnel_id: &'a str,
}

#[derive(Serialize)]
struct AttachInput<'a> {
    #[serde(rename = "sessionID")]
    session_id: &'a str,
    #[serde(rename = "connectionID")]
    connection_id: &'a str,
    version: u32,
}

fn parse_error_envelope(body: &[u8]) -> Option<Value> {
    crate::json::from_slice(body).ok()
}

fn envelope_str<'a>(parsed: &'a Option<Value>, key: &str) -> Option<&'a str> {
    parsed.as_ref().and_then(|v| v.get(key)).and_then(Value::as_str)
}

/// Classifies a non-2xx HTTP RPC response (`packages/server/src/handlers/rpc.ts`,
/// `packages/gui-plugins/src/browser/pane-machine.ts:184-193`).
/// Parses structured `_tag` / `type` before falling back to untagged `404 | 405 | 501`
/// `Unsupported` so domain 404s (`SessionNotFoundError`, `LocationNotFoundError`) are preserved.
pub fn classify_error(method: &str, path: &str, status: u16, body: &[u8]) -> RpcCallError {
    let parsed = parse_error_envelope(body);
    let (tag, err_type) = (envelope_str(&parsed, "_tag"), envelope_str(&parsed, "type"));
    let msg = envelope_str(&parsed, "message").map_or_else(|| format!("HTTP {status}"), str::to_owned);
    if tag == Some("SessionNotFoundError") {
        return RpcCallError::missing(msg);
    }
    if tag == Some("LocationNotFoundError") {
        return RpcCallError::transport(WireError::new("POST", path, WireKind::Status { status, tag: tag.map(str::to_owned), message: Some(msg) }));
    }
    match err_type {
        Some("rpc.unavailable") => return RpcCallError::unavailable(msg),
        Some("rpc.not_found" | "rpc.method_not_found") => return RpcCallError::unsupported(msg),
        Some("rpc.invalid_input") => return RpcCallError::invalid_input(msg),
        Some("unavailable") if msg == "Session not found." => return RpcCallError::missing(msg),
        Some("unavailable") => return RpcCallError::unavailable(msg),
        Some("rpc.internal" | "rpc.invalid_output") => return RpcCallError::internal(msg),
        _ => {}
    }
    if matches!(status, 404 | 405 | 501) {
        return RpcCallError::unsupported(format!("Server returned HTTP {status} for {method}."));
    }
    RpcCallError::transport(WireError::new("POST", path, WireKind::Status { status, tag: tag.map(str::to_owned), message: Some(msg) }))
}

/// Maps an `attach` HTTP error body into [`AttachOutcome`], distinguishing `rpc.unavailable`
/// (browser plugin not registered yet -> `PRE-08` retry) from handler-level `"unavailable"`
/// (missing session -> `Missing`; other -> backoff) and domain 404 `_tag` errors.
pub fn classify_attach_error(status: u16, body: &[u8]) -> AttachOutcome {
    if matches!(status, 401 | 403) {
        return AttachOutcome::Unavailable;
    }
    let parsed = parse_error_envelope(body);
    match (envelope_str(&parsed, "_tag"), envelope_str(&parsed, "type"), envelope_str(&parsed, "message")) {
        (Some("SessionNotFoundError"), _, _) | (_, Some("unavailable"), Some("Session not found.")) => AttachOutcome::Missing,
        (Some("LocationNotFoundError"), _, _) | (_, Some("unavailable"), _) => AttachOutcome::Closed,
        (_, Some("rpc.unavailable"), _) => AttachOutcome::Unavailable,
        (_, Some("rpc.not_found" | "rpc.method_not_found" | "rpc.invalid_input"), _) => AttachOutcome::Unsupported,
        _ if matches!(status, 404 | 405 | 501) => AttachOutcome::Unsupported,
        _ => AttachOutcome::Transport(format!("HTTP {status}")),
    }
}

impl Server {
    fn encode_rpc_input<I: Serialize + ?Sized>(
        method: &str,
        location: &LocationRef,
        input: &I,
    ) -> Result<(String, Vec<u8>), RpcCallError> {
        let path = rpc_path(method, location);
        let payload = serde_json::to_vec(&RpcInput { input })
            .map_err(|e| RpcCallError::invalid_input(e.to_string()))?;
        Ok((path, payload))
    }

    fn decode_rpc_output(method: &str, path: &str, status: u16, body: &[u8]) -> Result<Value, RpcCallError> {
        if status >= 300 {
            return Err(classify_error(method, path, status, body));
        }
        if body.is_empty() {
            return Ok(Value::Null);
        }
        let mut val: Value = crate::json::from_slice(body)
            .map_err(|e| RpcCallError::internal(format!("Invalid JSON from browser.{method}: {e}")))?;
        Ok(val.get_mut("output").map_or(Value::Null, Value::take))
    }

    fn abortable_rpc_post_encoded(
        &self,
        method: &str,
        path: String,
        payload: &[u8],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
    ) -> Result<(String, Vec<u8>), RpcCallError> {
        let (status, body) = self.abortable_post_limited(&path, payload, abort, timeout, ok_limit)?;
        if status >= 300 {
            return Err(classify_error(method, &path, status, &body));
        }
        Ok((path, body))
    }

    #[inline]
    fn abortable_rpc_post<I: Serialize + ?Sized>(
        &self,
        method: &str,
        location: &LocationRef,
        input: &I,
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
    ) -> Result<(String, Vec<u8>), RpcCallError> {
        let (path, payload) = Self::encode_rpc_input(method, location, input)?;
        self.abortable_rpc_post_encoded(method, path, &payload, abort, timeout, ok_limit)
    }

    #[inline]
    fn abortable_rpc_call<I: Serialize + ?Sized>(
        &self,
        method: &str,
        location: &LocationRef,
        input: &I,
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
    ) -> Result<Value, RpcCallError> {
        let (path, body) = self.abortable_rpc_post(method, location, input, abort, timeout, ok_limit)?;
        Self::decode_rpc_output(method, &path, 200, &body)
    }

    fn browser_rpc_call_encoded(
        &self,
        method: &str,
        path: &str,
        payload: &[u8],
        timeout: Option<Duration>,
    ) -> Result<Value, RpcCallError> {
        let ans = self.exchange("POST", path, Some(payload), timeout, &[]).map_err(RpcCallError::transport)?;
        Self::decode_rpc_output(method, path, ans.status, &ans.body)
    }

    /// Posts one short-lived `experimental.browser/:method` call and returns its decoded `output`.
    #[inline]
    fn browser_rpc_call<I: Serialize + ?Sized>(
        &self,
        method: &str,
        location: &LocationRef,
        input: &I,
        timeout: Option<Duration>,
    ) -> Result<Value, RpcCallError> {
        let (path, payload) = Self::encode_rpc_input(method, location, input)?;
        self.browser_rpc_call_encoded(method, &path, &payload, timeout)
    }

    #[inline]
    fn browser_rpc_void<I: Serialize + ?Sized>(
        &self,
        method: &str,
        location: &LocationRef,
        input: &I,
        timeout: Duration,
    ) -> Result<(), RpcCallError> {
        self.browser_rpc_call(method, location, input, Some(timeout)).map(|_| ())
    }

    /// One-shot non-mutating capability probe (`POST /api/rpc/experimental.browser/state` with
    /// `{}`) used on local connect/Home when no session is open to distinguish older servers
    /// (`v2.2.6`/`v2.3.0` -> `404`/`405`/`501`) and plugin-disabled servers (`rpc.unavailable`)
    /// from modern servers (`rpc.invalid_input` or `2xx`) without touching any session.
    /// Returns `Some(true)` if `experimental.browser` is supported, `Some(false)` if proven
    /// `Unsupported` or `Unavailable` (legacy `rune_mcp` allowed), or `None` on transient error.
    pub fn browser_rpc_probe(&self, location: &LocationRef) -> Option<bool> {
        match self.browser_rpc_call("state", location, &EmptyInput {}, Some(Duration::from_secs(5))) {
            Ok(_) => Some(true),
            Err(err) => match err.kind() {
                RpcCallErrorKind::InvalidInput(_) | RpcCallErrorKind::Missing(_) => Some(true),
                RpcCallErrorKind::Unsupported(_) | RpcCallErrorKind::Unavailable(_) => Some(false),
                RpcCallErrorKind::Transport(_)
                | RpcCallErrorKind::Internal(_)
                | RpcCallErrorKind::Aborted => None,
            },
        }
    }

    /// Publishes the session's current browser tab inventory (`experimental.browser/state`).
    pub fn browser_rpc_state(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        state: &BrowserState,
    ) -> Result<(), RpcCallError> {
        let input = StateInput { session_id, connection_id, state };
        self.browser_rpc_void("state", location, &input, SHORT_TIMEOUT)
    }

    /// Fetches a dispatched browser command (`experimental.browser/command`), bounded to 10 MiB
    /// (5 MiB base64 files + JSON overhead) and abortable via `abort` so cancelled commands
    /// immediately stop waiting on HTTP I/O.
    pub fn browser_rpc_command_abortable(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        request_id: &str,
        abort: &AbortHandle,
    ) -> Result<Command, RpcCallError> {
        let input = CommandInput { session_id, connection_id, request_id };
        let out = self.abortable_rpc_call("command", location, &input, abort, Some(SHORT_TIMEOUT), 10 << 20)?;
        let cmd: Command = serde_json::from_value(out)
            .map_err(|e| RpcCallError::invalid_input(format!("Could not decode browser command: {e}")))?;
        WireFile::validate_batch(&cmd.files).map_err(RpcCallError::invalid_input)?;
        Ok(cmd)
    }

    /// Reports one command's outcome (`experimental.browser/result`).
    pub fn browser_rpc_result(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        request_id: &str,
        outcome: &Outcome,
    ) -> Result<(), RpcCallError> {
        let input = ResultInput { session_id, connection_id, request_id, outcome };
        self.browser_rpc_void("result", location, &input, SHORT_TIMEOUT)
    }

    /// Requests a short-lived single-use upgrade ticket for the binary WebSocket tunnel
    /// (`experimental.browser/tunnel.ticket`, `packages/gui-plugins/src/browser/network.ts:125-130`).
    /// Strictly validates `protocol == 1` and `path == "/api/experimental/browser/tunnel"`.
    pub fn browser_rpc_tunnel_ticket(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        protocol: u8,
        abort: &AbortHandle,
    ) -> Result<TunnelTicket, TunnelUpgradeError> {
        let proto_err = |msg: String| TunnelUpgradeError::new(TunnelUpgradeFailureKind::Protocol, msg);
        let input = TunnelTicketInput { session_id, connection_id, protocol };
        let (path, payload) = Self::encode_rpc_input("tunnel.ticket", location, &input).map_err(|e| match e.into_kind() {
            RpcCallErrorKind::InvalidInput(m) => TunnelUpgradeError::new(TunnelUpgradeFailureKind::Ticket, m),
            other => TunnelUpgradeError::new(TunnelUpgradeFailureKind::Ticket, other.to_string()),
        })?;
        let (status, body) = self
            .abortable_post_limited(&path, &payload, abort, Some(TUNNEL_OPEN_TIMEOUT), DEFAULT_RPC_LIMIT)
            .map_err(|e| classify_ticket_error(&e.to_string(), None))?;
        if status >= 300 {
            let err = classify_error("tunnel.ticket", &path, status, &body);
            return Err(classify_ticket_error(&err.to_string(), Some(status)));
        }
        let val: Value = crate::json::from_slice(&body)
            .map_err(|e| proto_err(format!("Invalid JSON from tunnel.ticket: {e}")))?;
        let out = val.get("output").unwrap_or(&Value::Null);
        let ticket = out
            .get("ticket")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| proto_err("tunnel.ticket did not return a ticket.".into()))?
            .to_owned();
        let expires_in = out.get("expiresIn").and_then(Value::as_u64).unwrap_or(0);
        let proto = out
            .get("protocol")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(0);
        if proto != STREAM_PROTOCOL_VERSION {
            return Err(proto_err(format!("Unsupported browser stream tunnel protocol: {proto}.")));
        }
        let reply_path = out.get("path").and_then(Value::as_str).unwrap_or("").to_owned();
        if reply_path != BROWSER_TUNNEL_PATH {
            let clipped: String = reply_path.chars().take(128).collect();
            return Err(proto_err(format!("Refused unexpected browser tunnel upgrade path: {clipped}")));
        }
        Ok(TunnelTicket { ticket, expires_in, protocol: proto, path: reply_path })
    }

    /// Explicitly grants a private preview target for this attachment via trusted desktop RPC
    /// (`experimental.browser/tunnel.grant`, `packages/gui-plugins/src/browser/network.ts:195-217`).
    pub fn browser_rpc_tunnel_grant(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        target: &TunnelTarget,
        extra_ports: &[u16],
    ) -> Result<(), RpcCallError> {
        let input = TunnelGrantInput {
            session_id,
            connection_id,
            target,
            ports: (!extra_ports.is_empty()).then_some(extra_ports),
        };
        self.browser_rpc_void("tunnel.grant", location, &input, TUNNEL_CLOSE_TIMEOUT)
    }

    /// Opens an outbound TCP tunnel on the connected server (`experimental.browser/tunnel.open`).
    /// Abortable via `abort` so proxy shutdown immediately cancels pending connects.
    pub fn browser_rpc_tunnel_open(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        target: &TunnelTarget,
        abort: &AbortHandle,
    ) -> Result<String, RpcCallError> {
        let input = TunnelOpenInput { session_id, connection_id, target };
        let out = self.abortable_rpc_call("tunnel.open", location, &input, abort, Some(TUNNEL_OPEN_TIMEOUT), DEFAULT_RPC_LIMIT)?;
        out.as_str().map(str::to_owned).ok_or_else(|| RpcCallError::internal("tunnel.open did not return a tunnel ID"))
    }

    /// Writes up to 64 KiB to a server tunnel (`experimental.browser/tunnel.write`), abortable
    /// via `abort` so proxy shutdown cancels in-flight writes immediately instead of lingering up
    /// to 30 s.
    #[allow(clippy::too_many_arguments)]
    pub fn browser_rpc_tunnel_write_abortable(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        tunnel_id: &str,
        data: &[u8],
        end: bool,
        abort: &AbortHandle,
    ) -> Result<(), RpcCallError> {
        if data.len() > TUNNEL_CHUNK_BYTES {
            return Err(RpcCallError::invalid_input("Tunnel chunk exceeds 64 KiB."));
        }
        let input = TunnelWriteInput {
            session_id,
            connection_id,
            tunnel_id,
            data: base64::engine::general_purpose::STANDARD.encode(data),
            end: end.then_some(true),
        };
        self.abortable_rpc_post("tunnel.write", location, &input, abort, Some(SHORT_TIMEOUT), 64 << 10).map(|_| ())
    }

    /// Closes a server tunnel (`experimental.browser/tunnel.close`, 5 s timeout).
    pub fn browser_rpc_tunnel_close(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        tunnel_id: &str,
    ) -> Result<(), RpcCallError> {
        let input = TunnelIdInput { session_id, connection_id, tunnel_id };
        self.browser_rpc_void("tunnel.close", location, &input, TUNNEL_CLOSE_TIMEOUT)
    }

    /// Reads the next chunk from a server tunnel (`experimental.browser/tunnel.read`).
    /// Blocks until bytes arrive, EOF, or `abort` is triggered.
    pub fn browser_rpc_tunnel_read(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        tunnel_id: &str,
        abort: &AbortHandle,
    ) -> Result<TunnelRead, RpcCallError> {
        let input = TunnelIdInput { session_id, connection_id, tunnel_id };
        let out = self.abortable_rpc_call("tunnel.read", location, &input, abort, None, DEFAULT_RPC_LIMIT)?;
        let data_b64 = out.get("data").and_then(Value::as_str).unwrap_or("");
        let eof = out.get("eof").and_then(Value::as_bool).unwrap_or(false);
        let data = base64::engine::general_purpose::STANDARD
            .decode(data_b64)
            .map_err(|e| RpcCallError::internal(format!("Invalid tunnel.read base64: {e}")))?;
        Ok(TunnelRead { data, eof })
    }

    /// Holds one `POST /api/rpc/experimental.browser/attach` connection open until the server
    /// answers (`"closed"` / `"replaced"`), returns an error, drops the connection, or `abort` fires.
    pub fn browser_rpc_attach(
        &self,
        location: &LocationRef,
        session_id: &str,
        connection_id: &str,
        abort: &AbortHandle,
    ) -> AttachOutcome {
        let input = AttachInput { session_id, connection_id, version: PROTOCOL_VERSION };
        let Ok((path, payload)) = Self::encode_rpc_input("attach", location, &input) else {
            return AttachOutcome::Closed;
        };
        match self.abortable_post_limited(&path, &payload, abort, None, DEFAULT_RPC_LIMIT) {
            Ok((status, body)) if status < 300 => {
                let output = crate::json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|v| v.get("output").and_then(Value::as_str).map(str::to_owned));
                match output.as_deref() {
                    Some("replaced") => AttachOutcome::Replaced,
                    _ => AttachOutcome::Closed,
                }
            }
            Ok((status, body)) => classify_attach_error(status, &body),
            Err(err) => match err.into_kind() {
                RpcCallErrorKind::Aborted => AttachOutcome::Closed,
                RpcCallErrorKind::Transport(e) => AttachOutcome::Transport(e.to_string()),
                other => AttachOutcome::Transport(other.to_string()),
            },
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn abortable_post_limited(
        &self,
        path: &str,
        payload: &[u8],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
    ) -> Result<(u16, Vec<u8>), RpcCallError> {
        use std::io::Read as _;
        if abort.is_aborted() {
            return Err(RpcCallError::aborted());
        }
        let is_loopback = http::loopback(&self.base);
        let mut config_builder = net_trust::agent_config_for(&self.base)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_idle_connections(0)
            .timeout_connect(Some(CONNECT_TIMEOUT));
        if !is_loopback {
            config_builder = config_builder.timeout_resolve(Some(CONNECT_TIMEOUT));
        }
        if let Some(t) = timeout {
            config_builder = config_builder.timeout_global(Some(t));
        }
        let config = if is_loopback {
            config_builder.proxy(None).build()
        } else {
            config_builder.build()
        };
        let agent: ureq::Agent = net_trust::build_agent(config);
        if !abort.register_agent(&agent) {
            agent.shutdown();
            return Err(RpcCallError::aborted());
        }
        let url = format!("{}{path}", self.base);
        let mut req = agent.post(url).header("Content-Type", "application/json");
        if let Some(auth) = &self.auth {
            req = req.header("Authorization", auth);
        }
        let outcome = (|| {
            let mut resp = match req.send(payload) {
                Ok(r) => r,
                Err(e) => {
                    if abort.is_aborted() {
                        return Err(RpcCallError::aborted());
                    }
                    return Err(RpcCallError::transport(WireError::new("POST", path, transport(e))));
                }
            };
            let status = resp.status().as_u16();
            let mut body = Vec::new();
            let limit = if status >= 300 { 64 << 10 } else { ok_limit };
            if let Err(e) = resp.body_mut().as_reader().take(limit + 1).read_to_end(&mut body) {
                if abort.is_aborted() {
                    return Err(RpcCallError::aborted());
                }
                return Err(RpcCallError::transport(WireError::new("POST", path, WireKind::Dropped(e.to_string()))));
            }
            if abort.is_aborted() {
                return Err(RpcCallError::aborted());
            }
            if body.len() as u64 > limit {
                return Err(RpcCallError::invalid_input(format!("Response from {path} exceeded {limit} byte cap.")));
            }
            Ok((status, body))
        })();
        abort.clear_agent();
        outcome
    }

    #[cfg(target_arch = "wasm32")]
    fn abortable_post_limited(
        &self,
        path: &str,
        payload: &[u8],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
    ) -> Result<(u16, Vec<u8>), RpcCallError> {
        if abort.is_aborted() {
            return Err(RpcCallError::aborted());
        }
        let ans = self
            .exchange("POST", path, Some(payload), timeout.or(Some(SHORT_TIMEOUT)), &[])
            .map_err(RpcCallError::transport)?;
        if abort.is_aborted() {
            return Err(RpcCallError::aborted());
        }
        if ans.status < 300 && ans.body.len() as u64 > ok_limit {
            return Err(RpcCallError::invalid_input(format!("Response from {path} exceeded {ok_limit} byte cap.")));
        }
        Ok((ans.status, ans.body))
    }
}

fn classify_ticket_error(message: &str, status: Option<u16>) -> TunnelUpgradeError {
    let mk = |kind, msg| match status {
        Some(s) => TunnelUpgradeError::with_status(kind, msg, s),
        None => TunnelUpgradeError::new(kind, msg),
    };
    let lower = message.to_ascii_lowercase();
    let has_any = |pats: &[&str]| pats.iter().any(|p| lower.contains(p));
    if matches!(status, Some(401 | 403)) || has_any(&["401", "403", "unauthor", "forbid"]) {
        return mk(TunnelUpgradeFailureKind::Auth, format!("Browser stream ticket request failed authentication: {message}"));
    }
    if matches!(status, Some(404 | 405 | 501)) || has_any(&["rpc.not_found", "sessionnotfound", "session not found", "stream tunnel is disabled"]) {
        return mk(TunnelUpgradeFailureKind::Protocol, format!("Browser stream ticket is not supported for this attachment: {message}"));
    }
    if !has_any(&["connection reset", "unexpected eof", "broken pipe", "timed out"])
        && has_any(&["cert", "self-signed", "self_signed", "unable to verify", "unknown issuer", "hostname mismatch"])
    {
        return TunnelUpgradeError::new(TunnelUpgradeFailureKind::Tls, format!("Browser stream ticket request failed TLS verification: {message}"));
    }
    mk(TunnelUpgradeFailureKind::Ticket, format!("Could not obtain browser stream upgrade ticket: {message}"))
}

impl std::fmt::Debug for AbortHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortHandle").finish_non_exhaustive()
    }
}
