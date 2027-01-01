//! Connection pool (`P2pClient`) sharing ONE [`P2pEndpoint`] (and relay login) per `client_seed`
//! across all paired servers and four-word pairing sessions, merging relay URLs as new servers
//! join and automatically replacing an endpoint if its signaling session enters a fatal state.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::codec::PathInfo;
use crate::crypto::hex_encode;
use crate::endpoint::{P2pConn, P2pEndpoint};
use crate::error::{CloseReason, DEFAULT_RELAY_URL, HTTP_ALPN, P2pError};
use crate::pair::{EnrolledServer, pair_on_endpoint};
use crate::stream::P2pStream;

/// Remote server coordinates + client identity seed for an `opencode-http/1` P2P connection.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct P2pTarget {
    pub server_pub: [u8; 32],
    pub relays: Vec<String>,
    pub client_seed: [u8; 32],
}

impl std::fmt::Debug for P2pTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("P2pTarget")
            .field("server_pub", &hex_encode(&self.server_pub))
            .field("relays", &self.relays)
            .field("client_seed", &"[REDACTED]")
            .finish()
    }
}

pub(crate) fn normalize_relays(relays: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in relays {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|u| u == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    if out.is_empty() {
        out.push(DEFAULT_RELAY_URL.to_owned());
    }
    out
}

impl P2pTarget {
    pub fn new(server_pub: [u8; 32], relays: Vec<String>, client_seed: [u8; 32]) -> Self {
        Self { server_pub, relays, client_seed }
    }

    pub fn server_pub_hex(&self) -> String {
        hex_encode(&self.server_pub)
    }

    fn conn_key(&self) -> ConnKey {
        ConnKey { client_seed: self.client_seed, server_pub: self.server_pub }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ConnKey {
    client_seed: [u8; 32],
    server_pub: [u8; 32],
}

enum EndpointSlot {
    Binding(Arc<(Mutex<EndpointBindResult>, Condvar)>),
    Ready(P2pEndpoint),
}

enum EndpointBindResult {
    Pending,
    Ready(P2pEndpoint),
    Failed(String),
}

enum ConnSlot {
    Connecting(Arc<(Mutex<DialResult>, Condvar)>),
    Connected(P2pConn),
}

enum DialResult {
    Pending,
    Ready(P2pConn),
    Failed(String),
}

#[derive(Default)]
struct PoolState {
    /// Strictly one shared `P2pEndpoint` per `client_seed` so two endpoints never log into the
    /// same signaling relay with identical credentials (`duplicate_login`).
    endpoints: HashMap<[u8; 32], EndpointSlot>,
    conns: HashMap<ConnKey, ConnSlot>,
}

/// Process-wide (or caller-owned) `opencode-http/1` connection pool.
///
/// Shares strictly one [`P2pEndpoint`] (and relay WebSocket login) per `client_seed`, merging newly
/// requested relay URLs into the running endpoint and replacing it automatically if its signaling
/// client enters a fatal state.
pub struct P2pClient {
    state: Mutex<PoolState>,
}

static SHARED_CLIENT: OnceLock<P2pClient> = OnceLock::new();

impl Default for P2pClient {
    fn default() -> Self {
        Self::new()
    }
}

impl P2pClient {
    pub fn new() -> Self {
        Self { state: Mutex::new(PoolState::default()) }
    }

    /// Returns the shared process-wide `P2pClient` pool.
    pub fn shared() -> &'static Self {
        SHARED_CLIENT.get_or_init(Self::new)
    }

    /// Pairs a new server using four words on the shared [`P2pEndpoint`] for `client_seed` so
    /// already-connected servers stay connected with zero `duplicate_login` disconnects.
    pub fn pair_with_words(
        &self,
        code: &str,
        relays: &[String],
        client_seed: &[u8; 32],
        role: &str,
        name: &str,
        platform: &str,
    ) -> Result<EnrolledServer, P2pError> {
        let normalized = normalize_relays(relays);
        let (ep, existed) = self.get_or_bind_endpoint(*client_seed, normalized.clone())?;
        let res = pair_on_endpoint(&ep, code, &normalized, client_seed, role, name, platform);
        if !ep.is_usable() {
            self.evict_unusable_endpoint(client_seed, &ep);
        } else if res.is_err() && !existed {
            self.drop_endpoint_if_unused(client_seed);
        }
        res
    }

    /// Returns a live `opencode-http/1` [`P2pConn`] to `target`, coalescing concurrent dials and
    /// automatically reconnecting if a previously pooled connection closed.
    pub fn get_or_connect(&self, target: &P2pTarget, timeout: Duration) -> Result<P2pConn, P2pError> {
        let key = target.conn_key();
        let deadline = Instant::now() + timeout;

        loop {
            let waiter = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                match st.conns.get(&key) {
                    Some(ConnSlot::Connected(conn)) if !conn.is_closed() => {
                        return Ok(conn.clone());
                    }
                    Some(ConnSlot::Connecting(gate)) => Some(Arc::clone(gate)),
                    Some(ConnSlot::Connected(_)) | None => {
                        let gate = Arc::new((Mutex::new(DialResult::Pending), Condvar::new()));
                        st.conns.insert(key.clone(), ConnSlot::Connecting(Arc::clone(&gate)));
                        drop(st);
                        return self.dial_and_store(key, target, gate, deadline);
                    }
                }
            };

            if let Some(gate) = waiter {
                let (lock, cvar) = &*gate;
                let mut res = lock.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    match &*res {
                        DialResult::Pending => {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                return Err(P2pError::Timeout("p2p connect"));
                            }
                            let (guard, _) =
                                cvar.wait_timeout(res, rem).unwrap_or_else(PoisonError::into_inner);
                            res = guard;
                        }
                        DialResult::Ready(conn) if !conn.is_closed() => return Ok(conn.clone()),
                        DialResult::Ready(_) => break,
                        DialResult::Failed(msg) => return Err(P2pError::ConnectFailed(msg.clone())),
                    }
                }
            }
        }
    }

    /// Opens a fresh `opencode-http/1` bidirectional [`P2pStream`] to `target`, automatically
    /// reconnecting once if the cached connection closed right before `open_stream`.
    pub fn open_http_stream(
        &self,
        target: &P2pTarget,
        timeout: Duration,
    ) -> Result<P2pStream, P2pError> {
        let deadline = Instant::now() + timeout;
        let conn = self.get_or_connect(target, timeout)?;
        match conn.open_stream() {
            Ok(stream) => Ok(stream),
            Err(P2pError::Closed { .. }) => {
                self.invalidate_if_same(&target.conn_key(), &conn);
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err(P2pError::Timeout("p2p open_stream"));
                }
                let fresh = self.get_or_connect(target, rem)?;
                fresh.open_stream()
            }
            Err(err) => Err(err),
        }
    }

    /// Returns whether `target` currently has a live pooled connection.
    pub fn is_connected(&self, target: &P2pTarget) -> bool {
        let key = target.conn_key();
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(st.conns.get(&key), Some(ConnSlot::Connected(conn)) if !conn.is_closed())
    }

    /// Returns the active transport path and RTT for `target`, if currently connected.
    pub fn path_info(&self, target: &P2pTarget) -> Option<PathInfo> {
        let conn = {
            let key = target.conn_key();
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match st.conns.get(&key) {
                Some(ConnSlot::Connected(conn)) if !conn.is_closed() => Some(conn.clone()),
                _ => None,
            }
        }?;
        conn.path_info()
    }

    /// Cleanly disconnects and removes the pooled connection for `target`, shutting down the
    /// underlying endpoint only if no other servers remain on `client_seed`.
    pub fn disconnect(&self, target: &P2pTarget) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.conns.remove(&target.conn_key())
        };
        if let Some(ConnSlot::Connected(conn)) = removed {
            conn.abort(CloseReason::LocalClose);
            drop(conn);
        }
        self.drop_endpoint_if_unused(&target.client_seed);
    }

    /// Cleanly aborts and removes every pooled connection and shuts down all endpoints.
    pub fn close_all(&self) {
        let (conns, endpoints): (Vec<ConnSlot>, Vec<EndpointSlot>) = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            (
                st.conns.drain().map(|(_, v)| v).collect(),
                st.endpoints.drain().map(|(_, v)| v).collect(),
            )
        };
        for slot in conns {
            if let ConnSlot::Connected(conn) = slot {
                conn.abort(CloseReason::Shutdown);
                drop(conn);
            }
        }
        for slot in endpoints {
            if let EndpointSlot::Ready(ep) = slot {
                ep.shutdown_wait(Duration::from_millis(200));
                drop(ep);
            }
        }
    }

    fn get_or_bind_endpoint(
        &self,
        client_seed: [u8; 32],
        relays: Vec<String>,
    ) -> Result<(P2pEndpoint, bool), P2pError> {
        loop {
            let mut dead_ep = None;
            let waiter = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                match st.endpoints.get(&client_seed) {
                    Some(EndpointSlot::Ready(ep)) if ep.is_usable() => {
                        let ep = ep.clone();
                        drop(st);
                        ep.add_relays(&relays);
                        return Ok((ep, true));
                    }
                    Some(EndpointSlot::Binding(gate)) => Some(Arc::clone(gate)),
                    Some(EndpointSlot::Ready(_)) | None => {
                        if let Some(EndpointSlot::Ready(prev)) = st.endpoints.remove(&client_seed) {
                            dead_ep = Some(prev);
                        }
                        let gate =
                            Arc::new((Mutex::new(EndpointBindResult::Pending), Condvar::new()));
                        st.endpoints
                            .insert(client_seed, EndpointSlot::Binding(Arc::clone(&gate)));
                        drop(st);
                        if let Some(prev) = dead_ep {
                            prev.shutdown_wait(Duration::from_millis(200));
                            drop(prev);
                        }
                        return self
                            .bind_endpoint_and_store(client_seed, relays, gate)
                            .map(|ep| (ep, false));
                    }
                }
            };

            if let Some(gate) = waiter {
                let (lock, cvar) = &*gate;
                let mut res = lock.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    match &*res {
                        EndpointBindResult::Pending => {
                            res = cvar.wait(res).unwrap_or_else(PoisonError::into_inner);
                        }
                        EndpointBindResult::Ready(ep) if ep.is_usable() => {
                            let ep = ep.clone();
                            drop(res);
                            ep.add_relays(&relays);
                            return Ok((ep, true));
                        }
                        EndpointBindResult::Ready(_) => break,
                        EndpointBindResult::Failed(msg) => {
                            return Err(P2pError::ConnectFailed(msg.clone()));
                        }
                    }
                }
            }
        }
    }

    fn bind_endpoint_and_store(
        &self,
        client_seed: [u8; 32],
        relays: Vec<String>,
        gate: Arc<(Mutex<EndpointBindResult>, Condvar)>,
    ) -> Result<P2pEndpoint, P2pError> {
        match P2pEndpoint::bind(client_seed, relays, None) {
            Ok(ep) => {
                {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.endpoints.insert(client_seed, EndpointSlot::Ready(ep.clone()));
                }
                let (lock, cvar) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                    EndpointBindResult::Ready(ep.clone());
                cvar.notify_all();
                Ok(ep)
            }
            Err(err) => {
                {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    if matches!(st.endpoints.get(&client_seed), Some(EndpointSlot::Binding(g)) if Arc::ptr_eq(g, &gate)) {
                        st.endpoints.remove(&client_seed);
                    }
                }
                let (lock, cvar) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                    EndpointBindResult::Failed(err.to_string());
                cvar.notify_all();
                Err(err)
            }
        }
    }

    fn evict_unusable_endpoint(&self, client_seed: &[u8; 32], failed: &P2pEndpoint) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let matches = matches!(
                st.endpoints.get(client_seed),
                Some(EndpointSlot::Ready(ep)) if ep.same_endpoint(failed)
            );
            if matches { st.endpoints.remove(client_seed) } else { None }
        };
        if let Some(EndpointSlot::Ready(ep)) = removed {
            ep.shutdown_wait(Duration::from_millis(200));
            drop(ep);
        }
    }

    fn drop_endpoint_if_unused(&self, client_seed: &[u8; 32]) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let has_conns = st.conns.keys().any(|ck| ck.client_seed == *client_seed);
            if !has_conns { st.endpoints.remove(client_seed) } else { None }
        };
        if let Some(EndpointSlot::Ready(ep)) = removed {
            ep.shutdown_wait(Duration::from_millis(200));
            drop(ep);
        }
    }

    fn invalidate_if_same(&self, key: &ConnKey, stale: &P2pConn) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let should_remove = matches!(
            st.conns.get(key),
            Some(ConnSlot::Connected(conn)) if conn.is_closed() || stale.is_closed()
        );
        if should_remove {
            st.conns.remove(key);
        }
    }

    fn dial_and_store(
        &self,
        key: ConnKey,
        target: &P2pTarget,
        gate: Arc<(Mutex<DialResult>, Condvar)>,
        deadline: Instant,
    ) -> Result<P2pConn, P2pError> {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            self.finish_dial_err(&key, &gate, "p2p connect timed out");
            return Err(P2pError::Timeout("p2p connect"));
        }
        let relays = normalize_relays(&target.relays);
        let (ep, _) = match self.get_or_bind_endpoint(target.client_seed, relays) {
            Ok(pair) => pair,
            Err(err) => {
                self.finish_dial_err(&key, &gate, &err.to_string());
                return Err(err);
            }
        };
        let res = ep.connect(target.server_pub, HTTP_ALPN, rem);
        if !ep.is_usable() {
            self.evict_unusable_endpoint(&target.client_seed, &ep);
        }

        match res {
            Ok(conn) => {
                {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.conns.insert(key, ConnSlot::Connected(conn.clone()));
                }
                let (lock, cvar) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                    DialResult::Ready(conn.clone());
                cvar.notify_all();
                Ok(conn)
            }
            Err(err) => {
                self.finish_dial_err(&key, &gate, &err.to_string());
                Err(err)
            }
        }
    }

    fn finish_dial_err(
        &self,
        key: &ConnKey,
        gate: &Arc<(Mutex<DialResult>, Condvar)>,
        message: &str,
    ) {
        {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(st.conns.get(key), Some(ConnSlot::Connecting(g)) if Arc::ptr_eq(g, gate)) {
                st.conns.remove(key);
            }
        }
        let (lock, cvar) = &**gate;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) =
            DialResult::Failed(message.to_owned());
        cvar.notify_all();
    }
}

impl Drop for P2pClient {
    fn drop(&mut self) {
        self.close_all();
    }
}