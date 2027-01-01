//! HTTP client for the per-server browser tunnel control routes
//! (`POST /api/experimental/browser/tunnel/{token,grant}`).

use std::time::Duration;

use serde_json::Value;

use super::types::{
    BROWSER_TUNNEL_GRANT_PATH, BROWSER_TUNNEL_PATH, BROWSER_TUNNEL_TOKEN_HEADER,
    BROWSER_TUNNEL_TOKEN_HEADER_VALUE, BROWSER_TUNNEL_TOKEN_PATH, RpcCallError,
    STREAM_PROTOCOL_VERSION, TunnelTarget, TunnelTicket, TunnelUpgradeError,
    TunnelUpgradeFailureKind,
};
use crate::client::Server;
#[cfg(not(target_arch = "wasm32"))]
use crate::client::http;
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
pub use errors::classify_error;

use errors::classify_ticket_error;
use inputs::{TunnelGrantInput, TunnelTicketInput};

#[cfg(target_arch = "wasm32")]
const SHORT_TIMEOUT: Duration = Duration::from_secs(30);
const TUNNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_GRANT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RPC_LIMIT: u64 = 256 << 10;
#[cfg(not(target_arch = "wasm32"))]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

impl Server {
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
            Some(TUNNEL_GRANT_TIMEOUT),
            &[],
        ))
        .map_err(RpcCallError::transport)?;
        if ans.status >= 300 {
            return Err(classify_error("tunnel.grant", BROWSER_TUNNEL_GRANT_PATH, ans.status, &ans.body));
        }
        Ok(())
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
        let is_p2p = self.is_p2p();
        let key = AgentKey { is_loopback, is_http, is_p2p, reuse };
        let Some(agent) = abort.acquire_agent(key, || {
            let max_idle = usize::from(reuse);
            if let Some(p2p_cfg) = self.p2p_config() {
                return crate::client::p2p::p2p_agent_with_timeouts(
                    p2p_cfg,
                    max_idle,
                    Some(CONNECT_TIMEOUT),
                    None,
                    None,
                    http::WRITE_IDLE_REUSE,
                );
            }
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
        let url = self.endpoint_url(path);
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
