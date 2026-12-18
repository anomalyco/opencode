use std::sync::{Arc, Mutex, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AgentKey {
    pub is_loopback: bool,
    pub is_http: bool,
    pub reuse: bool,
}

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

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Aborted,
}

/// Cancellation handle for one held `attach` or `tunnel.{open,read,write}` HTTP exchange.
///
/// For `reuse = true` calls, retains the single-socket keep-alive `ureq::Agent` across sequential
/// requests on the same handle so legacy tunnel RPCs avoid paying a fresh TCP/TLS handshake per
/// chunk while `abort()` still tears down the exact owning agent immediately.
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

    /// Cancels any in-flight or idle kept-alive request immediately via `ureq::Agent::shutdown`,
    /// interrupting blocked socket I/O on HTTP, HTTPS, or proxied connections.
    pub fn abort(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        let agent = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match std::mem::replace(&mut *g, AbortState::Aborted) {
                AbortState::Active { agent, .. } => Some(agent),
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
    pub(super) fn acquire_agent(
        &self,
        key: AgentKey,
        build: impl FnOnce() -> ureq::Agent,
    ) -> Option<ureq::Agent> {
        {
            let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match &*g {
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
            match &*g {
                AbortState::Aborted => (None, Some(fresh)),
                AbortState::Active { key: cur, agent } if *cur == key && key.reuse => {
                    (Some(agent.clone()), Some(fresh))
                }
                AbortState::Active { .. } | AbortState::Armed => {
                    let prev = std::mem::replace(
                        &mut *g,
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
            if matches!(*g, AbortState::Active { .. }) {
                Some(std::mem::replace(&mut *g, AbortState::Armed))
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
