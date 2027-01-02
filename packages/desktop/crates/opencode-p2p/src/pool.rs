//! Connection pool (`P2pClient`) managing shared [`P2pEndpoint`] instances per `client_seed`:
//! - Overlapping relay sets share one [`P2pEndpoint`] (merging additional failover relays) so two
//!   endpoints never log into the same relay with the same `client_seed` (`duplicate_login`).
//! - Disjoint custom relay sets bind separate [`P2pEndpoint`] instances so both relays remain
//!   connected simultaneously.
//! - Any endpoint whose signaling client enters `Fatal` / `Closed` is evicted and replaced on the
//!   next dial or pairing request.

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
    /// Hashed v2 32-byte `peer_id` of the remote server (from `p2p://<64-hex>`).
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

fn relays_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| x == y))
}

fn merge_relays(dst: &mut Vec<String>, src: &[String]) {
    for url in src {
        if !dst.iter().any(|u| u == url) {
            dst.push(url.clone());
        }
    }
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

struct EndpointEntry {
    relays: Vec<String>,
    slot: EndpointSlot,
    active_pairs: usize,
}

struct PairLease<'a> {
    client: &'a P2pClient,
    client_seed: [u8; 32],
    endpoint: P2pEndpoint,
}

impl Drop for PairLease<'_> {
    fn drop(&mut self) {
        let mut st = self.client.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entries) = st.endpoints.get_mut(&self.client_seed)
            && let Some(entry) = entries.iter_mut().find(|e| {
                matches!(&e.slot, EndpointSlot::Ready(ep) if ep.same_endpoint(&self.endpoint))
            })
        {
            entry.active_pairs = entry.active_pairs.saturating_sub(1);
        }
    }
}

enum EndpointBindResult {
    Pending,
    Ready(P2pEndpoint),
    Failed(String),
}

enum ConnSlot {
    Connecting(Arc<(Mutex<DialResult>, Condvar)>),
    Connected { conn: P2pConn, endpoint: P2pEndpoint },
}

enum DialResult {
    Pending,
    Ready(P2pConn),
    Closed { reason: CloseReason, retryable: bool },
    Failed(String),
}

#[derive(Default)]
struct PoolState {
    /// One `P2pEndpoint` per disjoint relay set under each `client_seed`: overlapping relay sets
    /// share a single endpoint (avoiding `duplicate_login`), while disjoint custom relays run
    /// concurrently on separate endpoints.
    endpoints: HashMap<[u8; 32], Vec<EndpointEntry>>,
    conns: HashMap<ConnKey, ConnSlot>,
}

/// Process-wide (or caller-owned) `opencode-http/1` connection pool.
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

    /// Pairs a new server using a 22-character pairing token, reusing any existing [`P2pEndpoint`]
    /// for `client_seed` with overlapping relays so already-connected servers stay connected with
    /// zero `duplicate_login` disconnects.
    pub fn pair_with_token(
        &self,
        code: &str,
        relays: &[String],
        client_seed: &[u8; 32],
        role: &str,
        name: &str,
        platform: &str,
    ) -> Result<EnrolledServer, P2pError> {
        let normalized = normalize_relays(relays);
        let (ep, existed) = self.get_or_bind_endpoint(*client_seed, normalized.clone(), true)?;
        let lease = PairLease { client: self, client_seed: *client_seed, endpoint: ep.clone() };
        let res = pair_on_endpoint(&ep, code, &normalized, role, name, platform);
        drop(lease);
        if !ep.is_usable() {
            self.evict_unusable_endpoint(client_seed, &ep);
        } else if res.is_err() && !existed {
            self.drop_endpoint_if_unused(client_seed, &ep);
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
                    Some(ConnSlot::Connected { conn, .. }) if !conn.is_closed() => {
                        return Ok(conn.clone());
                    }
                    Some(ConnSlot::Connecting(gate)) => Some(Arc::clone(gate)),
                    Some(ConnSlot::Connected { .. }) | None => {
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
                        DialResult::Closed { reason, retryable } => {
                            return Err(P2pError::Closed { reason: *reason, retryable: *retryable });
                        }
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
            Err(P2pError::Closed { reason, retryable }) => {
                self.invalidate_if_same(&target.conn_key(), &conn);
                if !retryable
                    || matches!(
                        reason,
                        CloseReason::Revoked
                            | CloseReason::PolicyDenied
                            | CloseReason::IdentityMismatch
                    )
                {
                    return Err(P2pError::Closed { reason, retryable });
                }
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
        matches!(st.conns.get(&key), Some(ConnSlot::Connected { conn, .. }) if !conn.is_closed())
    }

    /// Returns the active transport path and RTT for `target`, if currently connected.
    pub fn path_info(&self, target: &P2pTarget) -> Option<PathInfo> {
        let conn = {
            let key = target.conn_key();
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match st.conns.get(&key) {
                Some(ConnSlot::Connected { conn, .. }) if !conn.is_closed() => Some(conn.clone()),
                _ => None,
            }
        }?;
        conn.path_info()
    }

    /// Cleanly disconnects and removes the pooled connection (or cancels an in-flight dial) for
    /// `target`, shutting down its underlying endpoint only if no other servers remain on it.
    pub fn disconnect(&self, target: &P2pTarget) {
        let (removed, ready_eps) = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let removed = st.conns.remove(&target.conn_key());
            let ready_eps: Vec<P2pEndpoint> = if matches!(removed, Some(ConnSlot::Connecting(_))) {
                st.endpoints
                    .get(&target.client_seed)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| match &e.slot {
                        EndpointSlot::Ready(ep) => Some(ep.clone()),
                        EndpointSlot::Binding(_) => None,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            (removed, ready_eps)
        };
        match removed {
            Some(ConnSlot::Connected { conn, endpoint }) => {
                conn.abort(CloseReason::LocalClose);
                drop(conn);
                self.drop_endpoint_if_unused(&target.client_seed, &endpoint);
            }
            Some(ConnSlot::Connecting(gate)) => {
                let (lock, cvar) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                    DialResult::Closed { reason: CloseReason::LocalClose, retryable: false };
                cvar.notify_all();
                for ep in ready_eps {
                    ep.disconnect_peer(target.server_pub, HTTP_ALPN);
                    self.drop_endpoint_if_unused(&target.client_seed, &ep);
                }
            }
            None => {}
        }
    }

    /// Cleanly aborts and removes every pooled connection (including in-flight dials) and shuts
    /// down all endpoints.
    pub fn close_all(&self) {
        let (conns, endpoints): (Vec<ConnSlot>, Vec<EndpointEntry>) = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            (
                st.conns.drain().map(|(_, v)| v).collect(),
                st.endpoints.drain().flat_map(|(_, v)| v).collect(),
            )
        };
        for slot in conns {
            match slot {
                ConnSlot::Connected { conn, .. } => {
                    conn.abort(CloseReason::Shutdown);
                    drop(conn);
                }
                ConnSlot::Connecting(gate) => {
                    let (lock, cvar) = &*gate;
                    *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                        DialResult::Closed { reason: CloseReason::Shutdown, retryable: false };
                    cvar.notify_all();
                }
            }
        }
        for entry in endpoints {
            if let EndpointSlot::Ready(ep) = entry.slot {
                ep.shutdown_wait(Duration::from_millis(200));
                drop(ep);
            }
        }
    }

    fn get_or_bind_endpoint(
        &self,
        client_seed: [u8; 32],
        relays: Vec<String>,
        for_pair: bool,
    ) -> Result<(P2pEndpoint, bool), P2pError> {
        loop {
            let mut dead_eps = Vec::new();
            let waiter = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let entries = st.endpoints.entry(client_seed).or_default();
                let mut i = 0;
                while i < entries.len() {
                    if matches!(&entries[i].slot, EndpointSlot::Ready(ep) if !ep.is_usable()) {
                        if let EndpointSlot::Ready(ep) = entries.swap_remove(i).slot {
                            dead_eps.push(ep);
                        }
                    } else {
                        i += 1;
                    }
                }

                let overlap_idx = entries.iter().position(|e| relays_overlap(&e.relays, &relays));
                match overlap_idx {
                    Some(idx) => {
                        // Exclude relays owned by other live/binding endpoints for this
                        // `client_seed` so failover never triggers `duplicate_login`.
                        let safe_relays: Vec<String> = relays
                            .iter()
                            .filter(|url| {
                                !entries.iter().enumerate().any(|(j, other)| {
                                    j != idx && other.relays.iter().any(|u| u == *url)
                                })
                            })
                            .cloned()
                            .collect();
                        merge_relays(&mut entries[idx].relays, &safe_relays);
                        match &entries[idx].slot {
                            EndpointSlot::Ready(ep) => {
                                let ep = ep.clone();
                                if for_pair {
                                    entries[idx].active_pairs += 1;
                                }
                                drop(st);
                                for dead in dead_eps {
                                    dead.shutdown_wait(Duration::from_millis(200));
                                }
                                ep.add_relays(&safe_relays);
                                return Ok((ep, true));
                            }
                            EndpointSlot::Binding(gate) => Some((Arc::clone(gate), safe_relays)),
                        }
                    }
                    None => {
                        let gate =
                            Arc::new((Mutex::new(EndpointBindResult::Pending), Condvar::new()));
                        entries.push(EndpointEntry {
                            relays: relays.clone(),
                            slot: EndpointSlot::Binding(Arc::clone(&gate)),
                            active_pairs: usize::from(for_pair),
                        });
                        drop(st);
                        for dead in dead_eps {
                            dead.shutdown_wait(Duration::from_millis(200));
                        }
                        return self
                            .bind_endpoint_and_store(client_seed, relays, gate)
                            .map(|ep| (ep, false));
                    }
                }
            };

            for dead in dead_eps {
                dead.shutdown_wait(Duration::from_millis(200));
            }

            if let Some((gate, safe_relays)) = waiter {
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
                            if for_pair {
                                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                                let leased = st
                                    .endpoints
                                    .get_mut(&client_seed)
                                    .and_then(|entries| {
                                        entries.iter_mut().find(|e| {
                                            matches!(&e.slot, EndpointSlot::Ready(cur) if cur.same_endpoint(&ep))
                                        })
                                    })
                                    .map(|entry| entry.active_pairs += 1)
                                    .is_some();
                                if !leased {
                                    break;
                                }
                            }
                            ep.add_relays(&safe_relays);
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
                let merged_relays = {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    let entries = st.endpoints.entry(client_seed).or_default();
                    if let Some(entry) = entries.iter_mut().find(|e| {
                        matches!(&e.slot, EndpointSlot::Binding(g) if Arc::ptr_eq(g, &gate))
                    }) {
                        entry.slot = EndpointSlot::Ready(ep.clone());
                        Some(entry.relays.clone())
                    } else {
                        None
                    }
                };
                if let Some(all_relays) = merged_relays {
                    ep.add_relays(&all_relays);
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
                    if let Some(entries) = st.endpoints.get_mut(&client_seed) {
                        entries.retain(|e| {
                            !matches!(&e.slot, EndpointSlot::Binding(g) if Arc::ptr_eq(g, &gate))
                        });
                        if entries.is_empty() {
                            st.endpoints.remove(&client_seed);
                        }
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
            let mut found = None;
            if let Some(entries) = st.endpoints.get_mut(client_seed) {
                if let Some(pos) = entries.iter().position(|e| {
                    matches!(&e.slot, EndpointSlot::Ready(ep) if ep.same_endpoint(failed))
                }) && let EndpointSlot::Ready(ep) = entries.swap_remove(pos).slot
                {
                    found = Some(ep);
                }
                if entries.is_empty() {
                    st.endpoints.remove(client_seed);
                }
            }
            found
        };
        if let Some(ep) = removed {
            ep.shutdown_wait(Duration::from_millis(200));
            drop(ep);
        }
    }

    fn drop_endpoint_if_unused(&self, client_seed: &[u8; 32], target_ep: &P2pEndpoint) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let has_conns = st.conns.iter().any(|(key, slot)| match slot {
                ConnSlot::Connected { endpoint, .. } => endpoint.same_endpoint(target_ep),
                ConnSlot::Connecting(_) => &key.client_seed == client_seed,
            });
            let mut found = None;
            if !has_conns
                && let Some(entries) = st.endpoints.get_mut(client_seed)
            {
                if let Some(pos) = entries.iter().position(|e| {
                    e.active_pairs == 0
                        && matches!(&e.slot, EndpointSlot::Ready(ep) if ep.same_endpoint(target_ep))
                }) && let EndpointSlot::Ready(ep) = entries.swap_remove(pos).slot
                {
                    found = Some(ep);
                }
                if entries.is_empty() {
                    st.endpoints.remove(client_seed);
                }
            }
            found
        };
        if let Some(ep) = removed {
            ep.shutdown_wait(Duration::from_millis(200));
            drop(ep);
        }
    }

    fn invalidate_if_same(&self, key: &ConnKey, stale: &P2pConn) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let should_remove = matches!(
            st.conns.get(key),
            Some(ConnSlot::Connected { conn, .. }) if conn.same_conn(stale) || conn.is_closed()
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
            self.finish_dial_err(&key, &gate, DialResult::Failed("p2p connect timed out".into()));
            return Err(P2pError::Timeout("p2p connect"));
        }
        let relays = normalize_relays(&target.relays);
        let (ep, _) = match self.get_or_bind_endpoint(target.client_seed, relays, false) {
            Ok(pair) => pair,
            Err(err) => {
                self.finish_dial_err(&key, &gate, DialResult::Failed(err.to_string()));
                return Err(err);
            }
        };
        if !self.is_active_dial(&key, &gate) {
            self.drop_endpoint_if_unused(&target.client_seed, &ep);
            return Err(P2pError::Closed { reason: CloseReason::LocalClose, retryable: false });
        }
        let res = ep.connect(target.server_pub, HTTP_ALPN, rem);
        let evicted = !ep.is_usable();
        if evicted {
            self.evict_unusable_endpoint(&target.client_seed, &ep);
        }

        match res {
            Ok(conn) if evicted || conn.is_closed() => {
                let (reason, retryable) =
                    conn.close_reason().unwrap_or((CloseReason::Shutdown, true));
                conn.abort(CloseReason::Shutdown);
                drop(conn);
                self.finish_dial_err(&key, &gate, DialResult::Closed { reason, retryable });
                Err(P2pError::Closed { reason, retryable })
            }
            Ok(conn) => {
                let stored = {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    if matches!(st.conns.get(&key), Some(ConnSlot::Connecting(g)) if Arc::ptr_eq(g, &gate)) {
                        st.conns.insert(
                            key,
                            ConnSlot::Connected { conn: conn.clone(), endpoint: ep.clone() },
                        );
                        true
                    } else {
                        false
                    }
                };
                if !stored {
                    conn.abort(CloseReason::LocalClose);
                    drop(conn);
                    self.drop_endpoint_if_unused(&target.client_seed, &ep);
                    let (lock, cvar) = &*gate;
                    *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                        DialResult::Closed { reason: CloseReason::LocalClose, retryable: false };
                    cvar.notify_all();
                    return Err(P2pError::Closed {
                        reason: CloseReason::LocalClose,
                        retryable: false,
                    });
                }
                let (lock, cvar) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                    DialResult::Ready(conn.clone());
                cvar.notify_all();
                Ok(conn)
            }
            Err(err) => {
                let outcome = match &err {
                    P2pError::Closed { reason, retryable } => {
                        DialResult::Closed { reason: *reason, retryable: *retryable }
                    }
                    other => DialResult::Failed(other.to_string()),
                };
                self.finish_dial_err(&key, &gate, outcome);
                Err(err)
            }
        }
    }

    fn is_active_dial(&self, key: &ConnKey, gate: &Arc<(Mutex<DialResult>, Condvar)>) -> bool {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(st.conns.get(key), Some(ConnSlot::Connecting(g)) if Arc::ptr_eq(g, gate))
    }

    fn finish_dial_err(
        &self,
        key: &ConnKey,
        gate: &Arc<(Mutex<DialResult>, Condvar)>,
        outcome: DialResult,
    ) {
        {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(st.conns.get(key), Some(ConnSlot::Connecting(g)) if Arc::ptr_eq(g, gate)) {
                st.conns.remove(key);
            }
        }
        let (lock, cvar) = &**gate;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = outcome;
        cvar.notify_all();
    }
}

impl Drop for P2pClient {
    fn drop(&mut self) {
        self.close_all();
    }
}