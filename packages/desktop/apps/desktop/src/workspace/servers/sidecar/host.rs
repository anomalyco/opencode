//! Object-safe host boundary and process-wide environment hooks for the local sidecar manager.
//!
//! All window-level state slots, toast presentation, and health nudges pass through
//! `&mut dyn SidecarHost`, while process-wide directory and local-server policy resolvers are
//! registered once at startup via [`configure`] so `sidecar/` stays free of desktop-crate paths
//! and shell state.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::OnceLock;

use rune::Tx;

pub use super::version_notice::WindowNotice;

/// Presentation variant for a sidecar version-mismatch or restart status toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeToastKind {
    /// Persistent warning with the "Restart local server" action button.
    Mismatch,
    /// Persistent loading indicator while the bundled CLI restarts.
    Restarting,
    /// Persistent urgent failure warning with the "Restart local server" action button.
    Failed,
    /// Transient confirmation shown after a restart succeeds onto the bundled CLI.
    Restarted,
}

/// Pure-data payload for a sidecar version-mismatch or restart toast rendered by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeToast {
    pub kind: NoticeToastKind,
    pub title: String,
    pub description: String,
}

/// Object-safe per-window host boundary for sidecar retry and version-mismatch notices.
pub trait SidecarHost {
    /// Returns this window's registered [`WindowNotice`] slot, if present.
    fn version_notice_slot(&self) -> Option<&RefCell<WindowNotice>>;

    /// Shows a transient retry status toast while connecting to or starting the local service.
    fn show_retry_toast(&mut self, title: &str, description: String);

    /// Updates `replace_id` in place when still visible, or shows a new notice toast and returns
    /// its stack id (`None` when updated in place).
    fn show_notice_toast(&mut self, replace_id: Option<u64>, toast: NoticeToast) -> Option<u64>;

    /// Dismisses the toast with stack id `id`, if still visible.
    fn dismiss_toast(&mut self, id: u64);

    /// Triggers an immediate health check for the local sidecar after a user-initiated restart.
    fn nudge_sidecar_health(&self, tx: &mut Tx);
}

/// Process-wide directory and local-server policy resolvers registered once at startup.
#[derive(Clone, Copy)]
pub struct SidecarEnv {
    /// Returns the app's data directory (`<data>/cli` staging and isolated server `XDG_STATE_HOME`).
    pub data_dir: fn() -> Option<PathBuf>,
    /// Returns official OpenCode Desktop `userData` directories in channel priority order.
    pub official_dirs: fn() -> Vec<PathBuf>,
    /// Whether `RUNE_DIRS_ROOT` redirects all app directories under one scratch root.
    #[cfg(unix)]
    pub rooted: fn() -> bool,
    /// Whether this launch is eligible to manage a local background service (windowed, no explicit
    /// server, fixture, or demo mode).
    pub managed_allowed: fn() -> bool,
    /// Whether the local server is currently disabled via CLI/env override or persisted setting.
    pub local_server_disabled: fn() -> bool,
}

static ENV: OnceLock<SidecarEnv> = OnceLock::new();

/// Registers the host's process-wide resolvers. Call once at startup before any sidecar call.
pub fn configure(env: SidecarEnv) {
    ENV.set(env).ok();
}

pub(super) fn data_dir() -> Option<PathBuf> {
    ENV.get().and_then(|e| (e.data_dir)())
}

pub(super) fn official_dirs() -> Vec<PathBuf> {
    ENV.get().map_or_else(Vec::new, |e| (e.official_dirs)())
}

#[cfg(unix)]
pub(super) fn rooted() -> bool {
    ENV.get().is_some_and(|e| (e.rooted)())
}

pub(super) fn managed_allowed() -> bool {
    ENV.get().is_some_and(|e| (e.managed_allowed)())
}

pub(super) fn local_server_disabled() -> bool {
    ENV.get().is_some_and(|e| (e.local_server_disabled)())
}
