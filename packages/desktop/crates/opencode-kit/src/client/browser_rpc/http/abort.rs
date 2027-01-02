use std::sync::{Arc, Mutex, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AgentKey {
    pub is_loopback: bool,
    pub is_http: bool,
    pub is_p2p: bool,
    pub reuse: bool,
}

#[cfg(not(target_arch = "wasm32"))]
type AbortWake = Box<dyn FnOnce() + Send>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Active {
        key: AgentKey,
        agent: ureq::Agent,
    },
    Aborted,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct AbortInner {
    state: AbortState,
    next_token: u64,
    waiters: Vec<(u64, AbortWake)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl AbortInner {
    fn is_aborted(&self) -> bool {
        matches!(self.state, AbortState::Aborted)
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Aborted,
}

#[cfg(target_arch = "wasm32")]
impl AbortState {
    fn is_aborted(&self) -> bool {
        matches!(self, Self::Aborted)
    }
}

/// RAII lease removing a waiter registered via [`AbortHandle::register_waiter`].
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::client::browser_rpc) struct AbortWaitLease {
    inner: Arc<Mutex<AbortInner>>,
    token: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AbortWaitLease {
    fn drop(&mut self) {
        let removed = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            g.waiters
                .iter()
                .position(|(t, _)| *t == self.token)
                .map(|pos| g.waiters.swap_remove(pos))
        };
        drop(removed);
    }
}

/// Cancellation handle for one held `attach` or `tunnel.{open,read,write}` HTTP exchange.
///
/// For `reuse = true` calls, retains the single-socket keep-alive `ureq::Agent` across sequential
/// requests on the same handle so legacy tunnel RPCs avoid paying a fresh TCP/TLS handshake per
/// chunk while `abort()` still tears down the exact owning agent immediately.
#[derive(Clone, Default)]
pub struct AbortHandle {
    #[cfg(not(target_arch = "wasm32"))]
    inner: Arc<Mutex<AbortInner>>,
    #[cfg(target_arch = "wasm32")]
    inner: Arc<Mutex<AbortState>>,
}

impl AbortHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_aborted(&self) -> bool {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).is_aborted()
    }

    /// Cancels any in-flight or idle kept-alive request immediately via `ureq::Agent::shutdown`,
    /// interrupting blocked socket I/O on HTTP, HTTPS, or proxied connections and waking any
    /// registered waiters after releasing this handle's lock.
    pub fn abort(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        let (agent, waiters) = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let agent = match std::mem::replace(&mut g.state, AbortState::Aborted) {
                AbortState::Active { agent, .. } => Some(agent),
                AbortState::Armed | AbortState::Aborted => None,
            };
            let waiters = std::mem::take(&mut g.waiters);
            (agent, waiters)
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(a) = agent {
                a.shutdown();
            }
            for (_, wake) in waiters {
                wake();
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            *self.inner.lock().unwrap_or_else(PoisonError::into_inner) = AbortState::Aborted;
        }
    }

    /// Registers `wake` to fire once when [`Self::abort`] runs (always after releasing `self.inner`,
    /// so waiters using `Condvar` may acquire their own mutex inside `wake` without deadlock).
    /// Returns `None` without calling `wake` if already aborted.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::client::browser_rpc) fn register_waiter(
        &self,
        wake: impl FnOnce() + Send + 'static,
    ) -> Option<AbortWaitLease> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_aborted() {
            return None;
        }
        let token = g.next_token;
        g.next_token = g.next_token.wrapping_add(1);
        g.waiters.push((token, Box::new(wake)));
        Some(AbortWaitLease { inner: Arc::clone(&self.inner), token })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn acquire_agent(
        &self,
        key: AgentKey,
        build: impl FnOnce() -> ureq::Agent,
    ) -> Option<ureq::Agent> {
        {
            let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match &g.state {
                AbortState::Aborted => return None,
                AbortState::Active { key: cur, agent } if *cur == key && key.reuse => {
                    return Some(agent.clone());
                }
                AbortState::Active { .. } | AbortState::Armed => {}
            }
        }
        let fresh = build();
        let (out, replaced) = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match &g.state {
                AbortState::Aborted => (None, Some(fresh)),
                AbortState::Active { key: cur, agent } if *cur == key && key.reuse => {
                    (Some(agent.clone()), Some(fresh))
                }
                AbortState::Active { .. } | AbortState::Armed => {
                    let prev = std::mem::replace(
                        &mut g.state,
                        AbortState::Active {
                            key,
                            agent: fresh.clone(),
                        },
                    );
                    let old = match prev {
                        AbortState::Active { agent, .. } => Some(agent),
                        AbortState::Armed | AbortState::Aborted => None,
                    };
                    (Some(fresh), old)
                }
            }
        };
        if let Some(a) = replaced {
            a.shutdown();
        }
        out
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn clear_agent(&self) {
        let dropped = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(g.state, AbortState::Active { .. }) {
                Some(std::mem::replace(&mut g.state, AbortState::Armed))
            } else {
                None
            }
        };
        drop(dropped);
    }
}

impl std::fmt::Debug for AbortHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortHandle").finish_non_exhaustive()
    }
}
