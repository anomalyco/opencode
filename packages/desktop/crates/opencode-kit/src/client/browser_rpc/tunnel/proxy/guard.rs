//! Admission errors and the per-connection guard that moves a client from the unauthenticated
//! to the authenticated pool and releases its slot on drop.

use std::sync::Arc;

use super::{MAX_CONCURRENT_CONNS, ProxyCtx, lock};
use crate::client::browser_rpc::http::AbortHandle;

pub(super) struct ConnGuard {
    pub(super) ctx: Arc<ProxyCtx>,
    pub(super) client_id: u64,
    pub(super) authenticated: bool,
}

impl ConnGuard {
    pub(super) fn promote_authenticated(&mut self) -> Result<(), AdmitError> {
        let mut g = lock(&self.ctx.shared);
        g.check_admit()?;
        let Some(mut entry) = g.unauth_clients.remove(&self.client_id) else {
            return Err(AdmitError::Closed);
        };
        if entry.expired {
            return Err(AdmitError::Closed);
        }
        if g.auth_clients.len() >= MAX_CONCURRENT_CONNS {
            return Err(AdmitError::AtCapacity);
        }
        // Established authenticated tunnels and response streams have NO idle kill (matching
        // Official `proxy.ts`); watchdog only arms again on remote EOF (`arm_post_eof`).
        entry.deadline = None;
        g.auth_clients.insert(self.client_id, entry);
        self.authenticated = true;
        Ok(())
    }

    pub(super) fn track_abort(&mut self, abort: &AbortHandle) -> bool {
        let mut g = lock(&self.ctx.shared);
        if g.check_admit().is_ok()
            && let Some(entry) = g.client_mut(self.client_id)
            && !entry.expired
        {
            entry.aborts.push(abort.clone());
            return true;
        }
        abort.abort();
        false
    }

    pub(super) fn reset_aborts(&mut self) {
        let mut g = lock(&self.ctx.shared);
        if let Some(entry) = g.client_mut(self.client_id) {
            entry.aborts.clear();
        }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut g = lock(&self.ctx.shared);
        if self.authenticated { g.auth_clients.remove(&self.client_id); } else { g.unauth_clients.remove(&self.client_id); }
    }
}

pub(super) enum AdmitError {
    Closed,
    AtCapacity,
    Suspended,
}
