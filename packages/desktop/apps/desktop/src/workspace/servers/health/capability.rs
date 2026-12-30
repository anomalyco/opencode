//! The native `/api/info` health probe, and the `capabilities.commandContext` every probe's
//! answer keeps in its server's health slot.

use opencode_kit::servers::ServerKey;
use opencode_servers::health::{self, Event, ProbeResult};
use rune::Tx;

use super::{HEALTH, ServerRuntimeHost, dispatch};

/// Whether server `key`'s latest `/api/info` answer confirmed `capabilities.commandContext`.
pub(crate) fn command_context(key: &ServerKey) -> bool {
    HEALTH.with_borrow(|h| health::command_context(h.state.get(h.resolve(key))))
}

/// Whether server `key`'s last probe failed with none in flight since.
pub(crate) fn probe_failed(key: &ServerKey) -> bool {
    HEALTH.with_borrow(|h| {
        matches!(
            h.state.get(h.resolve(key)),
            Some(health::Slot::Settled { result: ProbeResult::Unreachable | ProbeResult::Unauthorized, .. })
        )
    })
}

/// Server `key`'s event stream came back: asks `/api/info` again past any cached answer, since
/// the probe a drop started can still have reached the server that went away.
pub(in super::super) fn reconnected_host(host: &dyn ServerRuntimeHost, key: &ServerKey, tx: &mut Tx) {
    if !host.is_live() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    HEALTH.with_borrow_mut(|h| {
        if let Some(auth) = h.conns.get(key).and_then(|c| c.credentials().auth) {
            h.recent.remove(&auth);
        }
    });
    #[cfg(target_arch = "wasm32")]
    let key = &HEALTH.with_borrow(|h| {
        let key = h.resolve(key);
        if let Some(server) = h.conns.get(key).and_then(super::super::registry::server_for) {
            opencode_kit::client::web::forget_cached_info(&server);
        }
        key.clone()
    });
    dispatch(host, Event::Reconnected(key.clone()), tx);
}

#[cfg(not(target_arch = "wasm32"))]
pub(in super::super) fn probe_http(server: &opencode_kit::client::Server, conn: &opencode_servers::ServerConn) -> (ProbeResult, Option<u32>) {
    if let Some(http) = conn.http().filter(|_| !conn.builtin()) {
        return (
            opencode_kit::async_task::block_on_fast(opencode_kit::servers::probe::probe_with(
                http,
                super::HEALTH_PROBE_TIMEOUT,
                opencode_kit::servers::probe::PROBE_RETRIES,
                opencode_kit::servers::probe::PROBE_RETRY_DELAY,
            )),
            None,
        );
    }
    // Sidecar carries its resolved Basic auth header on `server`, so probe with the same
    // 2-retry / 100 ms linear backoff policy on transport errors as `checkServerHealth`.
    let deadline = rune::time::Instant::now() + super::HEALTH_PROBE_TIMEOUT;
    let mut count = 0u32;
    loop {
        let remaining = deadline.saturating_duration_since(rune::time::Instant::now());
        if remaining.is_zero() {
            return (ProbeResult::Unreachable, None);
        }
        match opencode_kit::async_task::block_on_fast(server.get_within("/api/info", remaining)) {
            Ok(v) => match opencode_kit::servers::probe::ServerInfo::from_json(&v) {
                Some(info) => {
                    let pid = info.pid.and_then(|p| u32::try_from(p).ok());
                    return (info.into_healthy(), pid);
                }
                None => return (ProbeResult::Unreachable, None),
            },
            Err(e) if matches!(e.status(), Some(401 | 403)) => return (ProbeResult::Unauthorized, None),
            Err(e) if count < opencode_kit::servers::probe::PROBE_RETRIES
                && matches!(e.kind, opencode_kit::wire_error::WireKind::Unreachable(_) | opencode_kit::wire_error::WireKind::Dropped(_) | opencode_kit::wire_error::WireKind::Tls(_)) =>
            {
                count += 1;
                let wait = opencode_kit::servers::probe::PROBE_RETRY_DELAY * count;
                if rune::time::Instant::now() + wait >= deadline {
                    return (ProbeResult::Unreachable, None);
                }
                rune::task::sleep(wait);
            }
            Err(_) => return (ProbeResult::Unreachable, None),
        }
    }
}
