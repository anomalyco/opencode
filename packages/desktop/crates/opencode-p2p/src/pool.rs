//! Connection pool (`P2pClient`) keyed by `(client_seed, server_pub, relays)` for `opencode-http/1`
//! with single-flight dial coalescing, automatic reconnect, and clean teardown.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::codec::PathInfo;
use crate::crypto::hex_encode;
use crate::endpoint::{P2pConn, P2pEndpoint};
use crate::error::{CloseReason, DEFAULT_RELAY_URL, HTTP_ALPN, P2pError};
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

impl P2pTarget {
    pub fn new(server_pub: [u8; 32], relays: Vec<String>, client_seed: [u8; 32]) -> Self {
        Self { server_pub, relays, client_seed }
    }

    pub fn server_pub_hex(&self) -> String {
        hex_encode(&self.server_pub)
    }

    fn effective_relays(&self) -> Vec<String> {
        if self.relays.is_empty() {
            vec![DEFAULT_RELAY_URL.to_owned()]
        } else {
            self.relays.clone()
        }
    }

    fn pool_key(&self) -> PoolKey {
        PoolKey {
            client_seed: self.client_seed,
            server_pub: self.server_pub,
            relays: self.effective_relays(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PoolKey {
    client_seed: [u8; 32],
    server_pub: [u8; 32],
    relays: Vec<String>,
}

enum Slot {
    Connecting(Arc<(Mutex<DialResult>, Condvar)>),
    Connected { endpoint: P2pEndpoint, conn: P2pConn },
}

enum DialResult {
    Pending,
    Ready(P2pConn),
    Failed(String),
}

/// Process-wide (or caller-owned) `opencode-http/1` connection pool keyed by
/// `(client_seed, server_pub, relays)`.
pub struct P2pClient {
    slots: Mutex<HashMap<PoolKey, Slot>>,
}

static SHARED_CLIENT: OnceLock<P2pClient> = OnceLock::new();

impl Default for P2pClient {
    fn default() -> Self {
        Self::new()
    }
}

impl P2pClient {
    pub fn new() -> Self {
        Self { slots: Mutex::new(HashMap::new()) }
    }

    /// Returns the shared process-wide `P2pClient` pool.
    pub fn shared() -> &'static Self {
        SHARED_CLIENT.get_or_init(Self::new)
    }

    /// Returns a live `opencode-http/1` [`P2pConn`] to `target`, coalescing concurrent dials and
    /// automatically reconnecting if a previously pooled connection closed.
    pub fn get_or_connect(&self, target: &P2pTarget, timeout: Duration) -> Result<P2pConn, P2pError> {
        let key = target.pool_key();
        let deadline = Instant::now() + timeout;

        loop {
            let waiter = {
                let mut map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
                match map.get(&key) {
                    Some(Slot::Connected { conn, .. }) if !conn.is_closed() => {
                        return Ok(conn.clone());
                    }
                    Some(Slot::Connecting(gate)) => Some(Arc::clone(gate)),
                    Some(Slot::Connected { .. }) | None => {
                        let gate = Arc::new((Mutex::new(DialResult::Pending), Condvar::new()));
                        map.insert(key.clone(), Slot::Connecting(Arc::clone(&gate)));
                        drop(map);
                        return self.dial_and_store(key, target, gate, deadline);
                    }
                }
            };

            if let Some(gate) = waiter {
                let (lock, cvar) = &*gate;
                let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    match &*st {
                        DialResult::Pending => {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                return Err(P2pError::Timeout("p2p connect"));
                            }
                            let (guard, _) =
                                cvar.wait_timeout(st, rem).unwrap_or_else(PoisonError::into_inner);
                            st = guard;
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
                self.invalidate_if_same(&target.pool_key(), &conn);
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
        let key = target.pool_key();
        let map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(map.get(&key), Some(Slot::Connected { conn, .. }) if !conn.is_closed())
    }

    /// Returns the active transport path and RTT for `target`, if currently connected.
    pub fn path_info(&self, target: &P2pTarget) -> Option<PathInfo> {
        let conn = {
            let key = target.pool_key();
            let map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(&key) {
                Some(Slot::Connected { conn, .. }) if !conn.is_closed() => Some(conn.clone()),
                _ => None,
            }
        }?;
        conn.path_info()
    }

    /// Cleanly disconnects and removes the pooled connection for `target`, if any.
    pub fn disconnect(&self, target: &P2pTarget) {
        let removed = {
            let mut map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            map.remove(&target.pool_key())
        };
        if let Some(Slot::Connected { conn, endpoint }) = removed {
            conn.abort(CloseReason::LocalClose);
            drop(conn);
            drop(endpoint);
        }
    }

    /// Cleanly aborts and removes every pooled connection.
    pub fn close_all(&self) {
        let drained: Vec<Slot> = {
            let mut map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            map.drain().map(|(_, v)| v).collect()
        };
        for slot in drained {
            if let Slot::Connected { conn, endpoint } = slot {
                conn.abort(CloseReason::Shutdown);
                drop(conn);
                drop(endpoint);
            }
        }
    }

    fn invalidate_if_same(&self, key: &PoolKey, stale: &P2pConn) {
        let mut map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let should_remove = matches!(
            map.get(key),
            Some(Slot::Connected { conn, .. }) if conn.is_closed() || stale.is_closed()
        );
        if should_remove {
            map.remove(key);
        }
    }

    fn dial_and_store(
        &self,
        key: PoolKey,
        target: &P2pTarget,
        gate: Arc<(Mutex<DialResult>, Condvar)>,
        deadline: Instant,
    ) -> Result<P2pConn, P2pError> {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            self.finish_dial_err(&key, &gate, "p2p connect timed out");
            return Err(P2pError::Timeout("p2p connect"));
        }
        let relays = target.effective_relays();
        let res = P2pEndpoint::bind(target.client_seed, relays, None)
            .and_then(|ep| ep.connect(target.server_pub, HTTP_ALPN, rem).map(|c| (ep, c)));

        match res {
            Ok((endpoint, conn)) => {
                {
                    let mut map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
                    map.insert(key, Slot::Connected { endpoint, conn: conn.clone() });
                }
                let (lock, cvar) = &*gate;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) = DialResult::Ready(conn.clone());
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
        key: &PoolKey,
        gate: &Arc<(Mutex<DialResult>, Condvar)>,
        message: &str,
    ) {
        {
            let mut map = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(map.get(key), Some(Slot::Connecting(g)) if Arc::ptr_eq(g, gate)) {
                map.remove(key);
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