//! Per-remote-server loopback [`TunnelProxy`] lifecycle synced to `BrowserHost::set_partition_proxy`
//! (WS-1 `#288`/`#292` `ContextKind::RemoteServer` contract + `review-rd-engine.md` point 4 +
//! `opencode#66217` multiplexed binary WebSocket stream transport & `tunnel.grant`).
//!
//! Invariants:
//! - Every remote tunnel binds strictly to IP literal `127.0.0.1` (never a hostname) with fresh
//!   384-bit OS-CSPRNG Basic credentials (`realm = "OpenCode Browser Proxy"`).
//! - When `attached` advertises `tunnel.ws.v1` (and `OPENCODE_BROWSER_TUNNEL_TRANSPORT != legacy`),
//!   `TunnelProxy::activate` prewarms one authenticated binary WebSocket [`ClientMux`] and signals
//!   `WorkerMsg::StreamActivated` / `WorkerMsg::StreamEnded` so the WS owns attachment liveness.
//! - On rotation, the new proxy binds while the prior listener is still open (so the OS cannot
//!   recycle the port), updates `BrowserHost::set_partition_proxy(server_id, Some(new_cfg))`
//!   atomically, and only then closes the prior proxy.
//! - During transient reconnect (`Connecting`/`Backoff` after a prior `Attached` state), the old
//!   proxy is suspended (`503 Service Unavailable`, zero egress) instead of sending
//!   `SetPartitionProxy(None)`. On permanent detach/close/block/unsupported/unavailable,
//!   `BrowserHost::set_partition_proxy(server_id, None)` and `proxy.close()` run immediately.

use std::collections::{BTreeMap, BTreeSet};

use browser_pane::RemoteProxyConfig;
use opencode_kit::browser_rpc::{AttachState, LocationRef, PROXY_REALM, TunnelProxy, TunnelTarget};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;

use super::{BROWSER_RPC, WorkerMsg};
use crate::App;

pub(super) struct ActiveTunnel {
    pub session_id: String,
    pub connection_id: String,
    pub proxy: TunnelProxy,
    pub suspended: bool,
}

#[derive(Default)]
pub(super) struct RemoteTunnelManager {
    tunnels: BTreeMap<ServerKey, ActiveTunnel>,
}

impl RemoteTunnelManager {
    pub(super) fn has_server(&self, key: &ServerKey) -> bool {
        self.tunnels.contains_key(key)
    }

    /// True when `(key, sid, conn_id)` owns `key`'s active or suspended/reconnecting tunnel.
    pub(super) fn owns_session(&self, key: &ServerKey, sid: &str, conn_id: Option<&str>) -> bool {
        self.tunnels.get(key).is_some_and(|t| {
            t.session_id == sid || conn_id.is_some_and(|c| t.connection_id == c)
        })
    }
}

struct DesiredTunnel {
    server: Server,
    location: LocationRef,
    session_id: String,
    attempt: u64,
    connection_id: String,
    capabilities: Vec<String>,
}

/// Sends `experimental.browser/tunnel.grant` on the active remote [`TunnelProxy`] for a trusted
/// desktop navigation URL (`packages/gui-plugins/src/browser/pane.ts:609-644`, opencode#66217).
/// No-op for local servers, non-HTTP(S) URLs, or legacy servers that did not advertise `tunnel.ws.v1`.
pub fn grant_remote_navigation(app: &App, sid: Option<&str>, url: &str) {
    let server_key = app.browser_server_for_session(sid);
    if server_key.is_sidecar() && app.session_server_is_local(sid) {
        return;
    }
    let Some(target) = parse_http_url_target(url) else { return };
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    if let Some(active) = st.tunnels.tunnels.get(&server_key) {
        active.proxy.grant_private_target(target, Vec::new());
    }
}

fn parse_http_url_target(raw: &str) -> Option<TunnelTarget> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        443u16
    } else if scheme.eq_ignore_ascii_case("http") {
        80u16
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let (host, port) = if let Some(after) = host_port.strip_prefix('[') {
        let (h, tail) = after.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok()?,
            None if tail.is_empty() => default_port,
            None => return None,
        };
        (h, port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        (h, p.parse::<u16>().ok()?)
    } else {
        (host_port, default_port)
    };
    TunnelTarget::parse(host, port)
}

/// Immediately suspends any active remote [`TunnelProxy`] for `server_key` when `/api/event`
/// drops (`on_sse_disconnected`), shutting down all tracked sockets (including upgraded
/// WebSockets) in 0 ms and clearing the engine partition proxy.
pub(super) fn suspend_server_tunnels(app: &mut App, server_key: &ServerKey) {
    if !app.kernel.slots.untracked(&BROWSER_RPC).tunnels.has_server(server_key) {
        return;
    }
    let persists = app.persists();
    let mut mgr = std::mem::take(&mut app.kernel.slots.get_mut(&BROWSER_RPC).tunnels);
    if let Some(cur) = mgr.tunnels.get_mut(server_key) {
        cur.proxy.set_suspended(true);
        cur.suspended = true;
        app.workspace_panes
            .browser
            .host
            .set_partition_proxy(server_key.as_str(), None);
        super::diag_log::log_tunnel_lifecycle(
            persists,
            "warn",
            "tunnel suspended on sse disconnect",
            server_key.as_str(),
            serde_json::json!({ "port": cur.proxy.port }),
        );
    }
    app.kernel.slots.get_mut(&BROWSER_RPC).tunnels = mgr;
}

/// Reconciles active [`TunnelProxy`] instances against currently attached remote-server sessions
/// and updates `BrowserHost::set_partition_proxy` on every start, rotation, or stop.
pub(super) fn sync_remote_tunnels(app: &mut App) {
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        if st.tunnels.tunnels.is_empty()
            && st.sessions.iter().all(|((k, _), att)| k.is_sidecar() && att.server.is_local())
        {
            return;
        }
    }
    let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
    let engine_known = host.engine_caps_known();
    let engine_remote_ok = !engine_known || host.engine_remote_proxy();

    let mut desired: BTreeMap<ServerKey, DesiredTunnel> = BTreeMap::new();
    let mut reconnecting: BTreeSet<ServerKey> = BTreeSet::new();
    if engine_remote_ok {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        for ((key, sid), att) in &st.sessions {
            let same_machine = key.is_sidecar() && att.server.is_local();
            if same_machine {
                continue;
            }
            let sse_up = st.sse_connected.get(key).copied().unwrap_or(true);
            if sse_up
                && let Some(conn_id) = att.attach.connection_id()
                && let Some(attempt) = att.attach.attempt()
                && att.attach.is_attached()
            {
                desired.entry(key.clone()).or_insert_with(|| DesiredTunnel {
                    server: att.server.clone(),
                    location: att.location.clone(),
                    session_id: sid.clone(),
                    attempt,
                    connection_id: conn_id.to_owned(),
                    capabilities: att.attach.capabilities().to_vec(),
                });
            } else if !sse_up
                || matches!(
                    att.attach.state,
                    AttachState::Connecting { .. } | AttachState::Loading { .. } | AttachState::Backoff { .. }
                )
            {
                reconnecting.insert(key.clone());
            }
        }
    }

    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let existing_ok = st.tunnels.tunnels.iter().all(|(key, cur)| {
            desired.contains_key(key) || (reconnecting.contains(key) && cur.suspended)
        });
        let desired_ok = desired.iter().all(|(key, want)| {
            st.tunnels.tunnels.get(key).is_some_and(|cur| {
                cur.connection_id == want.connection_id
                    && !cur.suspended
                    && host.remote_proxy(key.as_str()).is_some()
            })
        });
        if existing_ok && desired_ok {
            return;
        }
    }
    let (worker_tx, waker) = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        (
            st.worker_tx.clone(),
            rune::Tracked::untracked(&app.workspace_panes.browser)
                .host
                .message_waker()
                .or_else(|| st.waker.clone()),
        )
    };
    let mut mgr = std::mem::take(&mut app.kernel.slots.get_mut(&BROWSER_RPC).tunnels);

    let mut stale: Vec<ServerKey> = Vec::new();
    for (key, cur) in &mut mgr.tunnels {
        if desired.contains_key(key) {
            continue;
        }
        if reconnecting.contains(key) {
            cur.proxy.set_suspended(true);
            cur.suspended = true;
        } else {
            stale.push(key.clone());
        }
    }
    let persists = app.persists();
    for key in stale {
        if let Some(mut old) = mgr.tunnels.remove(&key) {
            super::diag_log::log_tunnel_lifecycle(
                persists,
                "info",
                "tunnel closed",
                key.as_str(),
                serde_json::json!({ "port": old.proxy.port }),
            );
            app.workspace_panes.browser.host.set_partition_proxy(key.as_str(), None);
            old.proxy.close();
        }
    }

    for (key, want) in desired {
        if let Some(cur) = mgr.tunnels.get_mut(&key)
            && cur.connection_id == want.connection_id
        {
            cur.proxy.set_suspended(false);
            cur.suspended = false;
            if app.workspace_panes.browser.host.remote_proxy(key.as_str()).is_none() {
                let cfg = RemoteProxyConfig {
                    host: "127.0.0.1".to_owned(),
                    port: cur.proxy.port,
                    username: Some(cur.proxy.credentials.username.clone()),
                    password: Some(cur.proxy.credentials.password.clone()),
                    realm: Some(PROXY_REALM.to_owned()),
                };
                app.workspace_panes
                    .browser
                    .host
                    .set_partition_proxy(key.as_str(), Some(cfg));
            }
            continue;
        }
        let sink = super::diag_log::tunnel_sink(persists, key.as_str().to_owned());
        match TunnelProxy::start_with_diag(
            want.server,
            want.location,
            want.session_id.clone(),
            want.connection_id.clone(),
            Some(sink),
        ) {
            Ok(proxy) => {
                super::diag_log::log_tunnel_lifecycle(
                    persists,
                    "info",
                    "tunnel proxy started",
                    key.as_str(),
                    serde_json::json!({
                        "port": proxy.port,
                        "streamCapable": want.capabilities.iter().any(|c| c == opencode_kit::browser_rpc::STREAM_CAPABILITY),
                    }),
                );
                let tx_ready = worker_tx.clone();
                let wake_ready = waker.clone();
                let key_ready = key.clone();
                let sid_ready = want.session_id.clone();
                let attempt = want.attempt;
                let tx_closed = worker_tx.clone();
                let wake_closed = waker.clone();
                let key_closed = key.clone();
                let sid_closed = want.session_id.clone();
                proxy.activate(
                    &want.capabilities,
                    Box::new(move || {
                        let _ = tx_ready.send(WorkerMsg::StreamActivated {
                            server_key: key_ready,
                            session_id: sid_ready,
                            attempt,
                        });
                        if let Some(w) = wake_ready {
                            w();
                        }
                    }),
                    Box::new(move |info| {
                        let _ = tx_closed.send(WorkerMsg::StreamEnded {
                            server_key: key_closed,
                            session_id: sid_closed,
                            attempt,
                            replaced: info.replaced,
                            reason: info.reason,
                        });
                        if let Some(w) = wake_closed {
                            w();
                        }
                    }),
                );
                let cfg = RemoteProxyConfig {
                    host: "127.0.0.1".to_owned(),
                    port: proxy.port,
                    username: Some(proxy.credentials.username.clone()),
                    password: Some(proxy.credentials.password.clone()),
                    realm: Some(PROXY_REALM.to_owned()),
                };
                app.workspace_panes
                    .browser
                    .host
                    .set_partition_proxy(key.as_str(), Some(cfg));
                if let Some(mut prev) = mgr.tunnels.insert(
                    key,
                    ActiveTunnel {
                        session_id: want.session_id,
                        connection_id: want.connection_id,
                        proxy,
                        suspended: false,
                    },
                ) {
                    prev.proxy.close();
                }
            }
            Err(e) => {
                super::diag_log::log_tunnel_lifecycle(
                    persists,
                    "error",
                    "tunnel proxy start failed",
                    key.as_str(),
                    serde_json::json!({ "error": opencode_kit::browser_rpc::sanitize_token(&e, 160) }),
                );
                app.workspace_panes.browser.host.set_partition_proxy(key.as_str(), None);
                if let Some(mut prev) = mgr.tunnels.remove(&key) {
                    prev.proxy.close();
                }
            }
        }
    }

    app.kernel.slots.get_mut(&BROWSER_RPC).tunnels = mgr;
}
