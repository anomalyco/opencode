use std::sync::{Arc, Mutex, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Registered(ureq::Agent),
    Aborted,
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
enum AbortState {
    #[default]
    Armed,
    Aborted,
}

/// Cancellation handle for one held `attach` or `tunnel.read` HTTP exchange.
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

    /// Cancels the in-flight request immediately via `ureq::Agent::shutdown`, interrupting any
    /// blocked socket I/O on HTTP, HTTPS, or proxied connections.
    pub fn abort(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        let agent = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match std::mem::replace(&mut *g, AbortState::Aborted) {
                AbortState::Registered(agent) => Some(agent),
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
    pub(super) fn register_agent(&self, agent: &ureq::Agent) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*g, AbortState::Aborted) {
            return false;
        }
        *g = AbortState::Registered(agent.clone());
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn clear_agent(&self) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*g, AbortState::Registered(_)) {
            *g = AbortState::Armed;
        }
    }
}

impl std::fmt::Debug for AbortHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortHandle").finish_non_exhaustive()
    }
}
