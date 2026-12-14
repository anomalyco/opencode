//! Anonymized structured diagnostic JSON builders for `Export Logs`.
//!
//! Captures lightweight, owned, `Send + 'static` JSON snapshots on the UI thread in `< 1 ms`
//! without touching disk or starting background samplers. Worker-thread finalization adds
//! disk-backed fallback metadata (`browser.json` installed version, `crash.json` `last-exit.bin`
//! fallback) and runs every JSON document through [`super::redact::Redactor::redact_json`].

use std::path::Path;

use browser_pane::{
    BrowserHost, Distrust, ENGINE_REVISION, EngineStatus, Fault, Net, PauseReason, TabResidency,
};
use opencode_feature_settings::{CODE_FONTS, Choice, Settings, TERMINAL_FONTS, UI_FONTS};
use opencode_plugin_spec::ConsoleLevel;
use opencode_servers::ServerConn;
use opencode_servers::health::{Health, ProbeResult};
use rune::Tracked;
use serde_json::{Map, Value, json};

use super::archive::{arch, platform, read_small_file_nofollow};
use super::perf_export::pacing_str;
use super::perf_v1::build_perf_pair;
use super::redact::Redactor;
use crate::App;
use crate::launch::last_exit::{
    self, FLAG_HEAP_ALLOC, FLAG_OS_EXCEPTION, FLAG_PANIC, Previous, RECORD_BYTES, Reason,
};
use crate::plugin_host::{Life, Tier};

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
    pub(super) previous_exit: Option<Previous>,
}

/// Captures all structured diagnostic snapshots synchronously on the UI thread (zero disk I/O).
pub(super) fn capture(app: &App, iso: &str) -> DiagnosticBundle {
    let (perf, perf_v1) = build_perf_pair(app, iso);
    DiagnosticBundle {
        perf,
        perf_v1,
        system: build_system_json(app),
        settings: build_settings_json(&app.settings),
        plugins: build_plugins_json(app, iso),
        servers: build_servers_json(app),
        browser: build_browser_json(app),
        previous_exit: last_exit::peek_previous(),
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
) -> Vec<(&'static str, Vec<u8>)> {
    if let Some(obj) = bundle.browser.as_object_mut() {
        obj.insert(
            "installedVersion".into(),
            json!(installed_browser_version().as_deref().and_then(sanitize_version_str)),
        );
    }
    let crash = build_crash_json(bundle.previous_exit, iso, data_dir, logs_dir);

    let mut docs: [(&'static str, Value); 8] = [
        ("perf.json", bundle.perf),
        ("perf/rune-perf-v1.json", bundle.perf_v1),
        ("system.json", bundle.system),
        ("settings.json", bundle.settings),
        ("plugins.json", bundle.plugins),
        ("servers.json", bundle.servers),
        ("browser.json", bundle.browser),
        ("crash.json", crash),
    ];
    let mut out = Vec::with_capacity(docs.len());
    for (name, val) in &mut docs {
        redactor.redact_json(val);
        let bytes = serde_json::to_string_pretty(val).unwrap_or_default().into_bytes();
        out.push((*name, bytes));
    }
    out
}

fn build_system_json(app: &App) -> Value {
    let win_id = Tracked::untracked(&app.window).id.clone();
    let handle = crate::windows::handle(&win_id);
    let surface_pacing = handle.as_ref().map(|h| pacing_str(h.surface_stats().pacing));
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
    let display_hz = app
        .kernel
        .slots
        .try_untracked(&crate::app::DISPLAY_HZ)
        .and_then(|d| d.0.get());
    let plugins = Tracked::untracked(&app.plugins);
    let notes = rune::marks::notes();
    let find_note = |key: &str| notes.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let logical_cpus = std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get);
    let cli_version =
        crate::servers::sidecar::cached_cli_version().as_deref().and_then(sanitize_version_str);
    let theme = sanitize_safe_id(&app.settings.theme, 64).unwrap_or_else(|| "<custom>".to_owned());

    json!({
        "schema": "opencode.export.system.v1",
        "app": {
            "name": crate::launch::window_title(),
            "version": crate::updater::build_version(),
            "channel": crate::updater::build_channel(),
            "commit": crate::updater::build_commit(),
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
        "activeDisplayHz": display_hz,
        "windowScale": crate::windows::view_scale(app),
        "windowCount": crate::windows::host_window_count(),
        "renderer": {
            "adapter": find_note("adapter"),
            "uber": find_note("uber"),
            "gpuWindowWhy": find_note("gpu.window.why"),
            "cpuFirstNeedsGpu": find_note("cpu_first.needs_gpu"),
            "videoDecoder": find_note("video.decoder"),
            "videoPictures": find_note("video.pictures"),
            "gpuReady": rune::gpu_ready_instant().is_some(),
            "surfacePacing": surface_pacing,
            "textRenderer": app.settings.text_renderer.name(),
        },
        "preferences": {
            "dark": plugins.dark.get(),
            "scheme": app.settings.scheme.name(),
            "reduceMotion": app.settings.reduce_motion.name(),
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

/// Builds `settings.json` strictly from an explicit typed allowlist of safe non-PII appearance,
/// editor, layout, and perf fields (never starting from raw `Settings::to_json()`).
fn build_settings_json(st: &Settings) -> Value {
    let ui_font = if st.ui_font_name.is_empty() {
        UI_FONTS[st.ui_font.min(UI_FONTS.len() - 1)].name
    } else {
        UI_FONTS
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(&st.ui_font_name))
            .map_or("<custom>", |f| f.name)
    };
    let code_font = if st.code_font_name.is_empty() {
        CODE_FONTS[st.code_font.min(CODE_FONTS.len() - 1)].name
    } else {
        CODE_FONTS
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(&st.code_font_name))
            .map_or("<custom>", |f| f.name)
    };
    let terminal_font = TERMINAL_FONTS
        .get(st.terminal_font)
        .copied()
        .unwrap_or(TERMINAL_FONTS[0]);
    let terminal_font_custom = !st.terminal_font_name.is_empty()
        && !TERMINAL_FONTS
            .iter()
            .any(|f| f.eq_ignore_ascii_case(&st.terminal_font_name));
    let theme = sanitize_safe_id(&st.theme, 64).unwrap_or_else(|| "<custom>".to_owned());
    let language = st
        .language
        .as_deref()
        .filter(|l| opencode_i18n::locales().iter().any(|loc| loc.id() == *l));

    let mut s = Map::with_capacity(56);
    s.insert("appearance".into(), st.scheme.name().into());
    s.insert("theme".into(), theme.into());
    s.insert("reduceMotion".into(), st.reduce_motion.name().into());
    s.insert("textRenderer".into(), st.text_renderer.name().into());
    s.insert("uiFont".into(), ui_font.into());
    s.insert("codeFont".into(), code_font.into());
    s.insert("terminalFont".into(), terminal_font.into());
    s.insert("terminalFontCustom".into(), terminal_font_custom.into());
    s.insert("pinchZoom".into(), st.pinch_zoom.into());
    s.insert("readability".into(), st.readability().into());
    s.insert("smoothTimelineV2".into(), st.smooth_timeline().into());
    s.insert("styledMenus".into(), st.styled_menus().into());
    s.insert("timelineTiles".into(), st.timeline_tiles().into());
    s.insert("tabLayout".into(), st.tab_layout.name().into());
    s.insert("effectiveTabLayout".into(), st.effective_tab_layout().name().into());
    s.insert("navigation".into(), st.navigation.name().into());
    s.insert("tabGrouping".into(), st.tab_grouping.name().into());
    s.insert("sharedSidePanel".into(), st.shared_side_panel.into());
    s.insert("sidebarOrganize".into(), st.sidebar_organize.name().into());
    s.insert("mobileDiffWrap".into(), st.mobile_diff_wrap.into());
    s.insert("mobileTitlebarPosition".into(), st.mobile_titlebar.name().into());
    s.insert("tabGroups".into(), st.tab_groups().into());
    s.insert("sidebarSections".into(), st.sidebar_sections().into());
    s.insert("snoozeTabs".into(), st.snooze_tabs().into());
    s.insert(
        "newNavigation".into(),
        json!({
            "enabled": st.new_navigation.enabled,
            "mode": st.new_navigation.mode.name(),
            "tabPosition": st.new_navigation.tab_position.name(),
            "groupBy": st.new_navigation.group_by.name(),
            "rowDetails": st.new_navigation.row_details.name(),
            "show": st.new_navigation.show.name(),
            "showDays": st.new_navigation.show_days,
            "subagents": st.new_navigation.subagents,
            "archived": st.new_navigation.archived,
            "runningAtBottom": st.new_navigation.running_at_bottom,
            "autoArchive": st.new_navigation.auto_archive.name(),
        }),
    );
    s.insert("showAgentPicker".into(), st.show_agent.into());
    s.insert("foldUserMessages".into(), st.fold_user.into());
    s.insert("followUpBehavior".into(), st.follow_up.name().into());
    s.insert("questionSubmitKey".into(), st.question_submit.name().into());
    s.insert("questionComposer".into(), st.question_composer().into());
    s.insert("newCodeModeTimeline".into(), st.new_code_mode_timeline().into());
    s.insert("transcriptMedia".into(), st.transcript_media().into());
    s.insert("modelPresets".into(), st.model_presets().into());
    s.insert("modelPresetsList".into(), st.model_presets_list().into());
    s.insert("modelRoles".into(), st.model_roles().into());
    s.insert("timelineDetail".into(), st.timeline_detail.to_json());
    s.insert("timelineWidth".into(), st.timeline_width.name().into());
    s.insert("backgroundActivity".into(), st.background_activity.name().into());
    s.insert("showTurnDiffs".into(), st.turn_diffs.into());
    s.insert("wrapCodeBlocks".into(), st.wrap_code_blocks.into());
    s.insert("scrollToBottomOnSubmit".into(), st.scroll_to_bottom_on_submit.into());
    s.insert("fileLinks".into(), st.file_links.name().into());
    s.insert("spellcheck".into(), st.spellcheck.into());
    s.insert("spellcheckLanguageCount".into(), st.spellcheck_languages.len().into());
    s.insert("language".into(), language.map_or(Value::Null, Value::from));
    s.insert(
        "terminal".into(),
        json!({
            "placement": st.terminal_placement.name(),
            "optionAsMeta": st.terminal_option_meta,
            "marksCount": st.terminal_marks.len(),
            "leaderKeySet": st.terminal_leader_key().is_some(),
        }),
    );
    s.insert(
        "workspaces".into(),
        json!({
            "startIn": st.start_in.name(),
            "worktree": st.worktree.name(),
            "lastUsedCount": st.last_used.len(),
        }),
    );
    s.insert("developer".into(), json!({ "rewind": st.record_glitches }));
    s.insert("keepServiceRunning".into(), st.keep_service_running.into());
    s.insert("disableLocalServer".into(), st.disable_local_server.into());
    s.insert("keepScreenActive".into(), st.keep_screen_active.into());
    s.insert("notifications".into(), st.notify.to_json());
    s.insert("soundsInterfaceEnabled".into(), st.sounds.interface.into());
    s.insert(
        "permissions".into(),
        json!({
            "autoApprove": st.auto_accept,
            "projectOverridesCount": st.project_auto_accept.len(),
        }),
    );
    s.insert("customKeybindsCount".into(), st.keybinds.len().into());
    json!({ "schema": "opencode.export.settings.v1", "settings": Value::Object(s) })
}

fn build_plugins_json(app: &App, iso: &str) -> Value {
    let plugins = Tracked::untracked(&app.plugins);
    let installed: Vec<Value> = plugins
        .list
        .iter()
        .map(|p| {
            let tier = match p.tier {
                Tier::Dev => "dev",
                Tier::Override => "override",
                Tier::Bundled => "bundled",
                Tier::User => "installed",
                Tier::Package => "package",
            };
            let (status, enabled, has_error) = match &p.life {
                Life::Discovered => ("discovered", true, false),
                Life::Refused(_) => ("refused", false, true),
                Life::AwaitingTrust => ("awaiting_trust", false, false),
                Life::Disabled => ("disabled", false, false),
                Life::Dormant => ("dormant", true, false),
                Life::Loading => ("loading", true, false),
                Life::Running(_) => ("running", true, false),
                Life::Reloading(_) => ("reloading", true, false),
                Life::Errored { .. } => ("errored", true, true),
            };
            json!({
                "id": sanitize_safe_id(&p.manifest.id, 64),
                "version": sanitize_safe_id(&p.manifest.version, 40),
                "tier": tier,
                "enabled": enabled,
                "status": status,
                "failedSlotsCount": p.half.failed.borrow().len(),
                "memoryBytes": p.memory_bytes(),
                "hasError": has_error,
            })
        })
        .collect();

    let all_lines = crate::plugin_host::console::lines(app);
    let mut total_error_count = 0i64;
    let mut total_warn_count = 0i64;
    let filtered: Vec<_> = all_lines
        .into_iter()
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

fn build_servers_json(app: &App) -> Value {
    let entries = crate::servers::registry::list(app);
    let listed = crate::servers::runtime::listed();
    let mut local_count = 0usize;
    let mut remote_count = 0usize;
    let mut plugin_server_count = 0usize;

    let servers: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let key = entry.key();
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
            let signed_out = listed.iter().any(|l| l.key == key && l.signed_out);
            let (status, raw_version) = match crate::servers::health::get(&key) {
                Some(Health::Probe(ProbeResult::Healthy { version, .. })) => ("healthy", version),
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
            let server_version = raw_version.as_deref().and_then(sanitize_version_str);
            json!({
                "index": index,
                "kind": if is_local { "local" } else { "remote" },
                "transport": transport,
                "pluginId": plugin_id,
                "managed": managed,
                "signedOut": signed_out,
                "status": status,
                "version": server_version,
            })
        })
        .collect();

    json!({
        "schema": "opencode.export.servers.v1",
        "localServerDisabled": crate::servers::local_server_disabled(),
        "sidecarManaged": crate::servers::sidecar::managed(),
        "total": servers.len(),
        "localCount": local_count,
        "remoteCount": remote_count,
        "pluginServerCount": plugin_server_count,
        "servers": servers,
    })
}

fn build_browser_json(app: &App) -> Value {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let host = &browser.host;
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
    let pane_count = browser.panel_surfaces.try_borrow().map_or(0, |ps| ps.len());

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
        "paneCount": pane_count,
        "tabGroupCount": browser.session_tabs.len(),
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

fn build_crash_json(
    previous_in_memory: Option<Previous>,
    iso: &str,
    data_dir: Option<&Path>,
    logs_dir: Option<&Path>,
) -> Value {
    let from_disk = || -> Option<Previous> {
        let path = data_dir?.join("last-exit.bin");
        let bytes = read_small_file_nofollow(&path, RECORD_BYTES as u64)?;
        let arr: [u8; RECORD_BYTES] = bytes.as_slice().try_into().ok()?;
        last_exit::decode_record(&arr, false).map(|(p, _)| p)
    };
    let holds = opencode_storage::holds_profile();
    let holds_profile = holds == Some(true);
    let (source, previous) = match previous_in_memory {
        Some(prev) => ("in_memory", Some(prev)),
        None => ("disk_fallback", from_disk()),
    };
    let last_fault_present = logs_dir.is_some_and(|d| d.join("last-fault.txt").is_file());
    // When this process does NOT hold the profile lease and reads a live `Running` record on disk,
    // label it as `active_peer_running` / `liveCurrentProcess` instead of a false `interrupted`.
    let peer_running =
        source == "disk_fallback" && !holds_profile && matches!(previous, Some(Previous::Interrupted { .. }));
    let (record_kind, live_current, previous_exit) = if peer_running
        && let Some(Previous::Interrupted { pid: _, seq }) = previous
    {
        (
            "active_peer_running",
            json!({ "status": "running", "seq": seq }),
            Value::Null,
        )
    } else {
        // Explicitly omit raw PIDs (`pid`) and `session_hash` from exported crash metadata.
        let record = match previous {
            None => json!({ "status": "none" }),
            Some(Previous::Clean) => json!({ "status": "clean" }),
            Some(Previous::Interrupted { pid: _, seq }) => json!({
                "status": "interrupted",
                "seq": seq,
            }),
            Some(Previous::Ended {
                reason,
                flags,
                code,
                pid: _,
                requested_bytes,
                avail_commit_bytes,
                seq,
                session_hash: _,
                consecutive,
                opened_home,
            }) => {
                let reason_str = match reason {
                    Reason::OutOfMemory => "out_of_memory",
                    Reason::StackOverflow => "stack_overflow",
                    Reason::Fatal => "fatal",
                };
                let flag_kind = match flags {
                    FLAG_HEAP_ALLOC => "heap_alloc",
                    FLAG_OS_EXCEPTION => "os_exception",
                    FLAG_PANIC => "panic",
                    _ => "unknown",
                };
                json!({
                    "status": "ended",
                    "reason": reason_str,
                    "flagKind": flag_kind,
                    "code": code,
                    "requestedBytes": requested_bytes,
                    "availCommitBytes": (avail_commit_bytes != u64::MAX).then_some(avail_commit_bytes),
                    "seq": seq,
                    "consecutive": consecutive,
                    "openedHome": opened_home,
                })
            }
        };
        let kind = if source == "in_memory" { "previous_exit" } else { "disk_record" };
        (kind, Value::Null, record)
    };
    json!({
        "schema": "opencode.export.crash.v1",
        "capturedAt": iso,
        "version": crate::updater::build_version(),
        "channel": crate::updater::build_channel(),
        "commit": crate::updater::build_commit(),
        "holdsProfile": holds_profile,
        "source": source,
        "recordKind": record_kind,
        "lastFaultLogPresent": last_fault_present,
        "liveCurrentProcess": live_current,
        "previousExit": previous_exit,
    })
}

/// Validates a bounded semver string (e.g. `1.2.3-beta.1+abc1234`) or 7..=40-char hex commit hash.
fn sanitize_version_str(raw: &str) -> Option<String> {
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

fn sanitize_safe_id(raw: &str, max_len: usize) -> Option<String> {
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
