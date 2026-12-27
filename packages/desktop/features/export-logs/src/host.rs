//! Object-safe host boundary and pure-data DTOs for `Export Logs`.
//!
//! All state transitions, diagnostic snapshot assembly, and archive orchestration operate through
//! `&dyn ExportLogsHost` / `&mut dyn ExportLogsHost` (UI thread) and [`WorkerHooks`] (background
//! export thread) so the movable modules stay free of shell state, desktop-crate paths, and sibling
//! `features/*` types.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
#[cfg(feature = "perf-monitor")]
use std::rc::Rc;

use browser_pane::BrowserHost;
use opencode_plugin_spec::ConsoleLine;
use opencode_servers::ServerConn;
use opencode_servers::health::Health;
#[cfg(feature = "perf-monitor")]
use rune::present::PoseTelemetry;
use rune::{Waker, WindowHandle};
#[cfg(feature = "perf-monitor")]
use rune_perf_monitor::FastPathsReport;
#[cfg(feature = "perf-monitor")]
use rune_perf_monitor::ui::PanelSnapshot;
use serde_json::Value;

use super::ExportLogs;

/// Static build and window identity stamped into exported diagnostics and `manifest.json`.
#[derive(Clone, Copy, Debug)]
pub struct BuildInfo {
    pub name: &'static str,
    pub version: &'static str,
    pub channel: &'static str,
    pub commit: Option<&'static str>,
}

/// Host directories resolved when starting an export archive.
#[derive(Clone, Debug)]
pub struct ExportPaths {
    pub downloads: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub logs_dir: Option<PathBuf>,
    pub updates_dir: Option<PathBuf>,
    pub home: String,
}

/// Privacy-safe summary of the previous process exit record (`last-exit.bin`).
///
/// Raw PIDs and `session_hash` are stripped at the host boundary before export serialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviousExit {
    Clean,
    Interrupted {
        seq: u64,
        recorded_at_ms: Option<u64>,
    },
    Ended {
        reason: &'static str,
        flag_kind: &'static str,
        code: u32,
        is_os_exception: bool,
        requested_bytes: u64,
        avail_commit_bytes: Option<u64>,
        seq: u64,
        consecutive: u32,
        opened_home: bool,
        recorded_at_ms: Option<u64>,
    },
}

/// Privacy-safe UI-thread snapshot of updater state for `updater.json`.
#[derive(Clone, Debug)]
pub struct UpdaterDiagnostic {
    pub phase: &'static str,
    pub version: Option<String>,
    pub staging_version: Option<String>,
    pub stage: Option<&'static str>,
    pub progress: Option<f64>,
    pub bytes_downloaded: Option<u64>,
    pub total_bytes: Option<u64>,
    pub has_error: bool,
    pub start_decision: &'static str,
    pub suppressed: bool,
    pub auto_check: bool,
    pub install_on_quit: bool,
    pub supports_install_on_quit: bool,
    pub custom_feed_configured: bool,
}

/// Non-sensitive summary of a persisted installed release record (omits raw SHA-256).
#[derive(Clone, Debug)]
pub struct InstalledRelease {
    pub version: String,
    pub sequence: Option<u64>,
    pub has_sha256: bool,
}

/// Non-sensitive summary of a persisted failed-apply record (omits digests and raw text).
#[derive(Clone, Debug)]
pub struct FailedApply {
    pub version: String,
    pub count: u32,
    pub kind: &'static str,
}

/// Read-only projection of persisted updater store state loaded on the export worker thread.
#[derive(Clone, Debug, Default)]
pub struct UpdaterStoreDiagnostic {
    pub ready_version: Option<String>,
    pub installed_release: Option<InstalledRelease>,
    pub has_staged_bundle: bool,
    pub has_installed_bundle: bool,
    pub failed_apply: Option<FailedApply>,
}

/// Bounded nofollow file reader callback passed to the updater store diagnostic loader.
pub type ReadFile = fn(&Path, u64) -> Option<Vec<u8>>;

/// `Send + 'static` build identity and stateless host callbacks executed on the worker thread.
#[derive(Clone, Copy)]
pub struct WorkerHooks {
    pub build: BuildInfo,
    pub last_exit_record_bytes: u64,
    pub decode_last_exit: fn(&[u8]) -> Option<PreviousExit>,
    pub format_utc_iso: fn(u64, &mut [u8; 20]) -> usize,
    pub read_updater_store: fn(ReadFile) -> Option<UpdaterStoreDiagnostic>,
    pub suppress_reveal: fn() -> bool,
}

/// Read-only snapshot of the current window's native handle, display rate, scale, and count.
pub struct WindowSnapshot {
    pub handle: Option<WindowHandle>,
    pub display_hz: Option<f64>,
    pub window_scale: f32,
    pub window_count: usize,
}

/// Privacy-safe settings projection (`settings.json` payload plus system preference tags).
#[derive(Clone, Debug)]
pub struct SettingsSnapshot {
    pub json: Value,
    pub theme: String,
    pub text_renderer: &'static str,
    pub scheme: &'static str,
    pub reduce_motion: &'static str,
    pub screen_reader: &'static str,
}

/// Privacy-safe summary of a single installed plugin for `plugins.json`.
#[derive(Clone, Debug)]
pub struct PluginEntry {
    pub id: String,
    pub version: String,
    pub tier: &'static str,
    pub status: &'static str,
    pub enabled: bool,
    pub has_error: bool,
    pub failed_slots_count: usize,
    pub memory_bytes: usize,
}

/// Read-only snapshot of plugin host state and recent console entries.
#[derive(Clone, Debug)]
pub struct PluginsSnapshot {
    pub dark: bool,
    pub installed: Vec<PluginEntry>,
    pub console_lines: Vec<ConsoleLine>,
}

/// Read-only projection of a registered server entry and its cached runtime status.
#[derive(Clone, Debug)]
pub struct ServerEntry {
    pub conn: ServerConn,
    pub signed_out: bool,
    pub health: Option<Health>,
}

/// Read-only snapshot of registered servers, local sidecar flags, and cached CLI version.
#[derive(Clone, Debug)]
pub struct ServersSnapshot {
    pub entries: Vec<ServerEntry>,
    pub local_server_disabled: bool,
    pub sidecar_managed: bool,
    pub cached_cli_version: Option<String>,
}

/// Borrowed snapshot of the embedded browser host and pane counts for `browser.json`.
pub struct BrowserSnapshot<'a> {
    pub host: &'a BrowserHost,
    pub pane_count: usize,
    pub tab_group_count: usize,
}

/// Latest maintenance/compaction memory reclaim aligned onto the perf monitor launch origin.
#[cfg(feature = "perf-monitor")]
#[derive(Clone, Copy, Debug)]
pub struct MaintenanceReclaim {
    pub at_ms: f64,
    pub kind: &'static str,
    pub delta_bytes: i64,
    pub primary_delta_bytes: Option<i64>,
    pub commit_delta_bytes: Option<i64>,
    pub heap_live_delta_bytes: Option<i64>,
    pub count: u32,
}

/// Read-only performance monitor and window metadata snapshot for `perf.json` and `rune-perf-v1`.
#[cfg(feature = "perf-monitor")]
pub struct PerfSnapshot {
    pub panel: Rc<PanelSnapshot>,
    pub observed: bool,
    pub pose_telemetry: PoseTelemetry,
    pub fast_paths: Option<Box<FastPathsReport>>,
    pub pub_version: u64,
    pub panel_open: bool,
    pub dark: bool,
    pub tab_count: usize,
    pub route_kind: &'static str,
    pub window_kind: &'static str,
    pub plugin_memo_hits: u64,
    pub plugin_renders: u64,
    pub running_plugin_count: usize,
    pub plugins_vm_bytes: u64,
    pub server_count: usize,
    pub last_maintenance_reclaim: Option<MaintenanceReclaim>,
    pub dep_stamps: Option<Value>,
}

/// Object-safe host boundary for native `Export Logs` orchestration and diagnostic capture.
pub trait ExportLogsHost {
    fn state_untracked(&self) -> &ExportLogs;
    fn state_mut(&mut self) -> &mut ExportLogs;

    fn export_paths(&self) -> Option<ExportPaths>;
    fn now_ms(&self) -> i64;
    fn format_iso(&self, ms: f64) -> String;
    fn waker(&self) -> Option<Waker>;
    fn worker_hooks(&self) -> WorkerHooks;

    fn window_snapshot(&self) -> WindowSnapshot;
    fn settings_snapshot(&self) -> SettingsSnapshot;
    fn plugins_snapshot(&self) -> PluginsSnapshot;
    fn servers_snapshot(&self) -> ServersSnapshot;
    fn browser_snapshot(&self) -> BrowserSnapshot<'_>;
    fn previous_exit(&self) -> Option<PreviousExit>;
    fn updater_diagnostic(&self) -> UpdaterDiagnostic;
    #[cfg(feature = "perf-monitor")]
    fn perf_snapshot(&self) -> PerfSnapshot;

    fn toast_waiting(&mut self, title: &str) -> u64;
    fn toast_dismiss(&mut self, id: u64);
    fn toast_fail(&mut self, title: &str, description: &str);
    fn toast_fail_error(&mut self, title: &str, error: &str);
    fn toast_done(&mut self, title: &str, reveal_label: &str, path: PathBuf);
}
