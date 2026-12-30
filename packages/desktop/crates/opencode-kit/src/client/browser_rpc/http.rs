//! HTTP client for the `experimental.browser` v4 RPC routes
//! (`POST /api/rpc/experimental.browser/:method?location[directory]=...`).
//!
//! Short RPC calls (`state`, `command`, `result`, `tunnel.open`, `tunnel.write`, `tunnel.close`)
//! reuse [`Server`]'s pooled HTTP client. Long-lived held calls (`attach`, `tunnel.read`) run over
//! an abortable TCP connector so detaching or closing a session immediately shuts down the socket
//! on both HTTP and HTTPS without hanging worker threads.

use std::borrow::Cow;
use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;

use super::types::{
    AttachOutcome, BROWSER_TUNNEL_GRANT_PATH, BROWSER_TUNNEL_PATH, BROWSER_TUNNEL_TOKEN_HEADER,
    BROWSER_TUNNEL_TOKEN_HEADER_VALUE, BROWSER_TUNNEL_TOKEN_PATH, BrowserState, Command,
    LocationRef, Outcome,
    PROTOCOL_VERSION, RPC_ID, RpcCallError, RpcCallErrorKind, STREAM_PROTOCOL_VERSION,
    TUNNEL_CHUNK_BYTES,
    TunnelRead, TunnelTarget, TunnelTicket, TunnelUpgradeError, TunnelUpgradeFailureKind, WireFile,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::client::http;
use crate::client::{Server, base64_into, encode_component};
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientStr, strict_map,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::wire_error::{WireError, WireKind, transport};

mod abort;
mod errors;
mod inputs;

#[cfg(not(target_arch = "wasm32"))]
use abort::AgentKey;
pub use abort::AbortHandle;
#[cfg(not(target_arch = "wasm32"))]
pub(super) use abort::AbortWaitLease;
pub use errors::{classify_attach_error, classify_error};

use errors::classify_ticket_error;
use inputs::{
    AttachInput, CommandInput, EmptyInput, ResultInput, RpcInput, StateInput, TunnelGrantInput,
    TunnelIdInput, TunnelOpenInput, TunnelTicketInput,
};

const SHORT_TIMEOUT: Duration = Duration::from_secs(30);
const TUNNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RPC_LIMIT: u64 = 256 << 10;
#[cfg(not(target_arch = "wasm32"))]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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

#[derive(Default)]
struct TunnelReadFields<'a> {
    data: Option<Cow<'a, str>>,
    eof: bool,
}

strict_map!('de, TunnelReadFields<'de>, TunnelReadFields::default(), |map| {
    let mut out = TunnelReadFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "data" => out.data = map.next_value::<StrictLenientStr<'de>>()?.0,
            "eof" => out.eof = map.next_value::<StrictLenientBool>()?.0.unwrap_or(false),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

struct TunnelReadEnvelope<'a>(TunnelReadFields<'a>);

strict_map!('de, TunnelReadEnvelope<'de>, TunnelReadEnvelope(TunnelReadFields::default()), |map| {
    let mut out = TunnelReadFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "output" {
            out = map.next_value::<TunnelReadFields<'de>>()?;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(TunnelReadEnvelope(out))
});

/// Serializes one `tunnel.write` RPC envelope into a single pre-sized buffer, writing standard
/// base64 directly without an intermediate `String` or `serde_json::to_vec` growth reallocations.
fn encode_tunnel_write_payload(
    session_id: &str,
    connection_id: &str,
    tunnel_id: &str,
    data: &[u8],
    end: bool,
) -> Result<Vec<u8>, RpcCallError> {
    let fixed = if end { 79usize } else { 68usize };
    let cap = fixed
        .saturating_add(session_id.len())
        .saturating_add(connection_id.len())
        .saturating_add(tunnel_id.len())
        .saturating_add(data.len().div_ceil(3).saturating_mul(4));
    let mut out = Vec::with_capacity(cap);
    let map_err = |e: serde_json::Error| RpcCallError::invalid_input(e.to_string());
    out.extend_from_slice(b"{\"input\":{\"sessionID\":");
    crate::json::to_writer_dyn(&mut out, session_id).map_err(map_err)?;
    out.extend_from_slice(b",\"connectionID\":");
    crate::json::to_writer_dyn(&mut out, connection_id).map_err(map_err)?;
    out.extend_from_slice(b",\"tunnelID\":");
    crate::json::to_writer_dyn(&mut out, tunnel_id).map_err(map_err)?;
    out.extend_from_slice(b",\"data\":\"");
    // Standard base64 (`A-Za-z0-9+/=`) never contains characters that require JSON escaping.
    base64_into(data, &mut out);
    let tail: &[u8] = if end { b"\",\"end\":true}}" } else { b"\"}}" };
    out.extend_from_slice(tail);
    Ok(out)
}

fn decode_tunnel_read_payload(data_b64: &str, eof: bool) -> Result<TunnelRead, RpcCallError> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|e| RpcCallError::internal(format!("Invalid tunnel.read base64: {e}")))?;
    Ok(TunnelRead { data, eof })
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

    #[allow(clippy::too_many_arguments)]
    fn abortable_rpc_post_encoded(
        &self,
        method: &str,
        path: String,
        payload: &[u8],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
        reuse: bool,
    ) -> Result<(String, Vec<u8>), RpcCallError> {
        let (status, body) = self.abortable_post_limited(&path, payload, abort, timeout, ok_limit, reuse)?;
        if status >= 300 {
            return Err(classify_error(method, &path, status, &body));
        }
        Ok((path, body))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn abortable_rpc_post<I: Serialize + ?Sized>(
        &self,
        method: &str,
        location: &LocationRef,
        input: &I,
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
        reuse: bool,
    ) -> Result<(String, Vec<u8>), RpcCallError> {
        let (path, payload) = Self::encode_rpc_input(method, location, input)?;
        self.abortable_rpc_post_encoded(method, path, &payload, abort, timeout, ok_limit, reuse)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn abortable_rpc_call<I: Serialize + ?Sized>(
        &self,
        method: &str,
        location: &LocationRef,
        input: &I,
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
        reuse: bool,
    ) -> Result<Value, RpcCallError> {
        let (path, body) = self.abortable_rpc_post(method, location, input, abort, timeout, ok_limit, reuse)?;
        Self::decode_rpc_output(method, &path, 200, &body)
    }

    fn browser_rpc_call_encoded(
        &self,
        method: &str,
        path: &str,
        payload: &[u8],
        timeout: Option<Duration>,
    ) -> Result<Value, RpcCallError> {
        let ans = crate::async_task::block_on_fast(self.exchange("POST", path, Some(payload), timeout, &[])).map_err(RpcCallError::transport)?;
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
        let out = self.abortable_rpc_call("command", location, &input, abort, Some(SHORT_TIMEOUT), 10 << 20, false)?;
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

    /// Requests a short-lived single-use upgrade ticket for the per-server binary WebSocket tunnel
    /// (`POST /api/experimental/browser/tunnel/token`).
    /// Strictly validates `protocol == 1` and `path == "/api/experimental/browser/tunnel"`.
    pub fn browser_rpc_tunnel_ticket(
        &self,
        connection_id: &str,
        protocol: u8,
        abort: &AbortHandle,
    ) -> Result<TunnelTicket, TunnelUpgradeError> {
        let proto_err = |msg: String| TunnelUpgradeError::new(TunnelUpgradeFailureKind::Protocol, msg);
        let input = TunnelTicketInput { connection_id, protocol };
        let payload = serde_json::to_vec(&input)
            .map_err(|e| TunnelUpgradeError::new(TunnelUpgradeFailureKind::Ticket, e.to_string()))?;
        let headers = [(BROWSER_TUNNEL_TOKEN_HEADER, BROWSER_TUNNEL_TOKEN_HEADER_VALUE)];
        let (status, body) = self
            .abortable_post_with_headers(
                BROWSER_TUNNEL_TOKEN_PATH,
                &payload,
                &headers,
                abort,
                Some(TUNNEL_OPEN_TIMEOUT),
                DEFAULT_RPC_LIMIT,
                false,
            )
            .map_err(|e| classify_ticket_error(&e.to_string(), None))?;
        if status >= 300 {
            let err = classify_error("tunnel.token", BROWSER_TUNNEL_TOKEN_PATH, status, &body);
            return Err(classify_ticket_error(&err.to_string(), Some(status)));
        }
        let out: Value = crate::json::from_slice(&body)
            .map_err(|e| proto_err(format!("Invalid JSON from tunnel/token: {e}")))?;
        let ticket = out
            .get("ticket")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| proto_err("tunnel/token did not return a ticket.".into()))?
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

    /// Explicitly grants a private or loopback preview target on a per-server tunnel connection
    /// (`POST /api/experimental/browser/tunnel/grant`, `204 No Content`).
    pub fn browser_rpc_tunnel_grant(
        &self,
        connection_id: &str,
        target: &TunnelTarget,
        extra_ports: &[u16],
    ) -> Result<(), RpcCallError> {
        let input = TunnelGrantInput {
            connection_id,
            target,
            ports: (!extra_ports.is_empty()).then_some(extra_ports),
        };
        let payload = serde_json::to_vec(&input)
            .map_err(|e| RpcCallError::invalid_input(e.to_string()))?;
        let ans = crate::async_task::block_on_fast(self.exchange(
            "POST",
            BROWSER_TUNNEL_GRANT_PATH,
            Some(&payload),
            Some(TUNNEL_CLOSE_TIMEOUT),
            &[],
        ))
        .map_err(RpcCallError::transport)?;
        if ans.status >= 300 {
            return Err(classify_error("tunnel.grant", BROWSER_TUNNEL_GRANT_PATH, ans.status, &ans.body));
        }
        Ok(())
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
        let out = self.abortable_rpc_call("tunnel.open", location, &input, abort, Some(TUNNEL_OPEN_TIMEOUT), DEFAULT_RPC_LIMIT, true)?;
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
        let path = rpc_path("tunnel.write", location);
        let payload = encode_tunnel_write_payload(session_id, connection_id, tunnel_id, data, end)?;
        self.abortable_rpc_post_encoded("tunnel.write", path, &payload, abort, Some(SHORT_TIMEOUT), 64 << 10, true)
            .map(|_| ())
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
        let (path, body) = self.abortable_rpc_post("tunnel.read", location, &input, abort, None, DEFAULT_RPC_LIMIT, true)?;
        if body.is_empty() {
            return Ok(TunnelRead { data: Vec::new(), eof: false });
        }
        // Borrow unescaped `"data"` straight from `body` instead of materializing a `Value` DOM.
        // Fall through on `\` (escapes / lone surrogates), `$` (`serde_json`'s `raw_value`
        // sentinel), or invalid UTF-8 (preserves `crate::json::from_slice`'s error diagnostics).
        if memchr::memchr2(b'\\', b'$', &body).is_none()
            && let Ok(text) = std::str::from_utf8(&body)
        {
            let env: TunnelReadEnvelope<'_> = serde_json::from_str(text)
                .map_err(|e| RpcCallError::internal(format!("Invalid JSON from browser.tunnel.read: {e}")))?;
            return decode_tunnel_read_payload(env.0.data.as_deref().unwrap_or(""), env.0.eof);
        }
        let out = Self::decode_rpc_output("tunnel.read", &path, 200, &body)?;
        decode_tunnel_read_payload(
            out.get("data").and_then(Value::as_str).unwrap_or(""),
            out.get("eof").and_then(Value::as_bool).unwrap_or(false),
        )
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
        match self.abortable_post_limited(&path, &payload, abort, None, DEFAULT_RPC_LIMIT, false) {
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

    #[inline]
    fn abortable_post_limited(
        &self,
        path: &str,
        payload: &[u8],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
        reuse: bool,
    ) -> Result<(u16, Vec<u8>), RpcCallError> {
        self.abortable_post_with_headers(path, payload, &[], abort, timeout, ok_limit, reuse)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    fn abortable_post_with_headers(
        &self,
        path: &str,
        payload: &[u8],
        extra_headers: &[(&str, &str)],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
        reuse: bool,
    ) -> Result<(u16, Vec<u8>), RpcCallError> {
        use std::io::Read as _;
        let is_loopback = http::loopback(&self.base);
        let is_http = self.base.as_bytes().get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"));
        let key = AgentKey { is_loopback, is_http, reuse };
        let Some(agent) = abort.acquire_agent(key, || {
            let max_idle = usize::from(reuse);
            let mut config_builder = net_trust::agent_config_for(&self.base)
                .http_status_as_error(false)
                .max_redirects(0)
                .max_idle_connections(max_idle)
                .max_idle_connections_per_host(max_idle)
                .max_idle_age(http::WRITE_IDLE_REUSE)
                .timeout_connect(Some(CONNECT_TIMEOUT));
            if !is_loopback {
                config_builder = config_builder.timeout_resolve(Some(CONNECT_TIMEOUT));
            }
            let config = if is_loopback {
                config_builder.proxy(None).build()
            } else {
                config_builder.build()
            };
            net_trust::build_agent(config)
        }) else {
            return Err(RpcCallError::aborted());
        };
        let url = format!("{}{path}", self.base);
        let mut req = agent.post(url).header("Content-Type", "application/json");
        for &(name, value) in extra_headers {
            req = req.header(name, value);
        }
        if let Some(auth) = &self.auth {
            req = req.header("Authorization", auth);
        }
        if let Some(t) = timeout {
            req = req.config().timeout_global(Some(t)).build();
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
            let limit = if status >= 300 { 64 << 10 } else { ok_limit };
            let reserve = if resp.headers().get("content-encoding").is_some() {
                0
            } else {
                resp.headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .map_or(0, |n| usize::try_from(n.min(limit).min(DEFAULT_RPC_LIMIT)).unwrap_or(0))
            };
            let mut body = Vec::with_capacity(reserve);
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
        if !reuse {
            abort.clear_agent();
        }
        outcome
    }

    #[cfg(target_arch = "wasm32")]
    #[allow(clippy::too_many_arguments)]
    fn abortable_post_with_headers(
        &self,
        path: &str,
        payload: &[u8],
        extra_headers: &[(&str, &str)],
        abort: &AbortHandle,
        timeout: Option<Duration>,
        ok_limit: u64,
        _reuse: bool,
    ) -> Result<(u16, Vec<u8>), RpcCallError> {
        if abort.is_aborted() {
            return Err(RpcCallError::aborted());
        }
        let ans = self
            .exchange("POST", path, Some(payload), timeout.or(Some(SHORT_TIMEOUT)), extra_headers)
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
