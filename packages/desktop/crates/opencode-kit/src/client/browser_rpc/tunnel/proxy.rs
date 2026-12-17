//! Authenticated local loopback HTTP/1.1 + CONNECT + WebSocket proxy forwarding remote-server
//! browser traffic strictly through `experimental.browser/tunnel.{open,read,write,close}`
//! (`packages/plugin-browser/src/proxy.ts`, `packages/gui-plugins/src/browser/network.ts`).
//!
//! Security invariants:
//! - **Remote-only egress:** Never dials any destination on the user's machine (zero local sockets
//!   for user loopback `127.0.0.1`/`localhost`/`[::1]`, RFC 1918 private ranges, link-local
//!   `169.254.0.0/16`/`fe80::/10`, ULA `fc00::/7`, or the app's own OpenCode ports). Every
//!   accepted HTTP request and `CONNECT` tunnel dials exclusively via the remote server's
//!   `experimental.browser/tunnel.open` RPC so loopback targets resolve on the remote server.
//! - **Loopback IP literal bind & fresh 384-bit credentials:** Binds strictly to `127.0.0.1:0`
//!   (with `SO_EXCLUSIVEADDRUSE` on Windows) and OS-CSPRNG (`getrandom::fill`, fail-closed) 16 B
//!   username + 32 B password per proxy instance (never reused across recycled ports).
//! - **Mandatory auth & header stripping:** Constant-time `Proxy-Authorization` check on every
//!   request and every `CONNECT` (`407 Proxy Authentication Required` otherwise); strips
//!   `Proxy-Authorization`, `Transfer-Encoding`, and hop-by-hop headers before forwarding.
//! - **Pool isolation & active watchdog deadlines:** Unauthenticated sockets use a separate 64-slot
//!   pool (`MAX_UNAUTH_CONNS = 64`) with a short 3 s total-head deadline so unauthenticated floods
//!   cannot starve the 64 authenticated tunnel slots and recover quickly. Established authenticated
//!   tunnels and response streams have NO idle kill (matching Official `proxy.ts`), while a
//!   `Condvar` deadline watchdog actively shuts down (`Shutdown::Both`) and aborts expired pre-auth
//!   heads (after a 1 s margin for writing `408`) and post-EOF sockets (~2 s after remote EOF for
//!   stalled POST bodies and half-open CONNECT/WS clients).

mod conn;
mod guard;
mod watchdog;

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine;
use rune_core::time::Instant;
use socket2::{Domain, Protocol, Socket, Type};

use super::super::framing::{constant_time_eq, write_502_body, write_status};
use super::super::http::AbortHandle;
use super::super::proxy_machine::{ProxyEffect, ProxyEvent, ProxyState};
use super::super::types::{LocationRef, MAX_TUNNELS, MuxCloseInfo, TunnelTarget, setup_failed, try_random_hex};
use super::diag::{ProxyMethod, ProxyRejectCause, TunnelDiag, TunnelDiagSink, classify_open_error};
use super::pool::OriginPool;
use super::stream::TransportController;
use crate::client::Server;
use conn::accept_loop;
use guard::{AdmitError, ConnGuard};
use watchdog::watchdog_loop;

pub const PROXY_REALM: &str = "OpenCode Browser Proxy";
const HEADER_TIMEOUT: Duration = Duration::from_secs(3);
const KEEP_ALIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const WATCHDOG_HEAD_MARGIN: Duration = Duration::from_secs(1);
pub(super) const MAX_WS_RESP_HEAD: usize = 64 * 1024;
pub(super) const POST_EOF_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const CLIENT_POLL_SLICE: Duration = Duration::from_millis(500);
const MAX_UNAUTH_CONNS: usize = MAX_TUNNELS;
const MAX_CONCURRENT_CONNS: usize = MAX_TUNNELS;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn abort_and_shutdown(aborts: Vec<AbortHandle>, clients: Vec<TcpStream>) {
    for abort in aborts { abort.abort(); }
    for stream in clients { stream.shutdown(Shutdown::Both).ok(); }
}

/// Binds an exclusive loopback TCP listener on `127.0.0.1:0`. On Windows, sets
/// `SO_EXCLUSIVEADDRUSE` before `bind` so no same-user process can co-bind/hijack via `SO_REUSEADDR`.
fn bind_exclusive_loopback() -> std::io::Result<TcpListener> {
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};
        let one: i32 = 1;
        #[allow(unsafe_code)]
        // SAFETY: `sock` is a valid open Winsock socket and `&one` points to 4 readable bytes.
        let rc = unsafe {
            setsockopt(
                sock.as_raw_socket() as _,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&one as *const i32).cast::<u8>(),
                std::mem::size_of::<i32>() as i32,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    sock.bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into())?;
    sock.listen(128)?;
    Ok(TcpListener::from(sock))
}

#[derive(Clone)]
pub struct ProxyCredentials {
    pub username: String,
    pub password: String,
}

struct TrackedClient {
    stream: TcpStream,
    deadline: Option<Instant>,
    expired: bool,
    aborts: Vec<AbortHandle>,
}

struct SharedProxy {
    state: ProxyState,
    suspended: bool,
    next_id: u64,
    unauth_clients: BTreeMap<u64, TrackedClient>,
    auth_clients: BTreeMap<u64, TrackedClient>,
}

impl SharedProxy {
    fn check_admit(&self) -> Result<(), AdmitError> {
        if !self.state.admits() {
            return Err(AdmitError::Closed);
        }
        if self.suspended {
            return Err(AdmitError::Suspended);
        }
        Ok(())
    }

    fn drain_all(&mut self) -> (Vec<TcpStream>, Vec<AbortHandle>) {
        let mut streams = Vec::with_capacity(self.unauth_clients.len() + self.auth_clients.len());
        let mut aborts = Vec::new();
        for c in std::mem::take(&mut self.unauth_clients)
            .into_values()
            .chain(std::mem::take(&mut self.auth_clients).into_values())
        {
            streams.push(c.stream);
            aborts.extend(c.aborts);
        }
        (streams, aborts)
    }

    fn client_mut(&mut self, id: u64) -> Option<&mut TrackedClient> {
        self.auth_clients.get_mut(&id).or_else(|| self.unauth_clients.get_mut(&id))
    }
}

/// Running loopback tunnel proxy for one remote-server browser attachment.
pub struct TunnelProxy {
    pub host: &'static str,
    pub port: u16,
    pub url: String,
    pub credentials: ProxyCredentials,
    transport: Arc<TransportController>,
    pool: Arc<OriginPool>,
    shared: Arc<Mutex<SharedProxy>>,
    watchdog_cv: Arc<Condvar>,
    listener_addr: std::net::SocketAddr,
    accept_thread: Option<JoinHandle<()>>,
    watchdog_thread: Option<JoinHandle<()>>,
}

impl TunnelProxy {
    /// Starts an authenticated loopback proxy bound strictly to IP literal `127.0.0.1:0` with
    /// fresh 384-bit OS-CSPRNG credentials, forwarding all traffic through `server`'s browser
    /// tunnel RPCs for `(location, session_id, connection_id)`.
    pub fn start(
        server: Server,
        location: LocationRef,
        session_id: String,
        connection_id: String,
    ) -> Result<Self, String> {
        Self::start_with_diag(server, location, session_id, connection_id, None)
    }

    pub fn start_with_diag(
        server: Server,
        location: LocationRef,
        session_id: String,
        connection_id: String,
        diag: Option<TunnelDiagSink>,
    ) -> Result<Self, String> {
        let username = try_random_hex(16)?;
        let password = try_random_hex(32)?;
        let listener = bind_exclusive_loopback()
            .map_err(|e| setup_failed("bind browser tunnel proxy", &e))?;
        let listener_addr = listener
            .local_addr()
            .map_err(|e| setup_failed("read browser tunnel proxy address", &e))?;
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
        );
        let transport = Arc::new(TransportController::new(server, location, session_id, connection_id, diag));
        let pool = Arc::new(OriginPool::default());
        let shared = Arc::new(Mutex::new(SharedProxy {
            state: ProxyState::Open,
            suspended: false,
            next_id: 1,
            unauth_clients: BTreeMap::new(),
            auth_clients: BTreeMap::new(),
        }));
        let watchdog_cv = Arc::new(Condvar::new());
        let ctx = Arc::new(ProxyCtx {
            transport: transport.clone(),
            pool: pool.clone(),
            expected_auth: expected_auth.into_bytes(),
            shared: shared.clone(),
            watchdog_cv: watchdog_cv.clone(),
        });
        let (wd_shared, wd_cv) = (shared.clone(), watchdog_cv.clone());
        let watchdog_thread = std::thread::Builder::new()
            .name("browser-tunnel-watchdog".into())
            .spawn(move || watchdog_loop(wd_shared, wd_cv))
            .map_err(|e| setup_failed("spawn browser tunnel watchdog", &e))?;
        let accept_thread = std::thread::Builder::new()
            .name("browser-tunnel-proxy".into())
            .spawn(move || accept_loop(listener, ctx))
            .map_err(|e| setup_failed("spawn browser tunnel proxy thread", &e))?;
        let port = listener_addr.port();
        Ok(Self {
            host: "127.0.0.1",
            port,
            url: format!("http://127.0.0.1:{port}"),
            credentials: ProxyCredentials { username, password },
            transport,
            pool,
            shared,
            watchdog_cv,
            listener_addr,
            accept_thread: Some(accept_thread),
            watchdog_thread: Some(watchdog_thread),
        })
    }

    /// Activates negotiated transport once `attached` arrives: prewarms binary WebSocket `ClientMux`
    /// when `tunnel.ws.v1` is advertised (unless `OPENCODE_BROWSER_TUNNEL_TRANSPORT=legacy`).
    pub fn activate(
        &self,
        capabilities: &[String],
        on_stream_ready: Box<dyn FnOnce() + Send + 'static>,
        on_stream_closed: Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>,
    ) {
        let pool = self.pool.clone();
        self.transport.activate(
            capabilities,
            on_stream_ready,
            on_stream_closed,
            Arc::new(move || pool.clear()),
        );
    }

    /// Issues `experimental.browser/tunnel.grant` for a trusted desktop navigation target when the
    /// server advertised `tunnel.ws.v1`; no-op in legacy mode.
    pub fn grant_private_target(&self, target: TunnelTarget, extra_ports: Vec<u16>) {
        self.transport.grant_private_target(target, extra_ports);
    }

    /// Immediately evicts and closes all idle pooled HTTP/1.1 connections.
    pub fn reset_pools(&self) { self.pool.clear(); }

    /// Whether a prewarmed binary WebSocket multiplexer currently owns attachment liveness.
    pub fn stream_active(&self) -> bool { self.transport.stream_active() }

    /// Temporarily suspends or resumes forwarding without closing the listener port (used during
    /// transient remote reconnect so requests fail closed with `503` without tearing down tabs).
    pub fn set_suspended(&self, suspended: bool) {
        let (clients, aborts) = {
            let mut g = lock(&self.shared);
            if g.suspended == suspended { return; }
            g.suspended = suspended;
            if suspended { g.drain_all() } else { (Vec::new(), Vec::new()) }
        };
        self.transport.emit_diag(TunnelDiag::SuspendedChanged { suspended });
        if suspended {
            self.pool.clear();
            self.watchdog_cv.notify_all();
        }
        abort_and_shutdown(aborts, clients);
    }

    /// Closes the proxy immediately: stops accepting, aborts all in-flight `tunnel.{open,read,write}`
    /// HTTP calls, shuts down every live client socket, and joins accept and watchdog threads.
    pub fn close(&mut self) {
        self.transport.dispose();
        self.pool.close();
        let (clients, aborts, effect) = {
            let mut g = lock(&self.shared);
            let effect = g.state.step(ProxyEvent::Close);
            let (clients, aborts) = g.drain_all();
            (clients, aborts, effect)
        };
        self.watchdog_cv.notify_all();
        if effect == Some(ProxyEffect::Shutdown) {
            abort_and_shutdown(aborts, clients);
            // Wake blocking `TcpListener::incoming()` so the accept thread exits cleanly.
            TcpStream::connect_timeout(&self.listener_addr, Duration::from_millis(200)).ok();
        }
        if let Some(handle) = self.accept_thread.take() { handle.join().ok(); }
        if let Some(handle) = self.watchdog_thread.take() { handle.join().ok(); }
    }
}

impl Drop for TunnelProxy {
    fn drop(&mut self) { self.close(); }
}

pub(super) struct ProxyCtx {
    pub(super) transport: Arc<TransportController>,
    pub(super) pool: Arc<OriginPool>,
    expected_auth: Vec<u8>,
    shared: Arc<Mutex<SharedProxy>>,
    watchdog_cv: Arc<Condvar>,
}

impl ProxyCtx {
    pub(super) fn admits(&self) -> bool {
        lock(&self.shared).check_admit().is_ok()
    }

    fn authorized(&self, header: Option<&str>) -> bool {
        header.is_some_and(|v| constant_time_eq(v.trim().as_bytes(), &self.expected_auth))
    }

    fn track_unauth(self: &Arc<Self>, stream: &TcpStream) -> Result<ConnGuard, AdmitError> {
        let mut g = lock(&self.shared);
        g.check_admit()?;
        if g.unauth_clients.len() >= MAX_UNAUTH_CONNS {
            return Err(AdmitError::AtCapacity);
        }
        let id = g.next_id;
        g.next_id = g.next_id.saturating_add(1);
        let cloned = stream.try_clone().map_err(|_| AdmitError::Closed)?;
        g.unauth_clients.insert(
            id,
            TrackedClient {
                stream: cloned,
                // Give `read_http_head` a 1 s margin after `HEADER_TIMEOUT` to write `408` cleanly
                // before the watchdog forcibly shuts the socket down.
                deadline: Some(Instant::now() + HEADER_TIMEOUT + WATCHDOG_HEAD_MARGIN),
                expired: false,
                aborts: Vec::new(),
            },
        );
        drop(g);
        self.watchdog_cv.notify_one();
        Ok(ConnGuard { ctx: self.clone(), client_id: id, authenticated: false })
    }

    pub(super) fn arm_post_eof(&self, client_id: u64, timeout: Duration) {
        let mut g = lock(&self.shared);
        if let Some(c) = g.auth_clients.get_mut(&client_id)
            && !c.expired
        {
            let next = Instant::now() + timeout;
            c.deadline = Some(c.deadline.map_or(next, |cur| cur.min(next)));
            drop(g);
            self.watchdog_cv.notify_one();
        }
    }

    fn emit_reject(&self, status: u16, method: ProxyMethod, target: Option<&TunnelTarget>, cause: ProxyRejectCause) {
        let suspended = lock(&self.shared).suspended;
        self.transport.emit_diag(TunnelDiag::ProxyRejected {
            status, method, host: target.map(|t| t.host.clone()), port: target.map(|t| t.port),
            mode: self.transport.mode_tag(), suspended, cause,
        });
    }

    fn reject_admit(&self, stream: &mut TcpStream, method: ProxyMethod, err: AdmitError) {
        let cause = match err {
            AdmitError::Suspended => ProxyRejectCause::Suspended,
            AdmitError::AtCapacity => ProxyRejectCause::AtCapacity,
            AdmitError::Closed => return,
        };
        self.emit_reject(503, method, None, cause);
        write_status(stream, "503 Service Unavailable").ok();
    }

    fn reject_502(&self, stream: &mut TcpStream, method: ProxyMethod, target: &TunnelTarget, msg: &str) {
        let cause = classify_open_error(self.transport.mode_tag(), msg);
        self.emit_reject(502, method, Some(target), cause);
        write_502_body(stream, msg).ok();
    }

    pub(super) fn is_expired(&self, client_id: u64) -> bool {
        let g = lock(&self.shared);
        if g.check_admit().is_err() {
            return true;
        }
        match g.auth_clients.get(&client_id) {
            Some(c) => c.expired || c.deadline.is_some_and(|dl| Instant::now() >= dl),
            None => true,
        }
    }
}
