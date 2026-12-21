//! Privacy-safe JSON trace export (`rune.perf.v1`) shared by native `PerfAction::ExportTrace`
//! and `Diagnostics.PerfExportAsync()`.
//!
//! - Uses an explicit per-window [`ExportJobState`] machine (`Idle` / `Saving`) allowing at most
//!   one in-flight export per window.
//! - Rejects headless runs (`crate::headless()`) so `--snap` never touches `~/Downloads`; allows
//!   attended live and attended `--fixture` runs.
//! - Every string inside [`ExportMeta`] is a compile-time `&'static str`: zero paths, PIDs,
//!   session IDs, hostnames, prompts, URLs, or hashes ever enter exported JSON.
//! - Samples `app.*` rows (`breakdown::collect`) strictly at export time (even for frozen captures
//!   whose `rune.*` procwatch gauges retain freeze-time values).
//! - Native builds capture the owned [`CaptureExport`] on the UI thread (`< 0.3 ms`) and stream
//!   JSON on a dedicated `perf-export` OS thread via [`std::io::BufWriter`] using collision-free
//!   `create_new(true)` filenames.
//! - `wasm32` builds serialize and trigger `opencode_kit::client::save_download` synchronously
//!   inside the click turn so Safari/Firefox preserve user-gesture download activation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_plugin_runtime::js::{Completer, Data, map};
use rune::Tx;
use rune::render::residency::LayerSurfacePools;
use rune_perf_monitor::{CaptureExport, ExportMeta};

use crate::{App, Route};

use super::breakdown;

use super::{CapturedMaintenance, PERF, PanelMode, WindowPerf, process, residency};

/// Explicit per-window export job state machine (at most one export in flight per window).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExportJobState {
    #[default]
    Idle,
    Saving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExportEvent {
    Begin,
    Finish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExportEffect {
    Start,
    RejectBusy,
    Completed,
}

fn step_export(state: &mut ExportJobState, event: ExportEvent) -> ExportEffect {
    match (*state, event) {
        (ExportJobState::Idle, ExportEvent::Begin) => {
            *state = ExportJobState::Saving;
            ExportEffect::Start
        }
        (ExportJobState::Saving, ExportEvent::Begin) => ExportEffect::RejectBusy,
        (_, ExportEvent::Finish) => {
            *state = ExportJobState::Idle;
            ExportEffect::Completed
        }
    }
}

/// Thread-safe handle to a single window's [`ExportJobState`] so off-thread native writers reset
/// to [`ExportJobState::Idle`] even if the window hides, closes, or errors.
#[derive(Clone, Default)]
pub(super) struct ExportGate {
    inner: Arc<Mutex<ExportJobState>>,
}

impl ExportGate {
    fn try_begin(&self) -> Option<ExportResetGuard> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match step_export(&mut st, ExportEvent::Begin) {
            ExportEffect::Start => Some(ExportResetGuard { inner: Arc::clone(&self.inner) }),
            ExportEffect::RejectBusy | ExportEffect::Completed => None,
        }
    }

    pub(super) fn is_saving(&self) -> bool {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) == ExportJobState::Saving
    }
}

struct ExportResetGuard {
    inner: Arc<Mutex<ExportJobState>>,
}

impl Drop for ExportResetGuard {
    fn drop(&mut self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let _ = step_export(&mut st, ExportEvent::Finish);
    }
}

/// Completed trace export payload: display filename plus the saved local file path on native
/// targets so the completion toast can offer an on-demand "Copy file" clipboard action.
pub(super) struct SavedExport {
    filename: String,
    #[cfg(not(target_arch = "wasm32"))]
    path: std::path::PathBuf,
}

/// Lock-free completion signal delivering native off-thread export results back to `poll()`.
#[derive(Clone, Default)]
pub(super) struct NativeExportSlot {
    ready: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<SavedExport, String>>>>,
}

impl NativeExportSlot {
    #[inline]
    pub(super) fn has_result(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn store(&self, res: Result<SavedExport, String>) {
        *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
        self.ready.store(true, Ordering::Release);
    }

    pub(super) fn take(&self) -> Option<Result<SavedExport, String>> {
        if !self.ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.result.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

fn err_map(msg: impl Into<String>) -> Data {
    map([("error", Data::String(msg.into()))])
}

fn result_map(res: Result<String, String>) -> Data {
    match res {
        Ok(filename) => map([("path", Data::String(filename))]),
        Err(msg) => err_map(msg),
    }
}

/// Pure integer UTC timestamp stem `opencode-perf-YYYYMMDD-HHMMSS` using Howard Hinnant's
/// civil-from-days algorithm (zero `localtime_r`, zero `SystemTime::now`).
fn filename_stem(now_ms: i64) -> String {
    let (days, rem) = (now_ms.div_euclid(86_400_000), now_ms.rem_euclid(86_400_000));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (yoe + era * 400 + i64::from(month <= 2)).clamp(0, 9999);
    let hour = rem / 3_600_000;
    let min = (rem / 60_000) % 60;
    let sec = (rem / 1_000) % 60;
    format!("opencode-perf-{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}")
}

fn build_meta(app: &App, slot: &WindowPerf) -> ExportMeta {
    let channel = match crate::updater::build_channel() {
        "stable" | "prod" | "latest" => "prod",
        "beta" => "beta",
        "dev" => "dev",
        _ => "local",
    };
    let route_kind = if app.window.is_settings() || app.settings_open() {
        "settings"
    } else {
        match *rune::Tracked::untracked(&app.route) {
            Route::Home => "home",
            Route::Draft(_) => "draft",
            Route::Session { .. } => "session",
            Route::Automations => "automations",
        }
    };
    let window_kind = match app.window.kind {
        crate::windows::Kind::Main => "main",
        crate::windows::Kind::Settings => "settings",
    };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let theme = if plugins.dark.get() { "dark" } else { "light" };
    let now_ms = *app.now_ms;
    let display_hz = app
        .kernel
        .slots
        .try_untracked(&crate::app::DISPLAY_HZ)
        .and_then(|d| d.0.get())
        .map(|hz| hz as f32);
    let scale_factor = crate::windows::view_scale(app);
    let viewport = slot.viewport.get();
    let window_count = u16::try_from(crate::windows::host_window_count()).unwrap_or(u16::MAX);
    let tab_count = u16::try_from(rune::Tracked::untracked(&app.tabs).len()).unwrap_or(u16::MAX);
    let running_plugin_count = u16::try_from(plugins.running().count()).unwrap_or(u16::MAX);
    let server_count = u16::try_from(crate::servers::runtime::listed().len()).unwrap_or(u16::MAX);

    ExportMeta {
        app: match channel { "prod" => "opencode", "beta" => "opencode-rune", _ => "opencode-dev" },
        app_version: crate::updater::build_version(),
        channel,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        route_kind,
        window_kind,
        theme,
        exported_at_ms: u64::try_from(now_ms).ok(),
        display_hz,
        scale_factor,
        viewport,
        window_count,
        tab_count,
        running_plugin_count,
        server_count,
        app_commit: crate::updater::build_commit(),
        rune_commit: option_env!("OPENCODE_RUNE_PIN_COMMIT").filter(|s| !s.is_empty()),
        window_focused: Some(app.window.focused),
        ..ExportMeta::default()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn sample_allocator(breakdown: &[(&'static str, u64)]) -> Option<breakdown::AllocatorDiagnostics> {
    let h = procwatch::alloc::heap()?;
    let live_bytes = u64::try_from(h.live).unwrap_or(0);
    let peak_bytes = u64::try_from(h.peak).unwrap_or(0);
    let accounted_breakdown_bytes = breakdown
        .iter()
        .filter(|&&(name, _)| {
            name != "native.storage.sqlite" && name != "app.office.shared_surfaces"
        })
        .fold(0u64, |acc, &(_, bytes)| acc.saturating_add(bytes));
    let unattributed_live_bytes = live_bytes.saturating_sub(accounted_breakdown_bytes);
    let tags = h.tags.into_iter().filter(|&(_, bytes)| bytes != 0).collect();
    Some(breakdown::AllocatorDiagnostics {
        live_bytes,
        peak_bytes,
        allocation_requests: h.allocations,
        largest_allocation_bytes: h.largest as u64,
        accounted_breakdown_bytes,
        unattributed_live_bytes,
        tags,
    })
}

#[cfg(target_arch = "wasm32")]
fn sample_allocator(_breakdown: &[(&'static str, u64)]) -> Option<breakdown::AllocatorDiagnostics> {
    None
}

/// Owned, `Send + Sync + 'static` trace bundle combining `CaptureExport` with separate
/// privacy-safe app diagnostics (`"diagnostics"` in `rune.perf.v1` JSON).
struct ExportBundle {
    capture: CaptureExport,
    diagnostics: breakdown::ExportDiagnostics,
    /// Opt-in plugin dep-stamp aggregates (`"pluginDepStamps"`); `None` unless the collector is on.
    dep_stamps: Option<crate::plugin_host::ui::dep_stamps::Report>,
    /// `memory.residency.layerPools` from the same `ResidencySample` as `memory.residency`;
    /// `None` (field left out) when that sample carried no breakdown.
    layer_pools: Option<LayerSurfacePools>,
    /// Bracketed 5-minute `SweepMode::Maintenance` / Windows `SegmentHeap` compaction delta,
    /// projected onto this capture's monitor/sample epoch.
    maintenance_reclaim: Option<process::MaintenanceReclaimExport>,
}

fn write_bundle_json(bundle: &ExportBundle, out: &mut impl std::io::Write) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(4_096 + bundle.capture.frame_count().saturating_mul(96));
    bundle.capture.write_json(&mut buf)?;
    process::splice_maintenance_reclaim(&mut buf, bundle.maintenance_reclaim);
    residency::splice_layer_pools(&mut buf, bundle.layer_pools.as_ref());
    // `CaptureExport::write_json` closes the root JSON object with `\n}\n`; splice top-level
    // `"diagnostics"` right before the closing brace without touching `memory.breakdown` sums.
    let close_idx = buf
        .iter()
        .rposition(|&b| !b.is_ascii_whitespace())
        .filter(|&idx| buf[idx] == b'}');
    if let Some(close_idx) = close_idx {
        let mut prefix_end = close_idx;
        while prefix_end > 0 && buf[prefix_end - 1].is_ascii_whitespace() {
            prefix_end -= 1;
        }
        out.write_all(&buf[..prefix_end])?;
        out.write_all(b",\n  \"diagnostics\": ")?;
        bundle.diagnostics.write_json(out)?;
        if let Some(dep_stamps) = &bundle.dep_stamps {
            out.write_all(b",\n  \"pluginDepStamps\": ")?;
            dep_stamps.write_json(out)?;
        }
        out.write_all(b"\n}\n")
    } else {
        out.write_all(&buf)
    }
}

#[cfg(target_arch = "wasm32")]
fn bundle_to_json_string(bundle: &ExportBundle) -> String {
    let mut buf = Vec::with_capacity(4_096 + bundle.capture.frame_count().saturating_mul(96));
    if write_bundle_json(bundle, &mut buf).is_err() {
        return String::new();
    }
    String::from_utf8(buf).unwrap_or_default()
}

fn prepare_capture(app: &App) -> Result<(ExportResetGuard, String, ExportBundle), String> {
    if crate::headless() {
        return Err("Export is unavailable in headless mode".to_owned());
    }
    let Some(slot) = app.kernel.slots.try_untracked(&PERF) else {
        return Err("Performance monitor is unavailable".to_owned());
    };
    if slot.mode == PanelMode::Seeded {
        return Err("Seeded fixture scenes have no live capture to export".to_owned());
    }
    let Some(guard) = slot.export_gate.try_begin() else {
        return Err("Export already in progress".to_owned());
    };
    process::ingest_outside_lock();
    let stem = filename_stem(*app.now_ms);
    let meta = build_meta(app, slot);
    let now = rune::time::now();
    let freeze_limit = slot.frozen_at.get();
    let (capture, live_maint, first_sample_at) = process::with_feed(|shared| {
        (
            slot.state.capture_export_at(now, meta, &shared.feed),
            shared.latest_maintenance_reclaim(),
            shared
                .feed
                .history()
                .export_samples()
                .find(|s| freeze_limit.is_none_or(|at| s.at <= at))
                .map(|s| s.at),
        )
    });
    let live_origin = slot.monitor_epoch.get().or(first_sample_at);
    let maintenance_reclaim = match slot.captured_maintenance {
        CapturedMaintenance::Frozen { reclaim, origin } => {
            reclaim.map(|r| process::project_maintenance_export(r, origin))
        }
        CapturedMaintenance::Live if slot.state.is_frozen() => live_maint
            .filter(|r| freeze_limit.is_none_or(|at| r.at <= at))
            .map(|r| process::project_maintenance_export(r, live_origin)),
        CapturedMaintenance::Live => {
            live_maint.map(|r| process::project_maintenance_export(r, live_origin))
        }
    };
    if capture.frame_count() == 0 {
        return Err("No captured frames to export yet".to_owned());
    }
    // `app.*` rows are sampled live at export time (even for frozen captures whose `rune.*` gauges
    // stay frozen). No frame draws synchronously inside `prepare_capture`, so `memory.residency`
    // attaches the freeze-time snapshot or the window host's latest published snapshot, keeping
    // logical GPU bytes strictly separate from `heapLive`.
    let has_rune_rewind = capture
        .memory_breakdown()
        .iter()
        .any(|&(name, bytes)| name == "rune.runtime.rewind" && bytes > 0);
    let mut report = breakdown::collect(app, now, has_rune_rewind);
    report.diagnostics.pose_scroll = slot.pose_telemetry.snapshot(slot.state.is_frozen());
    report.diagnostics.timeline_veto = slot.timeline_veto.snapshot(slot.state.is_frozen());
    let capture = capture.with_memory_breakdown(report.rows);
    report.diagnostics.allocator = sample_allocator(capture.memory_breakdown());
    // `memory.residency` owners and `memory.residency.layerPools` come from one captured pair.
    let sample = breakdown::collect_residency(app, slot.frozen_residency.as_deref(), slot.state.is_frozen());
    let capture = match sample {
        Some(res) => capture.with_residency(res.residency()),
        None => capture,
    };
    let layer_pools = sample.and_then(|s| s.layer_pools());
    let (memo_hits, renders) = super::plugin_cache_counts(app);
    let dep_stamps = crate::plugin_host::ui::dep_stamps::report(renders, memo_hits);
    let bundle = ExportBundle {
        capture,
        diagnostics: report.diagnostics,
        dep_stamps,
        layer_pools,
        maintenance_reclaim,
    };
    Ok((guard, stem, bundle))
}

/// Starts a per-window JSON trace export for the native `PerfPanel` button (`PerfAction::ExportTrace`).
pub(super) fn start_native_export(app: &mut App, tx: &mut Tx) {
    let (guard, stem, capture) = match prepare_capture(app) {
        Ok(ready) => ready,
        Err(msg) => {
            show_export_toast(app, Err(msg));
            tx.instant();
            return;
        }
    };

    #[cfg(target_arch = "wasm32")]
    {
        let filename = format!("{stem}.json");
        let json = bundle_to_json_string(&capture);
        let saved = if json.is_empty() {
            Err("Could not serialize performance trace".to_owned())
        } else {
            opencode_kit::client::save_download(&filename, &json)
                .map(|filename| SavedExport { filename })
        };
        drop(guard);
        show_export_toast(app, saved);
        tx.instant();
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(downloads) = crate::dirs::downloads() else {
            drop(guard);
            show_export_toast(app, Err("There is no downloads folder".to_owned()));
            tx.instant();
            return;
        };
        let Some(result_slot) =
            app.kernel.slots.try_untracked(&PERF).map(|s| s.native_export.clone())
        else {
            drop(guard);
            tx.instant();
            return;
        };
        let waker = (*app.waker).clone();
        // Dedicated thread instead of `plugin_host::tasks`: keeps local trace writes
        // independent of the shared 4-worker plugin pool when slow network probes saturate it.
        let spawned = std::thread::Builder::new().name("perf-export".into()).spawn(move || {
            let saved = write_capture_catch_unwind(&downloads, &stem, &capture);
            drop(guard);
            result_slot.store(saved);
            if let Some(wake) = waker {
                wake();
            }
        });
        match spawned {
            Ok(_) => super::panel::invalidate_panel_or_instant(app, tx),
            Err(e) => {
                // `spawn` dropped the closure on failure, resetting `ExportGate` to `Idle`.
                show_export_toast(app, Err(format!("Failed to start trace export: {e}")));
                tx.instant();
            }
        }
    }
}

/// Surfaces a save/error toast matching the prior `plugins/perf/init.js` export feedback copy.
/// On native builds, attaches a "Copy file" button so the exported `.json` file can be copied to
/// the OS clipboard on click without copying automatically.
pub(super) fn show_export_toast(app: &mut App, res: Result<SavedExport, String>) {
    match res {
        Ok(saved) => {
            let trimmed = saved.filename.trim();
            let file = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
            if file.is_empty() {
                crate::status_toast::fail(app, "Export failed", "Could not export trace");
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    crate::status_toast::say_copy_file(app, format!("Saved {file}"), saved.path);
                }
                #[cfg(target_arch = "wasm32")]
                {
                    crate::status_toast::say(app, format!("Saved {file}"), "");
                }
            }
        }
        Err(msg) => {
            let desc = if msg.is_empty() { "Could not export trace" } else { msg.as_str() };
            crate::status_toast::fail(app, "Export failed", desc);
        }
    }
}

/// Starts a per-window JSON trace export and resolves `done` with `SaveResult`
/// (retained for `Diagnostics.PerfExportAsync()` contract compatibility).
pub fn start_export(app: &App, done: Completer) {
    let (guard, stem, capture) = match prepare_capture(app) {
        Ok(ready) => ready,
        Err(msg) => {
            done.complete(err_map(msg));
            return;
        }
    };

    #[cfg(target_arch = "wasm32")]
    {
        let filename = format!("{stem}.json");
        let json = bundle_to_json_string(&capture);
        let saved = if json.is_empty() {
            Err("Could not serialize performance trace".to_owned())
        } else {
            opencode_kit::client::save_download(&filename, &json)
        };
        drop(guard);
        done.complete(result_map(saved));
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(downloads) = crate::dirs::downloads() else {
            drop(guard);
            done.complete(err_map("There is no downloads folder"));
            return;
        };
        let done_slot = Arc::new(Mutex::new(Some(done)));
        let worker_done = Arc::clone(&done_slot);
        // Dedicated thread instead of `plugin_host::tasks`: keeps local trace writes
        // independent of the shared 4-worker plugin pool when slow network probes saturate it.
        let spawned = std::thread::Builder::new().name("perf-export".into()).spawn(move || {
            let saved = write_capture_catch_unwind(&downloads, &stem, &capture)
                .map(|saved| saved.filename);
            drop(guard);
            let done = worker_done.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(done) = done {
                done.complete(result_map(saved));
            }
        });
        if let Err(e) = spawned {
            // `spawn` dropped the closure on failure, resetting `ExportGate` to `Idle`.
            let done = done_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(done) = done {
                done.complete(err_map(format!("Failed to start trace export: {e}")));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_capture_catch_unwind(
    dir: &std::path::Path,
    stem: &str,
    capture: &ExportBundle,
) -> Result<SavedExport, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        write_capture_unique(dir, stem, capture)
    }))
    .unwrap_or_else(|_| Err("Performance trace export panicked".to_owned()))
}

/// Panic- and error-safe unlink guard for temporary or partially written export files.
#[cfg(not(target_arch = "wasm32"))]
struct TempFileGuard {
    path: Option<std::path::PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl TempFileGuard {
    fn new(path: std::path::PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            std::fs::remove_file(path).ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_hard_link_unsupported(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(err.kind(), ErrorKind::Unsupported | ErrorKind::PermissionDenied | ErrorKind::CrossesDevices)
}

#[cfg(not(target_arch = "wasm32"))]
fn create_temp_file(
    dir: &std::path::Path,
    stem: &str,
) -> Result<(std::path::PathBuf, std::fs::File), String> {
    use std::fs::OpenOptions;
    use std::io::ErrorKind;

    for n in 1u8..=99 {
        let name = format!(".{stem}-{n}.tmp");
        let path = dir.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed to create temporary export file: {e}")),
        }
    }
    Err("Too many temporary performance export files with the same timestamp".to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_capture_to_file(file: std::fs::File, bundle: &ExportBundle) -> std::io::Result<()> {
    use std::io::{BufWriter, Write as _};

    let mut writer = BufWriter::new(file);
    write_bundle_json(bundle, &mut writer)?;
    writer.flush()
}

/// Fallback direct `create_new(true)` write for filesystems that do not support `hard_link`
/// (e.g. FAT32/exFAT), still refusing overwrites/symlinks and unlinking partial files on error or panic.
#[cfg(not(target_arch = "wasm32"))]
fn write_capture_direct(
    dir: &std::path::Path,
    stem: &str,
    capture: &ExportBundle,
) -> Result<SavedExport, String> {
    use std::fs::OpenOptions;
    use std::io::ErrorKind;

    for n in 1u8..=99 {
        let filename = if n == 1 { format!("{stem}.json") } else { format!("{stem}-{n}.json") };
        let candidate = dir.join(&filename);
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => {
                let mut guard = TempFileGuard::new(candidate.clone());
                write_capture_to_file(file, capture)
                    .map_err(|e| format!("Failed to write {filename}: {e}"))?;
                guard.disarm();
                return Ok(SavedExport {
                    filename,
                    path: candidate,
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed to create {filename}: {e}")),
        }
    }
    Err("Too many performance exports with the same timestamp".to_owned())
}

/// Streams `capture` into a hidden sibling temp file, closes it, and publishes atomically without
/// overwriting existing files or following symlinks via `hard_link` (unlinking temp on exit/panic).
#[cfg(not(target_arch = "wasm32"))]
fn write_capture_unique(
    dir: &std::path::Path,
    stem: &str,
    capture: &ExportBundle,
) -> Result<SavedExport, String> {
    use std::io::ErrorKind;

    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Failed to prepare downloads folder: {e}"))?;

    let (tmp_path, tmp_file) = create_temp_file(dir, stem)?;
    let _tmp_guard = TempFileGuard::new(tmp_path.clone());
    // Close `tmp_file` before publishing with `hard_link`.
    write_capture_to_file(tmp_file, capture)
        .map_err(|e| format!("Failed to write {stem}.json: {e}"))?;

    for n in 1u8..=99 {
        let filename = if n == 1 { format!("{stem}.json") } else { format!("{stem}-{n}.json") };
        let candidate = dir.join(&filename);
        match std::fs::hard_link(&tmp_path, &candidate) {
            Ok(()) => {
                return Ok(SavedExport {
                    filename,
                    path: candidate,
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) if is_hard_link_unsupported(&e) => {
                drop(_tmp_guard);
                return write_capture_direct(dir, stem, capture);
            }
            Err(e) => return Err(format!("Failed to save {filename}: {e}")),
        }
    }
    Err("Too many performance exports with the same timestamp".to_owned())
}
