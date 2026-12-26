//! Desktop host adapter for `opencode-feature-updater` (`features/updater`).
//!
//! Keeps `build_channel`, `build_version`, and `build_commit` (including the `.rdata`
//! `OPENCODE_RUNE_BUILD_STAMP` provenance record) inside `apps/desktop` so release
//! verification reads the desktop crate's own build environment. On `wasm32`, the native
//! self-updater crate is omitted and the plugin `Updater` service reports no updater.

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_feature_updater::{
    BuildInfo, DiagnosticSnapshot, Polled, StateView, Updater, UpdaterConfig, UpdaterHost,
    arm_relaunch_on_quit, diagnostic_snapshot, finish_quit, flush_quit_timing, handoff_quit,
    installs_on_quit, mark_quit_timing, mark_quit_timing_once, poll, poll_owed,
    read_store_diagnostic_with, shared_enabled, supports_install_on_quit, wake_seq,
};

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn has_pending_wake() -> bool { opencode_feature_updater::has_pending_wake() || PENDING_DIALOG_INSTALL.load(std::sync::atomic::Ordering::Acquire) }

#[cfg(target_arch = "wasm32")]
pub fn shared_enabled() -> bool { false }
#[cfg(target_arch = "wasm32")]
pub fn supports_install_on_quit(_: &App) -> bool { false }
#[cfg(target_arch = "wasm32")]
pub fn wake_seq() -> u64 { 0 }
#[cfg(target_arch = "wasm32")]
pub fn handoff_quit() -> bool { false }

#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{Feature, KernelBuilder};
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::bindings::{EncodeData, TypedCompleter};
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_spec::{UpdaterPhase, UpdaterStage, UpdaterState};
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::Data;

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
#[path = "updater_progress.rs"]
mod progress;

#[cfg(target_arch = "wasm32")]
#[path = "web_updater.rs"]
mod web;
#[cfg(target_arch = "wasm32")]
pub use self::web::UpdaterFeature;
#[cfg(target_arch = "wasm32")]
pub(crate) use self::web::is_idle as web_updater_is_idle;

/// Titlebar / sidebar pill payload for a waiting browser / PWA service-worker update.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct WebUpdatePill {
    pub label: String,
    pub title: String,
    pub busy: bool,
}

/// A button of the toast a check someone asked for ends in (`updater_progress.rs`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateButton {
    /// Update Ready's Restart Now.
    Restart,
    /// Update Available's Download OpenCode.
    Download,
    Later,
    /// A failed check's Retry.
    Retry,
}

/// What the app menu's Check for Updates… item says and does, by the updater's discrete phase.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub enum MenuItem {
    /// Check for Updates…
    #[default]
    Check,
    Checking,
    Downloading,
    /// Patching, unpacking or verifying a download, or installing.
    Preparing,
    /// Restart to Update (<version>)…: installs.
    Restart(String),
    /// Download Update (<version>)…: opens the download.
    Download(String),
}

/// The `updater` plugin's message `key` in the current language, else `fallback`.
pub(crate) fn msg(key: &str, fallback: &str) -> String {
    let lang = opencode_i18n::locale().id();
    crate::plugin_host::sources::builtin_message("updater", lang, key).unwrap_or(fallback).to_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn state_from_view(view: StateView) -> UpdaterState {
    UpdaterState {
        phase: UpdaterPhase::parse(view.phase).unwrap_or(UpdaterPhase::Error),
        version: view.version,
        progress: view.progress,
        notes: None,
        error: view.error,
        stage: view.stage.and_then(|stage| UpdaterStage::parse(stage.as_str())),
        bytes_downloaded: view.bytes_downloaded.and_then(|b| i64::try_from(b).ok()),
        total_bytes: view.total_bytes.and_then(|b| i64::try_from(b).ok()),
        staging_version: view.staging_version,
        supports_install_on_quit: view.supports_install_on_quit,
    }
}

/// Where the updater stands, as a typed contract `UpdaterState` (`None` when unavailable).
#[cfg(not(target_arch = "wasm32"))]
pub fn state_record(s: &App) -> Option<UpdaterState> {
    opencode_feature_updater::state_view(s).map(state_from_view)
}

/// Where the updater stands, as the `UpdaterState` plugin record (`Data::Nil` when unavailable).
#[cfg(not(target_arch = "wasm32"))]
pub fn state_data(s: &App) -> Data {
    state_record(s).encode_data()
}

/// `Updater:CheckAsync()`: checks now and completes `done` with the `UpdaterState` record.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_async(s: &App, done: TypedCompleter<UpdaterState>) {
    opencode_feature_updater::check_with(s, move |view| match view {
        Some(v) => done.resolve(state_from_view(v)),
        // Preserve legacy `null` settlement if `features/updater` drops a waiting check ticket.
        None => done.into_raw().complete(Data::Nil),
    });
}

/// `Updater:InstallAsync()`: restarts into the ready version or opens a required download;
/// resolves `done` with `None` (`null`) on hand-off or an error string.
#[cfg(not(target_arch = "wasm32"))]
pub fn install_async(s: &App, done: TypedCompleter<Option<String>>) {
    opencode_feature_updater::install_with(s, move |err| {
        done.resolve(err);
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_version(raw: &str) -> String {
    raw.trim().chars().filter(|c| !c.is_control()).take(64).collect()
}

#[cfg(not(target_arch = "wasm32"))]
struct DialogGuard;

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DialogGuard {
    fn drop(&mut self) {
        CHECK_DIALOG_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Checks for updates because someone asked (the app menu on non-beta channels, ≡ › Help, the
/// palette, Settings › Updates). A window that shows says how the check goes in a progress toast
/// (`updater_progress.rs`); asking again while it runs brings that toast to the front. With no
/// window showing (macOS keeps running after the last one closes), the outcome is a native OS
/// dialog, as official reports it (`packages/gui-plugins/src/updater/main.ts:69-128`).
pub fn check_with_dialog(s: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::atomic::Ordering;
        use opencode_feature_updater::dialog;

        if opencode_feature_updater::is_suppressed() {
            return;
        }
        if !s.window.hidden {
            progress::request(s);
            return;
        }
        if CHECK_DIALOG_ACTIVE.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        let guard = DialogGuard;
        let err_title = msg("dialog.checkFailed.title", "Update Error");
        let err_msg = msg("dialog.checkFailed.message", "Update check failed.");
        let ok_title = msg("dialog.upToDate.title", "No Updates");
        let ok_msg = msg("dialog.upToDate.message", "You're up to date.");
        let installed_title = msg("section.title", "Updates");
        let installed_tpl = msg("toast.installed.description", "Version {{version}} is installed. It will run the next time you open OpenCode.");
        let ready_title = msg("dialog.ready.title", "Update Ready");
        let ready_tpl = msg("dialog.ready.message", "Update {{version}} downloaded. Restart now?");
        let avail_title = msg("dialog.available.title", "Update Available");
        let avail_tpl = msg("dialog.available.message", "OpenCode {{version}} is available to download.");
        let download_label = msg("action.download", "Download OpenCode");
        let restart_label = msg("dialog.restart", "Restart");
        let later_label = msg("dialog.later", "Later");
        let waker = (*s.waker).clone();
        opencode_feature_updater::check_with(s, move |view| {
            let guard = guard;
            let Some(view) = view else { return };
            match view.phase {
                "error" => {
                    std::thread::Builder::new().name("opencode-update-dialog".into()).spawn(move || {
                        let _guard = guard;
                        dialog::alert(dialog::Kind::Error, &err_title, &err_msg);
                    }).ok();
                }
                "up-to-date" => {
                    std::thread::Builder::new().name("opencode-update-dialog".into()).spawn(move || {
                        let _guard = guard;
                        dialog::alert(dialog::Kind::Info, &ok_title, &ok_msg);
                    }).ok();
                }
                // Another process put this version in place: nothing to restart into.
                "installed" => {
                    let version = sanitize_version(view.version.as_deref().unwrap_or_default());
                    let body = installed_tpl.replace("{{version}}", &version);
                    std::thread::Builder::new().name("opencode-update-dialog".into()).spawn(move || {
                        let _guard = guard;
                        dialog::alert(dialog::Kind::Info, &installed_title, &body);
                    }).ok();
                }
                "ready" => {
                    let version = sanitize_version(view.version.as_deref().unwrap_or_default());
                    let body = ready_tpl.replace("{{version}}", &version);
                    std::thread::Builder::new().name("opencode-update-dialog".into()).spawn(move || {
                        let _guard = guard;
                        if dialog::confirm(&ready_title, &body, &restart_label, &later_label) {
                            PENDING_DIALOG_INSTALL.store(true, Ordering::Release);
                            opencode_feature_updater::note_wake();
                            if let Some(w) = waker {
                                w();
                            }
                        }
                    }).ok();
                }
                "download-required" => {
                    let version = sanitize_version(view.version.as_deref().unwrap_or_default());
                    let body = avail_tpl.replace("{{version}}", &version);
                    std::thread::Builder::new().name("opencode-update-dialog".into()).spawn(move || {
                        let _guard = guard;
                        if dialog::confirm(&avail_title, &body, &download_label, &later_label) {
                            PENDING_DIALOG_INSTALL.store(true, Ordering::Release);
                            opencode_feature_updater::note_wake();
                            if let Some(w) = waker {
                                w();
                            }
                        }
                    }).ok();
                }
                _ => {}
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    let _ = s;
}

#[cfg(not(target_arch = "wasm32"))]
static CHECK_DIALOG_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
static PENDING_DIALOG_INSTALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static AUTO_CHECK_STORE_VER: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    static INSTALL_ON_QUIT_STORE_VER: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}

fn parse_bool_pref(raw: &str) -> Option<bool> {
    match raw.trim_matches([' ', '\t', '\n', '\r']) {
        "true" => Some(true),
        "false" => Some(false),
        trimmed if trimmed.starts_with('{') => {
            serde_json::from_str::<serde_json::Value>(trimmed).ok()?.as_object()?.get("enabled")?.as_bool()
        }
        _ => None,
    }
}

/// Syncs `plugin.updater` / `autoCheck` (`{"enabled": bool}` or bool, default `true`) into
/// `opencode_feature_updater::set_auto_check` whenever the store version changes
/// (`packages/gui-plugins/src/updater/main.ts:33-40`, `opencode#68277`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_auto_check_pref() {
    let ver = crate::plugin_host::services::store::store_version("updater", "autoCheck");
    let changed = AUTO_CHECK_STORE_VER.with(|v| {
        if v.get() == ver {
            false
        } else {
            v.set(ver);
            true
        }
    });
    if !changed {
        return;
    }
    let enabled = crate::plugin_host::stores::text("updater", "plugin.updater", "autoCheck")
        .and_then(|raw| parse_bool_pref(&raw))
        .unwrap_or(true);
    opencode_feature_updater::set_auto_check(enabled);
}

/// Syncs `plugin.updater` / `installOnQuit` (`{"enabled": bool}` or bool, default `false`) into
/// `opencode_feature_updater::set_install_on_quit` whenever the store version changes
/// (`packages/gui-plugins/src/updater/main.ts:33-68`, `opencode#66501`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_install_on_quit_pref() {
    let ver = crate::plugin_host::services::store::store_version("updater", "installOnQuit");
    let changed = INSTALL_ON_QUIT_STORE_VER.with(|v| {
        if v.get() == ver {
            false
        } else {
            v.set(ver);
            true
        }
    });
    if !changed {
        return;
    }
    let enabled = crate::plugin_host::stores::text("updater", "plugin.updater", "installOnQuit")
        .and_then(|raw| parse_bool_pref(&raw))
        .unwrap_or(false);
    opencode_feature_updater::set_install_on_quit(enabled);
}

/// Starts the update service after the first frame when this build updates itself.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_if_packaged(s: &mut App) {
    sync_auto_check_pref();
    sync_install_on_quit_pref();
    opencode_feature_updater::start_if_packaged(s);
}

/// Reactive revision of the updater's view and answers (`0` on `wasm32`, where no updater
/// runs): what plugin signals (`Updater.StateChanged`), polls and surface stamps follow. A
/// download's bytes never move it ([`progress_revision_untracked`]).
pub(crate) fn revision(s: &App) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.get(&UPDATER).revision()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        0
    }
}

/// Untracked revision of the updater service for stamp hashing (`0` on `wasm32`).
pub(crate) fn revision_untracked(s: &App) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.untracked(&UPDATER).revision()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        0
    }
}

/// Moves as a check someone waits on stages its release (`0` on `wasm32`): only Settings ›
/// Updates redraws on it; the progress toast and pill follow the updater's poll themselves.
pub(crate) fn progress_revision_untracked(s: &App) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.untracked(&UPDATER).progress_revision()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        0
    }
}

/// The titlebar pill's words while a check someone asked for runs on behind its closed toast.
pub(crate) fn progress_pill(app: &App) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        progress::pill_label(app)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        None
    }
}

/// The browser / PWA titlebar pill while a newer service-worker build is ready or reloading.
pub(crate) fn web_update_pill(app: &App) -> Option<WebUpdatePill> {
    #[cfg(target_arch = "wasm32")]
    {
        web::pill(app)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = app;
        None
    }
}

/// The browser / PWA update titlebar pill was pressed: apply the waiting service worker.
pub(crate) fn web_update_pill_pressed(s: &mut App, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    web::pill_pressed(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (s, tx);
}

/// Settings › Updates' description line while a download or staging step runs.
pub(crate) fn progress_summary(app: &App) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        progress::summary(app)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        None
    }
}

/// The progress pill was pressed: the check's toast shows again.
pub(crate) fn progress_pill_pressed(s: &mut App, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    progress::pill_pressed(s, tx);
    #[cfg(target_arch = "wasm32")]
    let _ = (s, tx);
}

/// Toast `id` left the stack.
pub(crate) fn toast_closed(s: &mut App, id: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    progress::toast_closed(s, id);
    #[cfg(target_arch = "wasm32")]
    web::toast_closed(s, id);
}

/// A button of a check's result toast was pressed.
pub(crate) fn toast_pressed(s: &mut App, id: u64, button: UpdateButton, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    progress::pressed(s, id, button, tx);
    #[cfg(target_arch = "wasm32")]
    web::toast_pressed(s, id, button, tx);
}

/// The app menu's Check for Updates… item now.
pub(crate) fn menu_item() -> MenuItem {
    #[cfg(not(target_arch = "wasm32"))]
    {
        progress::menu_item()
    }
    #[cfg(target_arch = "wasm32")]
    {
        MenuItem::Check
    }
}

/// The words of the app menu's `item`; `None` keeps the plugin's own (Check for Updates…).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn menu_label(item: &MenuItem) -> Option<String> {
    Some(match item {
        MenuItem::Check => return None,
        MenuItem::Checking => msg("menu.checking", "Checking for Updates…"),
        MenuItem::Downloading => msg("menu.downloading", "Downloading Update…"),
        MenuItem::Preparing => msg("menu.preparing", "Preparing Update…"),
        MenuItem::Restart(v) => msg("menu.restart", "Restart to Update ({{version}})…").replace("{{version}}", &sanitize_label(v)),
        MenuItem::Download(v) => msg("menu.download", "Download Update ({{version}})…").replace("{{version}}", &sanitize_label(v)),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_label(raw: &str) -> String {
    raw.trim().chars().filter(|c| !c.is_control()).take(64).collect()
}

/// The app menu's Check for Updates… item was chosen: Restart to Update installs, Download
/// Update opens the download, and the rest checks or brings the check's toast back.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_menu(s: &mut App) {
    match menu_item() {
        MenuItem::Restart(_) | MenuItem::Download(_) if !opencode_feature_updater::is_suppressed() => progress::install(s),
        _ => check_with_dialog(s),
    }
}

/// Staged or required update version string while an update pill is shown (`None` otherwise or on `wasm32`).
pub(crate) fn pending_version_untracked(s: &App) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.untracked(&UPDATER).service().and_then(|svc| match &svc.borrow().snapshot().state {
            opencode_feature_updater::machine::View::Ready(v)
            | opencode_feature_updater::machine::View::DownloadRequired(v)
            | opencode_feature_updater::machine::View::Installing(v) => Some(v.clone()),
            _ => None,
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        None
    }
}

/// Mirrors `whatsnew.isDevVersion` in `plugins/updater/whatsnew.js`.
fn is_dev_version(version: &str) -> bool {
    let trimmed = version.trim();
    let stripped = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    if stripped.is_empty() { return false; }
    let lower = stripped.to_ascii_lowercase();
    if lower.strip_prefix("0.0.0").is_some_and(|r| r.is_empty() || r.starts_with(['-', '~'])) {
        return true;
    }
    let bytes = lower.as_bytes();
    let sep = |b: u8| matches!(b, b'-' | b'.' | b'~' | b'+');
    ["dev", "alpha", "canary", "nightly"].into_iter().any(|tag| {
        let mut start = 0;
        while let Some(rel) = lower[start..].find(tag) {
            let i = start + rel;
            if (i == 0 || sep(bytes[i - 1]))
                && bytes.get(i + tag.len()).is_none_or(|&b| sep(b) || b.is_ascii_digit())
            {
                return true;
            }
            start = i + 1;
        }
        false
    })
}

fn whats_new_needed(settle: bool) -> bool {
    let version = build_version().trim();
    if version.is_empty() { return false; }
    if !crate::plugin_host::stores::answers_for("updater") { return true; }
    let raw = crate::plugin_host::stores::text("updater", "plugin.updater", "seen");
    let parsed = raw.as_deref().and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    let obj = parsed.as_ref().and_then(serde_json::Value::as_object);
    let prev_ver = obj.and_then(|o| o.get("version")).and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    if prev_ver == Some(version) { return false; }
    let notes_on = crate::plugin_host::stores::text("updater", "plugin.updater", "releaseNotes")
        .and_then(|s| parse_bool_pref(&s))
        .unwrap_or(true);
    if prev_ver.is_some() && notes_on && build_channel() != "dev" && !is_dev_version(version) {
        return true;
    }
    if settle {
        let json = match obj.and_then(|o| o.get("tag")).and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            Some(tag) => serde_json::json!({ "version": version, "tag": tag }).to_string(),
            None => serde_json::json!({ "version": version }).to_string(),
        };
        if crate::plugin_host::stores::set("plugin.updater", "seen", json) {
            crate::plugin_host::services::store::store_changed("updater", "seen");
        }
    }
    false
}

/// Read-only check for whether the updater's window half still needs to fetch What's New
/// (`seen` vs `App.Version`), mirroring `plugins/updater/init.js`.
pub(crate) fn needs_whats_new() -> bool { whats_new_needed(false) }

/// Like [`needs_whats_new`], and when `plugin.updater` is hydrated on a no-fetch path (first run,
/// release notes off, `dev` channel, or dev/prerelease version), writes `seen` natively
/// (preserving any non-empty `tag`) so an enabled dormant `updater` stays at `Wait::FirstUse`.
pub(crate) fn settle_whats_new() -> bool { whats_new_needed(true) }

/// Running version shown in Settings › About (bundle version once reported, else build version).
pub(crate) fn display_version(s: &App) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let updater = s.kernel.slots.get(&UPDATER);
        if updater.version.is_empty() {
            build_version().to_owned()
        } else {
            updater.version.clone()
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        build_version().to_owned()
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub mod apply {
    pub fn run_if_asked() {
        // Populate build provenance and updates_dir before early `--apply-update` / Linux CLI
        // handlers build host `LinuxUpdateConfig` or `SupervisorOptions`.
        super::init();
        #[cfg(windows)]
        {
            // Leave standby image warming to `rune-update`'s supervisor; premature unchunked
            // `PrefetchVirtualMemory` here stalls helper entry / exit wait by ~150-207 ms on Windows.
            opencode_feature_updater::apply::run_if_asked_with(crate::dirs::data, crate::launch::product);
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            opencode_feature_updater::apply::run_if_asked_with(crate::dirs::data);
        }
    }
}

pub fn build_channel() -> &'static str {
    match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
        Some(ch) if !ch.is_empty() => ch,
        _ => "local",
    }
}

/// This build's version: `OPENCODE_RUNE_VERSION` when the build set it, else the crate's.
pub fn build_version() -> &'static str {
    match option_env!("OPENCODE_RUNE_VERSION") {
        Some(v) if !v.is_empty() => v,
        _ => env!("CARGO_PKG_VERSION"),
    }
}

/// The commit this build was made from (`build.rs`), when known. Kept in `.rdata` as
/// `{"sha":"<commit>"}` for binary provenance checks.
pub fn build_commit() -> Option<&'static str> {
    std::hint::black_box(option_env!("OPENCODE_RUNE_BUILD_STAMP"));
    option_env!("OPENCODE_RUNE_COMMIT").filter(|c| !c.is_empty())
}

#[cfg(not(target_arch = "wasm32"))]
fn request_update_quit(on_decision: Box<dyn FnOnce(bool) + Send>) -> bool {
    let Some(handle) = crate::windows::any_app_handle() else {
        return false;
    };
    handle.request_quit_then(rune::QuitReason::Update, on_decision);
    true
}

/// Configures the extracted updater crate with desktop's provenance and updates path.
pub fn init() {
    #[cfg(not(target_arch = "wasm32"))]
    opencode_feature_updater::configure(UpdaterConfig {
        build: BuildInfo {
            channel: build_channel(),
            version: build_version(),
            commit: build_commit(),
            product_name: crate::launch::window_title(),
        },
        updates_dir: crate::dirs::updates,
        plain_error: crate::status_toast::plain,
        rooted: crate::dirs::rooted,
        harness_writes: crate::harness_writes,
        request_quit: request_update_quit,
        #[cfg(target_os = "linux")]
        extra_share_files: crate::plugin_host::sources::bundled_catalog_share_files(),
        #[cfg(windows)]
        product: crate::launch::product,
    });
}

/// Explicit per-window state machine tracking which externally-installed version has already
/// woken this window, so the 10-minute background re-check (`Installed -> Checking -> Installed`
/// for the same version) does not re-wake a dormant `updater` VM and repeat the toast, while a
/// newer `Installed` version or any pill-visible phase wakes it immediately.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum InstalledNoticeState {
    #[default]
    None,
    Announced { version: String },
}

#[cfg(not(target_arch = "wasm32"))]
enum InstalledNoticeEvent<'a> {
    StateChanged(Option<&'a UpdaterState>),
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstalledNoticeEffect {
    None,
    Wake,
}

#[cfg(not(target_arch = "wasm32"))]
fn step_installed_notice(
    state: &mut InstalledNoticeState,
    event: InstalledNoticeEvent<'_>,
) -> InstalledNoticeEffect {
    let InstalledNoticeEvent::StateChanged(Some(st)) = event else {
        return InstalledNoticeEffect::None;
    };
    match st.phase {
        UpdaterPhase::Ready | UpdaterPhase::DownloadRequired | UpdaterPhase::Installing => {
            if matches!(state, InstalledNoticeState::Announced { version } if st.version.as_deref() != Some(version.as_str())) {
                *state = InstalledNoticeState::None;
            }
            InstalledNoticeEffect::Wake
        }
        UpdaterPhase::Installed => {
            let Some(v) = st.version.as_deref().filter(|v| !v.is_empty()) else {
                return InstalledNoticeEffect::None;
            };
            match state {
                InstalledNoticeState::Announced { version } if version == v => InstalledNoticeEffect::None,
                _ => {
                    *state = InstalledNoticeState::Announced { version: v.to_owned() };
                    InstalledNoticeEffect::Wake
                }
            }
        }
        UpdaterPhase::Checking | UpdaterPhase::Idle | UpdaterPhase::Error => InstalledNoticeEffect::None,
        UpdaterPhase::Disabled | UpdaterPhase::UpToDate | UpdaterPhase::Downloading => {
            *state = InstalledNoticeState::None;
            InstalledNoticeEffect::None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static UPDATER: opencode_kernel::Slot<Updater> = opencode_kernel::Slot::new();

#[cfg(not(target_arch = "wasm32"))]
static UPDATER_NOTICE: opencode_kernel::Slot<InstalledNoticeState> = opencode_kernel::Slot::new();

#[cfg(not(target_arch = "wasm32"))]
impl UpdaterHost for App {
    fn updater(&self) -> &Updater {
        self.kernel.slots.get(&UPDATER)
    }

    fn updater_mut(&mut self) -> &mut Updater {
        self.kernel.slots.get_mut(&UPDATER)
    }

    fn app_focused(&self) -> bool {
        crate::windows::app_focused(self)
    }
}

/// Kernel feature registration for the self-updater.
#[cfg(not(target_arch = "wasm32"))]
pub struct UpdaterFeature;

#[cfg(not(target_arch = "wasm32"))]
impl Feature<App> for UpdaterFeature {
    fn id(&self) -> &'static str {
        "feature.updater"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&UPDATER);
        builder.register_slot(&UPDATER_NOTICE);
        builder.register_slot(&progress::WATCH);
        builder.schedule(crate::tick::stage::INGEST_LOCAL, "updater.poll", |s, _, tx| {
            sync_auto_check_pref();
            sync_install_on_quit_pref();
            if PENDING_DIALOG_INSTALL.swap(false, std::sync::atomic::Ordering::AcqRel) && !opencode_feature_updater::is_suppressed() {
                let lang = opencode_i18n::locale().id();
                let err_title = crate::plugin_host::sources::builtin_message("updater", lang, "dialog.checkFailed.title")
                    .unwrap_or_else(|| opencode_i18n::t!("plugin.updater.dialog.checkFailed.title"))
                    .to_owned();
                opencode_feature_updater::install_with(s, move |err| {
                    if let Some(err) = err {
                        eprintln!("updater: menu dialog install failed: {err}");
                        if CHECK_DIALOG_ACTIVE.compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire).is_ok() {
                            let guard = DialogGuard;
                            std::thread::Builder::new().name("opencode-update-dialog".into()).spawn(move || {
                                let _guard = guard;
                                opencode_feature_updater::dialog::alert(opencode_feature_updater::dialog::Kind::Error, &err_title, &err);
                            }).ok();
                        }
                    }
                });
            }
            let polled = poll(s, tx);
            if polled == Polled::Changed && handoff_quit() { return true; }
            if polled != Polled::Unchanged { progress::changed(s, tx); }
            // Only the view or an answer moves what plugins hear: progress stays with the toast,
            // the pill and Settings › Updates.
            if polled == Polled::Changed {
                let state = state_record(s);
                let mut notice = s.kernel.slots.untracked(&UPDATER_NOTICE).clone();
                let effect = step_installed_notice(&mut notice, InstalledNoticeEvent::StateChanged(state.as_ref()));
                if notice != *s.kernel.slots.untracked(&UPDATER_NOTICE) { *s.kernel.slots.get_mut(&UPDATER_NOTICE) = notice; }
                if effect == InstalledNoticeEffect::Wake { crate::plugin_host::notify_updater_state_changed(s, tx); }
            }
            polled != Polled::Unchanged
        });
        builder.schedule(crate::tick::stage::PERSIST_FLUSH, "updater.poll_owed", |s, _, _| {
            poll_owed(s);
            false
        });
        builder.add_close("updater.closing", |s| {
            progress::closing(s);
            sync_install_on_quit_pref();
            s.kernel.slots.get_mut(&UPDATER).closing();
        });
    }
}
