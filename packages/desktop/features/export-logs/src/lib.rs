//! Export Logs (`Help › Export Logs…`): writes a strictly anonymized `opencode-debug-<UTC>.zip`
//! into Downloads containing always-on structured diagnostics (`perf.json`, `system.json`,
//! `settings.json`, `plugins.json`, `servers.json`, `browser.json`, `crash.json`,
//! `updater.json`), redacted last-24h logs (`desktop/`, `server-N/`), allowlisted updater apply
//! logs (`updater/`), and `manifest.json`, then reveals the archive in the OS file manager with
//! toast feedback.
//!
//! On `wasm32`, log archive export is unavailable, so the crate compiles as an empty
//! `#![forbid(unsafe_code)]` module with no native dependencies.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod archive;
#[cfg(not(target_arch = "wasm32"))]
mod crash;
#[cfg(not(target_arch = "wasm32"))]
mod diagnostics;
#[cfg(not(target_arch = "wasm32"))]
pub mod host;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
mod perf_export;
#[cfg(all(not(target_arch = "wasm32"), not(feature = "perf-monitor")))]
mod perf_export {
    pub(super) fn pacing_str(pacing: rune::Pacing) -> String {
        match pacing {
            rune::Pacing::Idle => "idle".to_owned(),
            rune::Pacing::DisplayLink => "display_link".to_owned(),
            rune::Pacing::Unpaced => "unpaced".to_owned(),
            rune::Pacing::Vsync => "vsync".to_owned(),
            rune::Pacing::Failed(code) => format!("failed({code})"),
            _ => "other".to_owned(),
        }
    }
}
#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
mod perf_v1;
#[cfg(all(not(target_arch = "wasm32"), not(feature = "perf-monitor")))]
mod perf_v1 {
    use serde_json::{Value, json};

    use super::host::{BuildInfo, ExportLogsHost, WindowSnapshot};

    pub(super) fn build_perf_pair(
        _host: &dyn ExportLogsHost,
        _iso: &str,
        _build: BuildInfo,
        _window: &WindowSnapshot,
    ) -> (Value, Value) {
        (json!({ "available": false }), json!({ "available": false }))
    }
}
#[cfg(not(target_arch = "wasm32"))]
mod redact;
#[cfg(not(target_arch = "wasm32"))]
mod trace_sanitize;
#[cfg(not(target_arch = "wasm32"))]
mod updater;
#[cfg(not(target_arch = "wasm32"))]
mod window;
#[cfg(not(target_arch = "wasm32"))]
mod zip;

#[cfg(not(target_arch = "wasm32"))]
pub use diagnostics::sanitize_safe_id;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{ExportLogs, poll, start};
