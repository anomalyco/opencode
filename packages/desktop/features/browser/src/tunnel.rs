//! Self-contained per-remote-server loopback [`TunnelProxy`] lifecycle synced to
//! `BrowserHost::set_partition_proxy` (`ContextKind::RemoteServer`), backed by the standalone
//! per-server tunnel endpoints (`POST /api/experimental/browser/tunnel/{token,grant}` and
//! `GET /api/experimental/browser/tunnel`).
//!
//! Standalone per-server lifecycle (no per-session attachment): a tunnel starts
//! lazily whenever a remote server has an open in-app browser tab (or via [`ensure_remote_tunnel`]
//! right before opening one) with a fresh OS-CSPRNG `connectionID`.
//!
//! Invariants:
//! - Every remote tunnel binds strictly to IP literal `127.0.0.1` with fresh 384-bit OS-CSPRNG
//!   Basic credentials (`realm = "OpenCode Browser Proxy"`).
//! - On rotation, the new proxy binds while the prior listener is still open (so the OS cannot
//!   recycle the port), updates `BrowserHost::set_partition_proxy(server_id, Some(new_cfg))`
//!   atomically, and only then closes the prior proxy.
//! - During transient reconnect (SSE drop past grace or stream disconnect backoff), the proxy is
//!   suspended (`503 Service Unavailable`, zero egress) instead of sending
//!   `SetPartitionProxy(None)`. On permanent close or `4002` replacement, it fails closed and does
//!   not tight-loop.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use browser_pane::{ContextKind, RemoteProxyConfig};
use opencode_kit::browser_rpc::{PROXY_REALM, TunnelProxy, TunnelTarget, new_connection_id};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::Waker;
use rune::time::Instant;

use crate::browse::BrowseHost;

const SSE_DISCONNECT_GRACE: Duration = Duration::from_secs(5);
const RECONNECT_BASE: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);

/// Explicit lifecycle state for one live per-server loopback [`TunnelProxy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TunnelLifecycle {
    /// Forwarding traffic normally (or prewarming its initial binary WebSocket).
    Active,
    /// Transient SSE disconnect observed; keeping live sockets open until `suspend_at`.
    Grace { suspend_at: Instant },
    /// SSE down past grace: loopback proxy returns `503 Service Unavailable` (zero egress).
    Suspended,
    /// Binary WebSocket ended unexpectedly; suspended (`503`) until `retry_at` rotates to a fresh
    /// `connection_id`.
    Backoff { retry_at: Instant, attempt: u32 },
    /// Server closed the stream with `4002` (replaced); suspended (`503`) without tight-looping
    /// until explicitly requested again via [`ensure_remote_tunnel`].
    Replaced,
}

enum LifecycleEvent {
    SseDown { now: Instant },
    SseUp,
    GraceExpired,
    StreamReady,
    StreamEnded { replaced: bool, prev_attempt: u32, now: Instant },
    RetryDue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LifecycleEffect {
    None,
    Suspend,
    Resume,
    Rotate { next_attempt: u32 },
}

fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    RECONNECT_BASE.saturating_mul(1u32 << shift).min(RECONNECT_MAX)
}

fn step_lifecycle(state: &mut TunnelLifecycle, event: LifecycleEvent) -> LifecycleEffect {
    match (*state, event) {
        (TunnelLifecycle::Active, LifecycleEvent::SseDown { now }) => {
            *state = TunnelLifecycle::Grace { suspend_at: now + SSE_DISCONNECT_GRACE };
            LifecycleEffect::None
        }
        (TunnelLifecycle::Grace { .. }, LifecycleEvent::GraceExpired) => {
            *state = TunnelLifecycle::Suspended;
            LifecycleEffect::Suspend
        }
        (TunnelLifecycle::Grace { .. }, LifecycleEvent::SseUp) => {
            *state = TunnelLifecycle::Active;
            LifecycleEffect::None
        }
        (TunnelLifecycle::Suspended, LifecycleEvent::SseUp) => {
            *state = TunnelLifecycle::Active;
            LifecycleEffect::Resume
        }
        (TunnelLifecycle::Active, LifecycleEvent::StreamReady) => LifecycleEffect::None,
        (_, LifecycleEvent::StreamEnded { replaced: true, .. }) => {
            *state = TunnelLifecycle::Replaced;
            LifecycleEffect::Suspend
        }
        (TunnelLifecycle::Backoff { attempt, .. }, LifecycleEvent::StreamEnded { replaced: false, now, .. }) => {
            let next = attempt.saturating_add(1);
            *state = TunnelLifecycle::Backoff { retry_at: now + backoff_delay(attempt), attempt: next };
            LifecycleEffect::Suspend
        }
        (_, LifecycleEvent::StreamEnded { replaced: false, prev_attempt, now }) => {
            let next = prev_attempt.saturating_add(1);
            *state = TunnelLifecycle::Backoff { retry_at: now + backoff_delay(prev_attempt), attempt: next };
            LifecycleEffect::Suspend
        }
        (TunnelLifecycle::Backoff { attempt, .. }, LifecycleEvent::RetryDue) => {
            LifecycleEffect::Rotate { next_attempt: attempt }
        }
        _ => LifecycleEffect::None,
    }
}

enum TunnelMsg {
    Ready { server_key: ServerKey, connection_id: String },
    Ended { server_key: ServerKey, connection_id: String, replaced: bool, reason: String },
}

struct ActiveTunnel {
    pub connection_id: String,
    pub endpoint: (String, u64),
    pub proxy: TunnelProxy,
    pub state: TunnelLifecycle,
    pub attempt: u32,
}

pub struct RemoteTunnelManager {
    tunnels: BTreeMap<ServerKey, ActiveTunnel>,
    /// Remote servers pinned briefly while a new tab is being opened (before it lands in
    /// `session_tabs`), cleared once a tab exists or on close.
    requested: BTreeSet<ServerKey>,
    /// Last observed `/api/event` SSE liveness per server.
    sse_connected: BTreeMap<ServerKey, bool>,
    /// Window waker used when `BrowserHost::message_waker` is not yet installed.
    waker: Option<Waker>,
    msg_tx: Sender<TunnelMsg>,
    msg_rx: Receiver<TunnelMsg>,
}

impl Default for RemoteTunnelManager {
    fn default() -> Self {
        let (msg_tx, msg_rx) = channel();
        Self {
            tunnels: BTreeMap::new(),
            requested: BTreeSet::new(),
            sse_connected: BTreeMap::new(),
            waker: None,
            msg_tx,
            msg_rx,
        }
    }
}

impl RemoteTunnelManager {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.tunnels.is_empty() && self.requested.is_empty()
    }

    pub(crate) fn has_server(&self, key: &ServerKey) -> bool {
        self.tunnels.contains_key(key) || self.requested.contains(key)
    }

    /// Earliest SSE-disconnect grace or reconnect-backoff deadline across remote tunnels, if any.
    /// Skips `Backoff` entries while the server's SSE stream is down because `sync_remote_tunnels`
    /// waits for SSE to return before rotating.
    pub(crate) fn next_wake(&self) -> Option<Instant> {
        self.tunnels
            .iter()
            .filter_map(|(key, t)| match t.state {
                TunnelLifecycle::Grace { suspend_at } => Some(suspend_at),
                TunnelLifecycle::Backoff { retry_at, .. }
                    if self.sse_connected.get(key).copied().unwrap_or(true) =>
                {
                    Some(retry_at)
                }
                TunnelLifecycle::Active
                | TunnelLifecycle::Suspended
                | TunnelLifecycle::Backoff { .. }
                | TunnelLifecycle::Replaced => None,
            })
            .min()
    }
}

fn proxy_config(proxy: &TunnelProxy) -> RemoteProxyConfig {
    RemoteProxyConfig {
        host: "127.0.0.1".to_owned(),
        port: proxy.port,
        username: Some(proxy.credentials.username.clone()),
        password: Some(proxy.credentials.password.clone()),
        realm: Some(PROXY_REALM.to_owned()),
    }
}

fn is_remote_server(key: &ServerKey, server: &Server) -> bool {
    !(key.is_sidecar() && server.is_local())
}

/// Ensures a per-server [`TunnelProxy`] is started and registered on `BrowserHost` for
/// `server_key` when it is a remote server. No-op for local sidecar servers.
pub fn ensure_remote_tunnel(app: &mut dyn BrowseHost, server_key: &ServerKey) {
    let Some(server) = app.live_server_for_key(server_key) else { return };
    if !is_remote_server(server_key, &server) {
        return;
    }
    let endpoint = server.endpoint_key();
    let already_live = {
        let st = app.browse_untracked();
        let host = &app.browser_untracked().host;
        st.tunnels.tunnels.get(server_key).is_some_and(|cur| {
            cur.endpoint == endpoint
                && matches!(cur.state, TunnelLifecycle::Active | TunnelLifecycle::Grace { .. })
                && host.remote_proxy(server_key.as_str()).is_some()
        })
    };
    if already_live {
        return;
    }
    {
        let st = app.browse_mut();
        st.tunnels.requested.insert(server_key.clone());
        if let Some(cur) = st.tunnels.tunnels.get_mut(server_key)
            && cur.state == TunnelLifecycle::Replaced
        {
            cur.state = TunnelLifecycle::Backoff { retry_at: Instant::now(), attempt: 0 };
        }
    }
    sync_remote_tunnels(app);
}

/// Closes every active remote [`TunnelProxy`] and clears partition proxies (e.g. on window close).
pub fn close_all_tunnels(app: &mut dyn BrowseHost) {
    if app.browse_untracked().tunnels.is_empty() {
        return;
    }
    let mut mgr = std::mem::take(&mut app.browse_mut().tunnels);
    mgr.requested.clear();
    let persists = app.persists();
    for (key, mut old) in std::mem::take(&mut mgr.tunnels) {
        crate::diag_log::log_tunnel_lifecycle(
            persists,
            "info",
            "tunnel closed",
            key.as_str(),
            serde_json::json!({ "port": old.proxy.port }),
        );
        app.browser_mut().host.set_partition_proxy(key.as_str(), None);
        old.proxy.close();
    }
    app.browse_mut().tunnels = mgr;
}

/// Sends `POST /api/experimental/browser/tunnel/grant` on the active remote [`TunnelProxy`] for a
/// desktop or agent navigation URL. No-op for local servers or non-HTTP(S) URLs.
pub fn grant_remote_navigation_for(
    app: &dyn BrowseHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
    url: &str,
) {
    let inferred;
    let server_key = match owner {
        Some(k) => k,
        None => {
            inferred = app.browser_server_for_session(sid);
            &inferred
        }
    };
    if server_key.is_sidecar() && app.session_server_is_local_for(owner, sid) {
        return;
    }
    let Some(target) = parse_http_url_target(url) else { return };
    let st = app.browse_untracked();
    if let Some(active) = st.tunnels.tunnels.get(server_key) {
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

/// Called when `/api/event` opens or reconnects (`Incoming::Opened` / `Incoming::Reconnected`).
pub fn on_sse_connected(app: &mut dyn BrowseHost, server_key: &ServerKey) {
    if app.browse_untracked().tunnels.sse_connected.get(server_key).copied() != Some(true) {
        app.browse_mut().tunnels.sse_connected.insert(server_key.clone(), true);
    }
    if !app.browse_untracked().tunnels.is_empty() {
        sync_remote_tunnels(app);
    }
}

/// Called when `/api/event` drops (`Incoming::StreamDown`). Edge-triggered on `true -> false`.
pub fn on_sse_disconnected(app: &mut dyn BrowseHost, server_key: &ServerKey) {
    if app.browse_untracked().tunnels.sse_connected.get(server_key).copied() != Some(true) {
        return;
    }
    app.browse_mut().tunnels.sse_connected.insert(server_key.clone(), false);
    suspend_server_tunnels(app, server_key);
}

/// Called when a server's connection handle/endpoint is replaced.
pub fn on_server_replaced(app: &mut dyn BrowseHost, server_key: &ServerKey) {
    let had_sse = app.browse_untracked().tunnels.sse_connected.contains_key(server_key);
    let had_tunnel = app.browse_untracked().tunnels.has_server(server_key);
    if !had_sse && !had_tunnel {
        return;
    }
    if had_sse {
        app.browse_mut().tunnels.sse_connected.remove(server_key);
    }
    if had_tunnel {
        sync_remote_tunnels(app);
    }
}

/// Arms a short [`SSE_DISCONNECT_GRACE`] window on `server_key`'s active remote [`TunnelProxy`]
/// when `/api/event` drops (`on_sse_disconnected`). Keeps CEF pinned to the loopback proxy so
/// traffic never bypasses to the local network.
pub fn suspend_server_tunnels(app: &mut dyn BrowseHost, server_key: &ServerKey) {
    if !app.browse_untracked().tunnels.tunnels.contains_key(server_key) {
        return;
    }
    let persists = app.persists();
    let now = Instant::now();
    let mut mgr = std::mem::take(&mut app.browse_mut().tunnels);
    if let Some(cur) = mgr.tunnels.get_mut(server_key) {
        let before = cur.state;
        let _ = step_lifecycle(&mut cur.state, LifecycleEvent::SseDown { now });
        if before != cur.state {
            crate::diag_log::log_tunnel_lifecycle(
                persists,
                "warn",
                "tunnel entering sse disconnect grace",
                server_key.as_str(),
                serde_json::json!({
                    "port": cur.proxy.port,
                    "graceMs": SSE_DISCONNECT_GRACE.as_millis() as u64,
                }),
            );
        }
    }
    app.browse_mut().tunnels = mgr;
}

fn collect_wanted_servers(app: &dyn BrowseHost) -> BTreeMap<ServerKey, Server> {
    let mut keys: BTreeSet<ServerKey> = BTreeSet::new();
    let browser = app.browser_untracked();
    for ((key, _), tabs) in &browser.session_tabs {
        if !tabs.is_empty() && !key.is_sidecar() {
            keys.insert(key.clone());
        } else if !tabs.is_empty()
            && let Some(srv) = app.live_server_for_key(key)
            && !srv.is_local()
        {
            keys.insert(key.clone());
        }
    }
    for tab in browser.host.tabs() {
        if let ContextKind::RemoteServer { server_id, .. } = &tab.context {
            let trimmed = server_id.trim();
            if !trimmed.is_empty() {
                keys.insert(ServerKey::from(trimmed));
            }
        }
    }
    for key in &app.browse_untracked().tunnels.requested {
        keys.insert(key.clone());
    }
    let mut out = BTreeMap::new();
    for key in keys {
        if let Some(srv) = app.live_server_for_key(&key)
            && is_remote_server(&key, &srv)
        {
            out.insert(key, srv);
        }
    }
    out
}

/// Reconciles active per-server [`TunnelProxy`] instances against remote servers that currently
/// have in-app browser tabs (or a pending [`ensure_remote_tunnel`] request).
pub fn sync_remote_tunnels(app: &mut dyn BrowseHost) {
    let has_any_remote_tab = {
        let browser = app.browser_untracked();
        browser.host.tabs().iter().any(|t| matches!(t.context, ContextKind::RemoteServer { .. }))
            || browser.session_tabs.iter().any(|((k, _), tabs)| !tabs.is_empty() && !k.is_sidecar())
    };
    if app.browse_untracked().tunnels.is_empty() && !has_any_remote_tab {
        return;
    }

    let now = Instant::now();
    let engine_remote_ok = {
        let host = &app.browser_untracked().host;
        !host.engine_caps_known() || host.engine_remote_proxy()
    };
    let wanted = if engine_remote_ok && app.is_live() {
        collect_wanted_servers(app)
    } else {
        BTreeMap::new()
    };
    let sse_map = app.browse_untracked().tunnels.sse_connected.clone();
    let waker = app
        .browser_untracked()
        .host
        .message_waker()
        .or_else(|| app.browse_untracked().tunnels.waker.clone());
    let persists = app.persists();

    // Drain async stream-lifecycle messages before deciding whether to mutate.
    let mut drained = Vec::new();
    while let Ok(msg) = app.browse_untracked().tunnels.msg_rx.try_recv() {
        drained.push(msg);
    }

    if drained.is_empty() {
        let st = app.browse_untracked();
        let host = &app.browser_untracked().host;
        let existing_ok = st.tunnels.tunnels.iter().all(|(key, cur)| {
            let Some(srv) = wanted.get(key) else { return false };
            if cur.endpoint != srv.endpoint_key() {
                return false;
            }
            let sse_up = sse_map.get(key).copied().unwrap_or(true);
            match cur.state {
                TunnelLifecycle::Active => sse_up && host.remote_proxy(key.as_str()).is_some(),
                TunnelLifecycle::Grace { suspend_at } => !sse_up && now < suspend_at,
                TunnelLifecycle::Suspended => !sse_up,
                TunnelLifecycle::Backoff { retry_at, .. } => now < retry_at || !sse_up,
                TunnelLifecycle::Replaced => true,
            }
        });
        let wanted_ok = wanted.keys().all(|k| st.tunnels.tunnels.contains_key(k));
        if existing_ok && wanted_ok {
            return;
        }
    }

    let mut mgr = std::mem::take(&mut app.browse_mut().tunnels);

    for msg in drained {
        match msg {
            TunnelMsg::Ready { server_key, connection_id } => {
                if let Some(cur) = mgr.tunnels.get_mut(&server_key)
                    && cur.connection_id == connection_id
                {
                    cur.attempt = 0;
                    let _ = step_lifecycle(&mut cur.state, LifecycleEvent::StreamReady);
                }
            }
            TunnelMsg::Ended { server_key, connection_id, replaced, reason } => {
                if let Some(cur) = mgr.tunnels.get_mut(&server_key)
                    && cur.connection_id == connection_id
                {
                    let eff = step_lifecycle(
                        &mut cur.state,
                        LifecycleEvent::StreamEnded { replaced, prev_attempt: cur.attempt, now },
                    );
                    if let TunnelLifecycle::Backoff { attempt, .. } = cur.state {
                        cur.attempt = attempt;
                    }
                    if eff == LifecycleEffect::Suspend {
                        cur.proxy.set_suspended(true);
                    }
                    crate::diag_log::log_tunnel_lifecycle(
                        persists,
                        "warn",
                        if replaced { "tunnel replaced (4002)" } else { "tunnel stream ended" },
                        server_key.as_str(),
                        serde_json::json!({
                            "port": cur.proxy.port,
                            "replaced": replaced,
                            "reason": opencode_kit::browser_rpc::sanitize_token(&reason, 160),
                        }),
                    );
                }
            }
        }
    }

    // Clear `requested` once a server actually has an open tab (or is no longer live).
    {
        let browser = app.browser_untracked();
        mgr.requested.retain(|key| {
            wanted.contains_key(key)
                && !browser.session_tabs.iter().any(|((k, _), tabs)| k == key && !tabs.is_empty())
        });
    }

    // Close tunnels for servers no longer wanted.
    let stale: Vec<ServerKey> = mgr
        .tunnels
        .keys()
        .filter(|k| !wanted.contains_key(*k))
        .cloned()
        .collect();
    for key in stale {
        if let Some(mut old) = mgr.tunnels.remove(&key) {
            crate::diag_log::log_tunnel_lifecycle(
                persists,
                "info",
                "tunnel closed",
                key.as_str(),
                serde_json::json!({ "port": old.proxy.port }),
            );
            app.browser_mut().host.set_partition_proxy(key.as_str(), None);
            old.proxy.close();
        }
    }

    // Start, resume, suspend, or rotate tunnels for wanted servers.
    let msg_tx = mgr.msg_tx.clone();
    for (key, server) in wanted {
        let sse_up = sse_map.get(&key).copied().unwrap_or(true);
        let endpoint = server.endpoint_key();
        let mut rotate_attempt: Option<u32> = None;

        if let Some(cur) = mgr.tunnels.get_mut(&key) {
            if cur.endpoint != endpoint {
                rotate_attempt = Some(0);
            } else {
                let eff = if sse_up {
                    match cur.state {
                        TunnelLifecycle::Grace { .. } | TunnelLifecycle::Suspended => {
                            step_lifecycle(&mut cur.state, LifecycleEvent::SseUp)
                        }
                        TunnelLifecycle::Backoff { retry_at, .. } if now >= retry_at => {
                            step_lifecycle(&mut cur.state, LifecycleEvent::RetryDue)
                        }
                        _ => LifecycleEffect::None,
                    }
                } else {
                    match cur.state {
                        TunnelLifecycle::Active => step_lifecycle(&mut cur.state, LifecycleEvent::SseDown { now }),
                        TunnelLifecycle::Grace { suspend_at } if now >= suspend_at => {
                            step_lifecycle(&mut cur.state, LifecycleEvent::GraceExpired)
                        }
                        _ => LifecycleEffect::None,
                    }
                };
                match eff {
                    LifecycleEffect::None => {}
                    LifecycleEffect::Suspend => {
                        cur.proxy.set_suspended(true);
                        crate::diag_log::log_tunnel_lifecycle(
                            persists,
                            "warn",
                            "tunnel suspended during reconnect",
                            key.as_str(),
                            serde_json::json!({ "port": cur.proxy.port }),
                        );
                    }
                    LifecycleEffect::Resume => {
                        cur.proxy.set_suspended(false);
                    }
                    LifecycleEffect::Rotate { next_attempt } => {
                        rotate_attempt = Some(next_attempt);
                    }
                }
                if rotate_attempt.is_none() {
                    if app.browser_untracked().host.remote_proxy(key.as_str()).is_none() {
                        app.browser_mut()
                            .host
                            .set_partition_proxy(key.as_str(), Some(proxy_config(&cur.proxy)));
                    }
                    continue;
                }
            }
        }

        let attempt = rotate_attempt.unwrap_or(0);
        let connection_id = new_connection_id();
        let sink = crate::diag_log::tunnel_sink(persists, key.as_str().to_owned());
        match TunnelProxy::start_with_diag(server, connection_id.clone(), Some(sink)) {
            Ok(proxy) => {
                crate::diag_log::log_tunnel_lifecycle(
                    persists,
                    "info",
                    "tunnel proxy started",
                    key.as_str(),
                    serde_json::json!({ "port": proxy.port }),
                );
                let (tx_r, w_r, k_r, c_r) = (msg_tx.clone(), waker.clone(), key.clone(), connection_id.clone());
                let (tx_c, w_c, k_c, c_c) = (msg_tx.clone(), waker.clone(), key.clone(), connection_id.clone());
                proxy.activate(
                    Box::new(move || {
                        tx_r.send(TunnelMsg::Ready { server_key: k_r, connection_id: c_r }).ok();
                        if let Some(w) = w_r {
                            w();
                        }
                    }),
                    Box::new(move |info| {
                        tx_c.send(TunnelMsg::Ended {
                            server_key: k_c,
                            connection_id: c_c,
                            replaced: info.replaced,
                            reason: info.reason,
                        })
                        .ok();
                        if let Some(w) = w_c {
                            w();
                        }
                    }),
                );
                // Atomic rotation: register new proxy before closing the prior listener.
                app.browser_mut()
                    .host
                    .set_partition_proxy(key.as_str(), Some(proxy_config(&proxy)));
                if let Some(mut prev) = mgr.tunnels.insert(
                    key,
                    ActiveTunnel {
                        connection_id,
                        endpoint,
                        proxy,
                        state: TunnelLifecycle::Active,
                        attempt,
                    },
                ) {
                    prev.proxy.close();
                }
            }
            Err(e) => {
                crate::diag_log::log_tunnel_lifecycle(
                    persists,
                    "error",
                    "tunnel proxy start failed",
                    key.as_str(),
                    serde_json::json!({ "error": opencode_kit::browser_rpc::sanitize_token(&e, 160) }),
                );
                app.browser_mut().host.set_partition_proxy(key.as_str(), None);
                if let Some(mut prev) = mgr.tunnels.remove(&key) {
                    prev.proxy.close();
                }
            }
        }
    }

    app.browse_mut().tunnels = mgr;
}
