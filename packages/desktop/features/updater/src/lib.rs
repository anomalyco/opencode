//! Thin OpenCode desktop updater host adapter over `rune-update`.
//!
//! Keeps OpenCode's per-window `Lifecycle::WaitingProfile` lease gate, `QuitRequester`
//! integration (`AppHandle::request_quit_then(QuitReason::Update, ...)`), distinct
//! `handoff_quit()` vs `installs_on_quit()` teardown latches, and dormant-VM-safe `revision()`
//! vs `progress_revision()` separation in `#![forbid(unsafe_code)]` Rust.

#![forbid(unsafe_code)]

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub mod apply;
#[cfg(not(target_arch = "wasm32"))]
mod config;
#[cfg(not(target_arch = "wasm32"))]
mod config_os;
#[cfg(not(target_arch = "wasm32"))]
mod host;
#[cfg(not(target_arch = "wasm32"))]
mod quit_timing;
#[cfg(not(target_arch = "wasm32"))]
mod requests;
#[cfg(not(target_arch = "wasm32"))]
mod state;
#[cfg(not(target_arch = "wasm32"))]
mod store;
#[cfg(not(target_arch = "wasm32"))]
mod transport;
pub mod windows;

#[cfg(not(target_arch = "wasm32"))]
pub mod mac {
    pub use crate::config::TEAM_BUNDLE_ID;
}

#[cfg(not(target_arch = "wasm32"))]
pub use rune_update::{dialog, machine, policy};

#[cfg(not(target_arch = "wasm32"))]
pub mod platform {
    pub use rune_update::platform::{Platform, Report, StageStep, StageStep as StagePhase};
}

#[cfg(not(target_arch = "wasm32"))]
pub mod service {
    pub use rune_update::service::{
        Answer, Progress, QuitDecision, QuitRequester, Snapshot, Ticket, UpdaterService,
    };
}

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(target_arch = "wasm32"))]
pub use host::{
    Polled, Updater, arm_relaunch_on_quit, diagnostic_snapshot, finish_quit, handoff_quit,
    has_pending_wake, installs_on_quit, is_suppressed, note_wake, poll, poll_owed, set_auto_check,
    set_install_on_quit, shared_enabled, start_decision, start_if_packaged,
    supports_install_on_quit, wake_seq,
};
#[cfg(not(target_arch = "wasm32"))]
pub use quit_timing::{
    flush as flush_quit_timing, mark as mark_quit_timing, mark_once as mark_quit_timing_once,
};
#[cfg(not(target_arch = "wasm32"))]
pub use requests::{check_with, forget_check, install_with, state_view, with_shared_snapshot};
#[cfg(not(target_arch = "wasm32"))]
pub use state::{DiagnosticSnapshot, StateView};
#[cfg(not(target_arch = "wasm32"))]
pub use store::{
    FailedApplySummary, InstalledReleaseSummary, StoreDiagnostic, read_store_diagnostic_with,
};

/// The `error` an `UpdaterState` in phase `disabled` carries when isolated (`RUNE_DIRS_ROOT`).
pub const ISOLATED: &str = "isolated";

/// Build identity supplied by the host binary so provenance stays in `apps/desktop`.
#[derive(Clone, Copy, Debug)]
pub struct BuildInfo {
    pub channel: &'static str,
    pub version: &'static str,
    pub commit: Option<&'static str>,
    pub product_name: &'static str,
}

/// Process-wide configuration registered once at startup by the host app.
#[derive(Clone, Copy)]
pub struct UpdaterConfig {
    pub build: BuildInfo,
    pub updates_dir: fn() -> Option<PathBuf>,
    /// Formats a raw OS/helper error string for user-facing failure toasts.
    pub plain_error: fn(&str) -> String,
    /// Whether `RUNE_DIRS_ROOT` redirects all app folders into an isolated scratch root.
    pub rooted: fn() -> bool,
    /// Whether `--harness-writes` (under a scratch root) is active for this process.
    pub harness_writes: fn() -> bool,
    /// Requests application quit consent (`QuitReason::Update`) via `AppHandle::request_quit_then`.
    /// Returns `false` when no live window handle exists (caller approves immediately).
    pub request_quit: fn(Box<dyn FnOnce(bool) + Send>) -> bool,
    /// Relative paths under `share/<pkg>/` staged beside the Linux binary (for example
    /// `plugin-catalogs/<id>.bin`) so `--install-linux` copies them too.
    #[cfg(target_os = "linux")]
    pub extra_share_files: &'static [&'static str],
    /// Windows install product identity used for `install.json` / Apps & features coordination.
    #[cfg(windows)]
    pub product: fn() -> win_install::Product,
}

/// Host window hooks the updater drives on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub trait UpdaterHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    fn updater(&self) -> &Updater;
    fn updater_mut(&mut self) -> &mut Updater;
    fn app_focused(&self) -> bool {
        true
    }
}

static CONFIG: OnceLock<UpdaterConfig> = OnceLock::new();
pub(crate) static AUTO_CHECK_PREF: AtomicBool = AtomicBool::new(true);
pub(crate) static INSTALL_ON_QUIT_PREF: AtomicBool = AtomicBool::new(false);

const DEFAULT_BUILD: BuildInfo = BuildInfo {
    channel: "local",
    version: "0.0.0",
    commit: None,
    product_name: match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
        Some(ch) if matches!(ch.as_bytes(), b"stable") => "OpenCode",
        Some(ch) if matches!(ch.as_bytes(), b"beta") => "OpenCode (Rune) Beta",
        _ => "OpenCode Dev",
    },
};

/// Registers the host build identity, updates directory, error formatter, and quit-consent hook.
pub fn configure(config: UpdaterConfig) {
    CONFIG.get_or_init(|| config);
}

pub(crate) fn registered_config() -> Option<&'static UpdaterConfig> {
    CONFIG.get()
}

pub fn build_info() -> &'static BuildInfo {
    CONFIG.get().map_or(&DEFAULT_BUILD, |c| &c.build)
}

pub fn build_channel() -> &'static str {
    build_info().channel
}

pub fn build_version() -> &'static str {
    build_info().version
}

pub fn build_commit() -> Option<&'static str> {
    build_info().commit
}

/// Strips a trailing ` (os error N)` suffix from a Rust `io::Error` display string.
pub fn default_plain_error(e: &str) -> String {
    let e = e.trim();
    let e = match e.rfind(" (os error ") {
        Some(i) if e.ends_with(')') => &e[..i],
        _ => e,
    };
    e.to_owned()
}

pub fn auto_check_enabled() -> bool {
    AUTO_CHECK_PREF.load(Ordering::Acquire)
}

pub fn install_on_quit_enabled() -> bool {
    INSTALL_ON_QUIT_PREF.load(Ordering::Acquire)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn updates_dir() -> Option<PathBuf> {
    (CONFIG.get()?.updates_dir)()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn plain_error(e: &str) -> String {
    match CONFIG.get() {
        Some(cfg) => (cfg.plain_error)(e),
        None => default_plain_error(e),
    }
}

#[cfg(windows)]
pub(crate) fn windows_product() -> Option<win_install::Product> {
    CONFIG.get().map(|cfg| (cfg.product)())
}
