//! Untracked O(1) idle gate helpers and explicit [`BrowserDormancy`] certificate for
//! `"browser.poll"` (`SKIP_BROWSER_IDLE`) and `"browser_rpc.poll"` (`SKIP_BROWSER_RPC_QUIET`).
//!
//! When the embedded browser engine is disconnected and zero browser tabs exist, certifies
//! dormancy on `(browser_ver, embeds_ver, pdf_ver, prompts_ver, status_seq, host_inbox_mail_seq,
//! store_gen, settings_ver, settings_open)` so steady frames bypass duplicate `Instant::now()`,
//! `host.quiet_snapshot()`, and `try_recv()` calls while waking in `0 ms` on any browser event.

#![forbid(unsafe_code)]

use super::host::TickCadenceHost;
#[cfg(not(target_arch = "wasm32"))]
use super::host::{BrowserProbeMode, BrowserProbeOutcome};

/// Exact O(1) key certifying disconnected, zero-tab browser dormancy.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct BrowserDormancyKey {
    pub browser_ver: (u64, u64),
    pub embeds_ver: u64,
    pub pdf_ver: u64,
    pub mcp_apps_ver: u64,
    pub prompts_ver: u64,
    pub status_seq: u64,
    pub host_inbox_mail_seq: u64,
    pub store_gen: u64,
    pub settings_ver: u64,
    pub settings_open: bool,
}

/// Explicit dormancy state machine for disconnected, zero-tab browser fast paths.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowserDormancy {
    #[default]
    Active,
    #[cfg(not(target_arch = "wasm32"))]
    Dormant {
        key: BrowserDormancyKey,
    },
}

#[derive(Clone, Copy)]
pub enum BrowserDormancyEvent {
    #[cfg(not(target_arch = "wasm32"))]
    CertifyDormant(BrowserDormancyKey),
    MarkActive,
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn step_browser_dormancy(state: &mut BrowserDormancy, event: BrowserDormancyEvent) {
    *state = match event {
        BrowserDormancyEvent::CertifyDormant(key) => BrowserDormancy::Dormant { key },
        BrowserDormancyEvent::MarkActive => BrowserDormancy::Active,
    };
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn step_browser_dormancy(_: &mut BrowserDormancy, _: BrowserDormancyEvent) {}

/// Evaluates `"browser.poll"` activity and updates [`BrowserDormancy`], returning
/// `(browser_active, browser_dormant_certified)`. On a certified dormant hit, the host skips
/// `Instant::now()`, `host.quiet_snapshot()`, and `try_recv()` completely.
#[cfg(not(target_arch = "wasm32"))]
pub fn probe(
    host: &dyn TickCadenceHost,
    now_clock: f64,
    host_inbox_mail_seq: u64,
    dormancy: &mut BrowserDormancy,
) -> (bool, bool) {
    let cached_key = match *dormancy {
        BrowserDormancy::Dormant { key } => Some(key),
        BrowserDormancy::Active => None,
    };
    match host.probe_browser(
        now_clock,
        BrowserProbeMode::Dormancy {
            host_inbox_mail_seq,
            cached_key,
        },
    ) {
        BrowserProbeOutcome::DormantHit => (false, true),
        BrowserProbeOutcome::CertifyDormant(key) => {
            step_browser_dormancy(dormancy, BrowserDormancyEvent::CertifyDormant(key));
            (false, true)
        }
        BrowserProbeOutcome::Active => {
            step_browser_dormancy(dormancy, BrowserDormancyEvent::MarkActive);
            (true, false)
        }
        BrowserProbeOutcome::InactiveUncertified => {
            step_browser_dormancy(dormancy, BrowserDormancyEvent::MarkActive);
            (false, false)
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn probe(
    _: &dyn TickCadenceHost,
    _: f64,
    _: u64,
    _: &mut BrowserDormancy,
) -> (bool, bool) {
    (false, false)
}

/// Cheap O(1) post-tick check for whether `"browser.poll"` became active while skipped.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_active(host: &dyn TickCadenceHost, now_clock: f64) -> bool {
    matches!(
        host.probe_browser(now_clock, BrowserProbeMode::ActiveOnly),
        BrowserProbeOutcome::Active
    )
}

#[cfg(target_arch = "wasm32")]
pub fn is_active(_: &dyn TickCadenceHost, _: f64) -> bool {
    false
}
