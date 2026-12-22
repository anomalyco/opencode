//! Anonymized structured diagnostic JSON builders for `Export Logs`.
//!
//! Captures lightweight, owned, `Send + 'static` JSON snapshots on the UI thread in `< 1 ms`
//! without touching disk or starting background samplers. Worker-thread finalization adds
//! disk-backed fallback metadata (`browser.json` installed version, `crash.json` `last-exit.bin`
//! fallback, `updater.json` persisted store state) and runs every JSON document through
//! [`super::redact::Redactor::redact_json`].

use std::path::Path;

use browser_pane::{
    BrowserHost, Distrust, ENGINE_REVISION, EngineStatus, Fault, Net, PauseReason, TabResidency,
};
use opencode_plugin_spec::ConsoleLevel;
use opencode_servers::ServerConn;
use opencode_servers::health::{Health, ProbeResult};
use serde_json::{Map, Value, json};

use super::archive::{arch, platform};
use super::crash::build_crash_json;
use super::host::{
    BrowserSnapshot, BuildInfo, ExportLogsHost, PluginsSnapshot, PreviousExit, ServersSnapshot,
    SettingsSnapshot, UpdaterDiagnostic, WindowSnapshot, WorkerHooks,
};
use super::perf_export::pacing_str;
use super::perf_v1::build_perf_pair;
use super::redact::Redactor;
use super::updater::build_updater_json;

const MAX_PLUGIN_CONSOLE_ERRORS: usize = 200;

/// Owned diagnostic payloads captured on the UI thread and finalized off-thread.
pub(super) struct DiagnosticBundle {
    pub(super) perf: Value,
    pub(super) perf_v1: Value,
    pub(super) system: Value,
    pub(super) settings: Value,
    pub(super) plugins: Value,
    pub(super) servers: Value,
    pub(super) browser: Value,
    pub(super) previous_exit: Option<PreviousExit>,
    pub(super) updater: UpdaterDiagnostic,
}

/// Captures all structured diagnostic snapshots synchronously on the UI thread (zero disk I/O).
pub(super) fn capture(host: &dyn ExportLogsHost, iso: &str, build: BuildInfo) -> DiagnosticBundle {
    let window = host.window_snapshot();
    let (perf, perf_v1) = build_perf_pair(host, iso, build, &window);
    let settings = host.settings_snapshot();
    let plugins = host.plugins_snapshot();
    let servers = host.servers_snapshot();
    let browser = build_browser_json(host.browser_snapshot());
    DiagnosticBundle {
        perf,
        perf_v1,
        system: build_system_json(build, &window, &settings, &plugins, &servers),
        settings: settings.json,
        plugins: build_plugins_json(&plugins, iso),
        servers: build_servers_json(&servers),
        browser,
        previous_exit: host.previous_exit(),
        updater: host.updater_diagnostic(),
    }
}

/// Finalizes disk-backed fields on the worker thread and scrubs every JSON document through
/// [`Redactor::redact_json`]. Returns `(zip_entry_name, pretty_json_bytes)` pairs.
pub(super) fn finalize(
    mut bundle: DiagnosticBundle,
    iso: &str,
    data_dir: Option<&Path>,
    logs_dir: Option<&Path>,
    redactor: &Redactor,
    worker: WorkerHooks,
) -> Vec<(&'static str, Vec<u8>)> {
    if let Some(obj) = bundle.browser.as_object_mut() {
        obj.insert(
            "installedVersion".into(),
            json!(installed_browser_version().as_deref().and_then(sanitize_version_str)),
        );
    }
    let crash = build_crash_json(bundle.previous_exit, iso, data_dir, logs_dir, worker);
    let updater = build_updater_json(&bundle.updater, iso, worker);

    let mut docs: [(&'static str, Value); 9] = [
        ("perf.json", bundle.perf),
        ("perf/rune-perf-v1.json", bundle.perf_v1),
        ("system.json", bundle.system),
        ("settings.json", bundle.settings),
        ("plugins.json", bundle.plugins),
        ("servers.json", bundle.servers),
        ("browser.json", bundle.browser),
        ("crash.json", crash),
        ("updater.json", updater),
    ];
    let mut out = Vec::with_capacity(docs.len());
    for (name, val) in &mut docs {
        redactor.redact_json(val);
        let bytes = serde_json::to_string_pretty(val).unwrap_or_default().into_bytes();
        out.push((*name, bytes));
    }
    out
}

fn build_system_json(
    build: BuildInfo,
    window: &WindowSnapshot,
    settings: &SettingsSnapshot,
    plugins: &PluginsSnapshot,
    servers: &ServersSnapshot,
) -> Value {
    let surface_pacing = window.handle.as_ref().map(|h| pacing_str(h.surface_stats().pacing));
    let displays: Vec<Value> = rune::displays()
        .into_iter()
        .map(|d| {
            // Never export `display.name` (EDID/custom monitor names), `id`, or global `position`.
            json!({
                "width": d.size.0,
                "height": d.size.1,
                "scale": d.scale,
                "primary": d.primary,
                "wideColor": d.wide_color(),
            })
        })
        .collect();
    let notes = rune::marks::notes();
    let find_note = |key: &str| notes.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let logical_cpus = std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get);
    let cli_version =
        servers.cached_cli_version.as_deref().and_then(sanitize_version_str);
    let theme = sanitize_safe_id(&settings.theme, 64).unwrap_or_else(|| "<custom>".to_owned());

    json!({
        "schema": "opencode.export.system.v1",
        "app": {
            "name": build.name,
            "version": build.version,
            "channel": build.channel,
            "commit": build.commit,
            "packaged": !cfg!(debug_assertions),
            "cliVersion": cli_version,
        },
        "os": {
            "platform": platform(),
            "os": std::env::consts::OS,
            "arch": arch(),
            "rustArch": std::env::consts::ARCH,
            "logicalCpus": logical_cpus,
        },
        "displays": displays,
        "activeDisplayHz": window.display_hz,
        "windowScale": window.window_scale,
        "windowCount": window.window_count,
        "renderer": {
            "adapter": find_note("adapter"),
            "uber": find_note("uber"),
            "gpuWindowWhy": find_note("gpu.window.why"),
            "cpuFirstNeedsGpu": find_note("cpu_first.needs_gpu"),
            "videoDecoder": find_note("video.decoder"),
            "videoPictures": find_note("video.pictures"),
            "gpuReady": rune::gpu_ready_instant().is_some(),
            "surfacePacing": surface_pacing,
            "textRenderer": settings.text_renderer,
        },
        "preferences": {
            "dark": plugins.dark,
            "scheme": settings.scheme,
            "reduceMotion": settings.reduce_motion,
            "screenReader": settings.screen_reader,
            "theme": theme,
        },
        "runtimeFlags": allowlisted_env(),
    })
}

/// Strictly typed boolean/enum allowlist of safe runtime environment flags (never arbitrary env text).
fn allowlisted_env() -> Value {
    let mut flags = Map::new();
    const ENUMS: &[(&str, &str, &[&str])] = &[
        ("RUNE_CPU_FIRST", "runeCpuFirst", &["0", "1", "true", "false", "on", "off", "only", "auto", "gpu", "prefer-gpu"]),
        ("RUNE_GPU_BACKEND", "runeGpuBackend", &["metal", "wgpu", "vulkan", "dx12", "gl", "auto", "default"]),
        ("WGPU_BACKEND", "wgpuBackend", &["vulkan", "vk", "metal", "dx12", "gl", "gles", "opengl", "browser-webgpu", "primary", "all"]),
        ("WGPU_POWER_PREF", "wgpuPowerPref", &["low", "low_power", "low-power", "high", "high_performance", "high-performance", "none"]),
        ("OPENCODE_CLIENT", "opencodeClient", &["desktop", "web", "cli", "tui", "app"]),
        ("OPENCODE_ACCESSIBILITY", "opencodeAccessibility", &["0", "1", "true", "false", "on", "off", "auto", "reader", "visual"]),
        ("OPENCODE_BROWSER_TUNNEL_TRANSPORT", "tunnelTransport", &["ws", "legacy", "auto", "tunnel.ws.v1"]),
        ("XDG_SESSION_TYPE", "displayServer", &["wayland", "x11", "tty", "mir", "unspecified"]),
    ];
    for &(env_key, json_key, allowed) in ENUMS {
        if let Some(v) = env_enum(env_key, allowed) {
            flags.insert(json_key.into(), json!(v));
        }
    }
    for &(env_key, json_key) in &[
        ("OPENCODE_NO_LOCAL_SERVER", "noLocalServer"),
        ("OPENCODE_MOTION_LOG", "motionLog"),
        ("OPENCODE_BROWSER_DISABLE_DMABUF", "disableDmabuf"),
    ] {
        if let Some(v) = env_bool(env_key) {
            flags.insert(json_key.into(), json!(v));
        }
    }
    json!({
        "flags": flags,
        "waylandDisplaySet": env_present("WAYLAND_DISPLAY"),
        "displaySet": env_present("DISPLAY"),
        "httpProxySet": env_present("HTTP_PROXY") || env_present("http_proxy"),
        "httpsProxySet": env_present("HTTPS_PROXY") || env_present("https_proxy"),
        "noProxySet": env_present("NO_PROXY") || env_present("no_proxy"),
    })
}

fn env_present(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| !v.is_empty())
}

fn env_bool(key: &str) -> Option<bool> {
    let raw = std::env::var_os(key)?.into_string().ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn env_enum(key: &str, allowed: &[&'static str]) -> Option<&'static str> {
    let raw = std::env::var_os(key)?.into_string().ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        allowed
            .iter()
            .copied()
            .find(|cand| cand.eq_ignore_ascii_case(trimmed))
            .unwrap_or("<other>"),
    )
}

fn build_plugins_json(plugins: &PluginsSnapshot, iso: &str) -> Value {
    let installed: Vec<Value> = plugins
        .installed
        .iter()
        .map(|p| {
            json!({
                "id": sanitize_safe_id(&p.id, 64),
                "version": sanitize_safe_id(&p.version, 40),
                "tier": p.tier,
                "enabled": p.enabled,
                "status": p.status,
                "failedSlotsCount": p.failed_slots_count,
                "memoryBytes": p.memory_bytes,
                "hasError": p.has_error,
            })
        })
        .collect();

    let mut total_error_count = 0i64;
    let mut total_warn_count = 0i64;
    let filtered: Vec<_> = plugins
        .console_lines
        .iter()
        .filter(|l| match l.level {
            ConsoleLevel::Error => {
                total_error_count = total_error_count.saturating_add(l.count.max(1));
                true
            }
            ConsoleLevel::Warn => {
                total_warn_count = total_warn_count.saturating_add(l.count.max(1));
                true
            }
            ConsoleLevel::Info => false,
        })
        .collect();
    let tail_start = filtered.len().saturating_sub(MAX_PLUGIN_CONSOLE_ERRORS);
    // Omit free-form console message bodies completely; keep only plugin ID, level, count, and
    // sanitized basename/line coordinates.
    let console_errors: Vec<Value> = filtered[tail_start..]
        .iter()
        .map(|l| {
            let level = match l.level {
                ConsoleLevel::Error => "error",
                ConsoleLevel::Warn => "warn",
                ConsoleLevel::Info => "info",
            };
            json!({
                "plugin": sanitize_safe_id(&l.plugin, 64),
                "level": level,
                "count": l.count,
                "file": l.file.as_deref().and_then(sanitize_basename),
                "line": l.line,
            })
        })
        .collect();

    json!({
        "schema": "opencode.export.plugins.v1",
        "capturedAt": iso,
        "count": installed.len(),
        "installed": installed,
        "totalErrorCount": total_error_count,
        "totalWarnCount": total_warn_count,
        "consoleErrorsCount": console_errors.len(),
        "consoleErrors": console_errors,
    })
}

fn build_servers_json(snapshot: &ServersSnapshot) -> Value {
    let mut local_count = 0usize;
    let mut remote_count = 0usize;
    let mut plugin_server_count = 0usize;

    let servers: Vec<Value> = snapshot
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let is_local = entry.conn.is_local_builtin();
            if is_local {
                local_count += 1;
            } else {
                remote_count += 1;
            }
            let (transport, plugin_id, managed) = match &entry.conn {
                ServerConn::Sidecar { .. } => ("sidecar", None, true),
                ServerConn::Http { .. } => ("http", None, false),
                ServerConn::Plugin { plugin, managed, .. } => {
                    plugin_server_count += 1;
                    ("plugin", sanitize_safe_id(plugin, 64), *managed)
                }
            };
            let (status, raw_version) = match &entry.health {
                Some(Health::Probe(ProbeResult::Healthy { version, .. })) => {
                    ("healthy", version.as_deref())
                }
                Some(Health::Probe(ProbeResult::Unauthorized)) => ("unauthorized", None),
                Some(Health::Probe(ProbeResult::Unreachable)) => ("unreachable", None),
                Some(Health::Checking { .. }) => ("checking", None),
                Some(Health::Incompatible) => ("incompatible", None),
                Some(Health::Starting) => ("starting", None),
                Some(Health::Auth) => ("auth", None),
                Some(Health::Stopped) => ("stopped", None),
                None => ("unknown", None),
            };
            // Sanitize untrusted server-supplied version strings to strict bounded semver/hash.
            let server_version = raw_version.and_then(sanitize_version_str);
            json!({
                "index": index,
                "kind": if is_local { "local" } else { "remote" },
                "transport": transport,
                "pluginId": plugin_id,
                "managed": managed,
                "signedOut": entry.signed_out,
                "status": status,
                "version": server_version,
            })
        })
        .collect();

    json!({
        "schema": "opencode.export.servers.v1",
        "localServerDisabled": snapshot.local_server_disabled,
        "sidecarManaged": snapshot.sidecar_managed,
        "total": servers.len(),
        "localCount": local_count,
        "remoteCount": remote_count,
        "pluginServerCount": plugin_server_count,
        "servers": servers,
    })
}

fn build_browser_json(browser: BrowserSnapshot<'_>) -> Value {
    let host = browser.host;
    let (mut active, mut hidden, mut frozen, mut hibernated, mut waking) = (0usize, 0, 0, 0, 0);
    for tab in host.tabs() {
        match tab.residency() {
            TabResidency::Active => active += 1,
            TabResidency::Hidden { .. } => hidden += 1,
            TabResidency::Frozen { .. } => frozen += 1,
            TabResidency::Hibernated { .. } => hibernated += 1,
            TabResidency::Waking => waking += 1,
        }
    }

    json!({
        "schema": "opencode.export.browser.v1",
        "engineConfigured": BrowserHost::engine_configured(),
        "expectedRevision": ENGINE_REVISION,
        "installedVersion": Value::Null,
        "status": engine_status_json(host.status()),
        "caps": {
            "known": host.engine_caps_known(),
            "downloads": host.engine_downloads(),
            "policy": host.engine_policy(),
            "preview": host.engine_preview(),
            "tabHibernation": host.engine_tab_hibernation(),
        },
        "liveSidecar": host.has_live_sidecar(),
        "socketOverride": host.has_socket_override(),
        "paneCount": browser.pane_count,
        "tabGroupCount": browser.tab_group_count,
        "tabs": {
            "total": host.tabs().len(),
            "active": active,
            "hidden": hidden,
            "frozen": frozen,
            "hibernated": hibernated,
            "waking": waking,
        },
        "gpuFlags": {
            "disableDmabuf": env_bool("OPENCODE_BROWSER_DISABLE_DMABUF").unwrap_or(false),
            "gpuReady": rune::gpu_ready_instant().is_some(),
        },
    })
}

fn installed_browser_version() -> Option<String> {
    #[cfg(any(feature = "browser", target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        browser_pane::installer::installed()
            .and_then(|i| i.version)
            .map(|v| v.to_string())
    }
    #[cfg(not(any(feature = "browser", target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

fn engine_status_json(status: EngineStatus) -> Value {
    match status {
        EngineStatus::Unsupported => json!({ "state": "unsupported" }),
        EngineStatus::Unchecked => json!({ "state": "unchecked" }),
        EngineStatus::NotInstalled => json!({ "state": "not_installed" }),
        EngineStatus::Downloading { downloaded_bytes, total_bytes } => json!({
            "state": "downloading",
            "downloadedBytes": downloaded_bytes,
            "totalBytes": total_bytes,
        }),
        EngineStatus::Verifying => json!({ "state": "verifying" }),
        EngineStatus::Paused(reason) => json!({
            "state": "paused",
            "reason": match reason {
                PauseReason::Metered => "metered",
                PauseReason::OnBattery => "on_battery",
                PauseReason::BatterySaver => "battery_saver",
            },
        }),
        EngineStatus::Installed => json!({ "state": "installed" }),
        EngineStatus::Connecting => json!({ "state": "connecting" }),
        EngineStatus::Ready => json!({ "state": "ready" }),
        EngineStatus::Failed(failure) => json!({
            "state": "failed",
            "fault": fault_json(&failure.fault),
        }),
    }
}

fn fault_json(fault: &Fault) -> Value {
    match fault {
        Fault::NotPublished => json!({ "kind": "not_published" }),
        Fault::Incompatible { expected, served } => json!({
            "kind": "incompatible",
            "expectedRevision": expected,
            "servedVersion": sanitize_version_str(&served.to_string()),
        }),
        Fault::Unreachable { why, .. } => json!({
            "kind": "unreachable",
            "net": match why {
                Net::NotFound => "not_found",
                Net::Refused => "refused",
                Net::TimedOut => "timed_out",
                Net::Secure => "secure",
                Net::Proxy => "proxy",
                Net::Other => "other",
            },
        }),
        Fault::Blocked { status, .. } => json!({ "kind": "blocked", "httpStatus": status }),
        Fault::Server { status, .. } => json!({ "kind": "server", "httpStatus": status }),
        Fault::Unexpected { .. } => json!({ "kind": "unexpected" }),
        Fault::Interrupted { have, total } => {
            json!({ "kind": "interrupted", "haveBytes": have, "totalBytes": total })
        }
        Fault::Corrupt => json!({ "kind": "corrupt" }),
        Fault::Untrusted(d) => json!({
            "kind": "untrusted",
            "reason": match d {
                Distrust::Signer { .. } => "signer",
                Distrust::Unsigned { .. } => "unsigned",
                Distrust::Rule => "rule",
            },
        }),
        Fault::NoSpace { need, free } => {
            json!({ "kind": "no_space", "needBytes": need, "freeBytes": free })
        }
        Fault::DiskFull => json!({ "kind": "disk_full" }),
        Fault::NoMemory => json!({ "kind": "no_memory" }),
        // Omit raw OS/process free-text messages and stderr completely.
        Fault::Write(_) => json!({ "kind": "write" }),
        Fault::Dirs(what) => json!({ "kind": "dirs", "what": what }),
        Fault::Busy => json!({ "kind": "busy" }),
        Fault::Launch(_) => json!({ "kind": "launch" }),
        Fault::Prevented(_) => json!({ "kind": "prevented" }),
        Fault::Damaged(code) => json!({ "kind": "damaged", "code": code }),
        Fault::Exited(code) => json!({ "kind": "exited", "code": code }),
        Fault::Stopped { ended, stderr } => json!({
            "kind": "stopped",
            "ended": ended.map(|e| e.to_string()),
            "hasStderr": stderr.as_ref().is_some_and(|s| !s.is_empty()),
        }),
        Fault::OutOfMemory => json!({ "kind": "out_of_memory" }),
        Fault::Hung => json!({ "kind": "hung" }),
    }
}

/// Validates a bounded semver string (e.g. `1.2.3-beta.1+abc1234`) or 7..=40-char hex commit hash.
pub(super) fn sanitize_version_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 40 {
        return None;
    }
    if trimmed.len() >= 7 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(trimmed.to_owned());
    }
    if trimmed.len() > 32 || trimmed.contains("..") {
        return None;
    }
    let body = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    let starts_digit = body.as_bytes().first().is_some_and(u8::is_ascii_digit);
    let has_dot = body.contains('.');
    let valid_chars = body
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'));
    (starts_digit && has_dot && valid_chars).then(|| trimmed.to_owned())
}

pub fn sanitize_safe_id(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len || trimmed.contains("..") {
        return None;
    }
    let ok = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    ok.then(|| trimmed.to_owned())
}

fn sanitize_basename(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    if base.is_empty() || base.len() > 64 || base == "." || base == ".." || base.contains("..") {
        return None;
    }
    let ok = base
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then(|| base.to_owned())
}
