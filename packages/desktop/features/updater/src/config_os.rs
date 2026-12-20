//! Per-OS `rune_update` platform and supervisor configuration builders.

use std::sync::Arc;

use rune_update::feed::allowed_update_url;
use rune_update::hooks::UpdateHooks;
use rune_update::machine::Target;
use rune_update::platform::{LastApplyFailure, Platform, Report};
use rune_update::store::UpdateStore;
use rune_update::transport::Transport;

#[cfg(any(windows, target_os = "macos"))]
use rune_update::feed::is_loopback_http;

#[cfg(target_os = "linux")]
use rune_update::config::UpdaterConfig as RuneUpdaterConfig;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::config::PREWARM_DATA_FILES;
#[cfg(target_os = "linux")]
use crate::config::debug_feed;
#[cfg(target_os = "macos")]
use crate::config::{
    EXCLUDED_SIBLING_BINARIES, GUI_EXE_NAMES, LEGACY_ENV_PREFIX, debug_skip_gatekeeper,
};
use crate::config::{
    OpenCodeUpdateHooks, active_service_url, build_feed, build_updater_config,
    format_raw_apply_error,
};
use crate::store::OpenCodeUpdateStore;
use crate::transport::NetTrustTransport;

/// Thin `Platform` decorator preserving OpenCode's localized user-facing check/apply errors
/// (`rune.updater.checkFailed` / `rune.updater.applyFailed`) while logging raw technical errors.
struct LocalizedPlatform {
    inner: Arc<dyn Platform>,
    #[cfg(windows)]
    windows: Option<Arc<rune_update::windows::WindowsPlatform>>,
}

impl Platform for LocalizedPlatform {
    fn version(&self) -> &str {
        self.inner.version()
    }

    fn check(&self) -> Result<Option<Target>, String> {
        self.inner.check().map_err(|why| {
            opencode_kernel::diag_eprintln!("updater: check failed: {why}");
            opencode_i18n::t!("rune.updater.checkFailed").into()
        })
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        self.inner.stage(report)
    }

    fn install(&self) -> Result<(), String> {
        self.inner.install()
    }

    fn install_with_click_epoch_us(&self, click_epoch_us: Option<u64>) -> Result<(), String> {
        self.inner.install_with_click_epoch_us(click_epoch_us)
    }

    fn relaunches(&self) -> bool {
        self.inner.relaunches()
    }

    fn supports_install_on_quit(&self) -> bool {
        self.inner.supports_install_on_quit()
    }

    fn installs_on_quit(&self) -> bool {
        self.inner.installs_on_quit()
    }

    fn install_on_quit(&self) {
        if crate::host::relaunch_on_quit() && !rune::session_ending() {
            #[cfg(windows)]
            if let Some(win) = &self.windows {
                match win.hand_off_child(true) {
                    Ok(Some(_child)) => crate::host::mark_quit_install_handed_off(),
                    Ok(None) => {}
                    Err(e) => opencode_kernel::diag_eprintln!("updater: couldn't install and relaunch on quit: {e}"),
                }
                return;
            }
            match self.inner.install() {
                Ok(()) => {
                    if !self.inner.relaunches() {
                        crate::host::mark_quit_install_handed_off();
                    }
                }
                Err(e) => opencode_kernel::diag_eprintln!("updater: couldn't install and relaunch on quit: {e}"),
            }
            return;
        }
        self.inner.install_on_quit();
    }

    fn auto_install(&self) -> bool {
        self.inner.auto_install()
    }

    fn external(&self) -> bool {
        self.inner.external()
    }

    fn external_install(&self, url: &str) -> Result<(), String> {
        self.inner.external_install(url)
    }

    fn external_install_system(&self, url: &str) -> Result<(), String> {
        self.inner.external_install_system(url)
    }

    fn fallback_download_url(&self) -> Option<String> {
        self.inner.fallback_download_url()
    }

    fn has_staged(&self) -> bool {
        self.inner.has_staged()
    }

    fn take_last_error(&self) -> Option<String> {
        // macOS and Windows already route through `OpenCodeUpdateHooks::format_error`; only format
        // unformatted raw strings (e.g. Linux `take_apply_failure`) so messages never double-format.
        self.inner
            .take_last_error()
            .map(|raw| format_raw_apply_error(&raw).unwrap_or(raw))
    }

    fn peek_last_apply_failure(&self) -> Option<LastApplyFailure> {
        self.inner.peek_last_apply_failure().map(localize_apply_failure)
    }

    fn clear_last_apply_failure(&self) {
        self.inner.clear_last_apply_failure();
    }

    fn take_last_apply_failure(&self) -> Option<LastApplyFailure> {
        self.inner.take_last_apply_failure().map(localize_apply_failure)
    }

    fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
        self.inner.pending_version_digest()
    }

    fn staged_digest(&self) -> Option<String> {
        self.inner.staged_digest()
    }

    fn is_install_intact(&self) -> bool {
        self.inner.is_install_intact()
    }

    fn stage_allows_external_fallback(&self) -> bool {
        self.inner.stage_allows_external_fallback()
    }
}

fn localize_apply_failure(mut f: LastApplyFailure) -> LastApplyFailure {
    if let Some(formatted) = format_raw_apply_error(&f.message) {
        f.message = formatted;
    }
    f
}

#[cfg(target_os = "macos")]
pub(crate) fn mac_warm_config() -> rune_update::macos::WarmConfig {
    rune_update::macos::WarmConfig {
        mac_dylib_prefix: Some("libopencode_layer_".to_owned()),
        mac_bundle_fonts: vec![
            "InterVariable.ttf".to_owned(),
            "OpenMono-Regular.ttf".to_owned(),
            "OpenMono-Bold.ttf".to_owned(),
            "OpenMono-Italic.ttf".to_owned(),
        ],
        data_files: PREWARM_DATA_FILES.iter().map(|s| (*s).to_owned()).collect(),
        disable_env_vars: vec!["OPENCODE_RUNE_IMAGE_PAGES".to_owned()],
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_supervisor_options() -> rune_update::macos::SupervisorOptions {
    let defaults = rune_update::macos::SupervisorOptions {
        legacy_env_prefix: Some(LEGACY_ENV_PREFIX.to_owned()),
        gui_exe_names: GUI_EXE_NAMES.iter().map(|s| (*s).to_owned()).collect(),
        excluded_sibling_binaries: EXCLUDED_SIBLING_BINARIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        warm: mac_warm_config(),
        launch_mode_env: Some("OPENCODE_RUNE_UPDATE_LAUNCH".to_owned()),
        ..rune_update::macos::SupervisorOptions::default()
    };
    defaults.merge_env()
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_package_name() -> &'static str {
    match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
        Some("stable") => "opencode",
        Some("dev") => "opencode-dev",
        Some("beta") => "opencode-rune",
        _ => "opencode-dev-local",
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_wm_class() -> &'static str {
    if let Some(id) = option_env!("OPENCODE_RUNE_BUNDLE_ID")
        && !id.is_empty()
    {
        return id;
    }
    match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
        Some("stable") => "ai.opencode.desktop",
        Some("dev") => "ai.opencode.desktop.dev",
        Some("beta") => "opencode-rune",
        _ => "ai.opencode.desktop.local",
    }
}

#[cfg(target_os = "linux")]
fn linux_url_scheme() -> String {
    if let Some(raw) = option_env!("OPENCODE_RUNE_URL_SCHEME")
        && !raw.is_empty()
    {
        return raw.to_ascii_lowercase();
    }
    match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
        Some("stable" | "dev") => "opencode".to_owned(),
        Some("beta") => "opencode-rune-beta".to_owned(),
        _ => "opencode-local".to_owned(),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn build_linux_config(
    updater: &RuneUpdaterConfig,
) -> rune_update::linux::LinuxUpdateConfig {
    let pkg = linux_package_name();
    let mut linux = rune_update::linux::LinuxUpdateConfig::from_updater(updater)
        .with_package_name(pkg)
        .with_wm_class(linux_wm_class())
        .with_url_scheme(linux_url_scheme())
        .with_stage_root_prefix("opencode-rune")
        .with_version_banner_prefix("opencode-rune")
        .with_managed_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_stage_warm_env("OPENCODE_STAGE_WARM")
        .with_appimage_inner_bin(Some(pkg.to_owned()))
        .with_user_data_sentinel("storage")
        .with_user_data_sentinel("opencode.sqlite")
        .with_user_data_sentinel("opencode.db")
        .with_forbidden_data_dirs(vec![
            ".opencode".to_owned(),
            "opencode".to_owned(),
            "rune-opencode".to_owned(),
            "rune-opencode.stable".to_owned(),
            "rune-opencode.beta".to_owned(),
            "rune-opencode.debug".to_owned(),
        ])
        .with_allow_local_channel(debug_feed().is_some())
        .with_legacy_xdg_data_app_dir(format!("{pkg}-app"))
        .with_prewarm_data_files(PREWARM_DATA_FILES.iter().map(|s| (*s).to_owned()).collect());
    let build_ch = crate::build_channel();
    if !build_ch.is_empty() && build_ch != "local" {
        linux = linux.with_build_channel_name(build_ch);
    }
    if build_ch == "beta" {
        linux = linux.with_legacy_channel_alias("dev", "beta");
    }
    linux.desktop_prefix_key = "X-OpenCode-Prefix".to_owned();
    linux.extra_share_files = vec![
        format!("{pkg}/opencode-cli.version"),
        format!("{pkg}/apparmor-profile"),
    ];
    linux.extra_share_files.extend(
        opencode_i18n::BUNDLED_SHARE_FILES
            .iter()
            .map(|rel| format!("{pkg}/{rel}")),
    );
    if let Some(cfg) = crate::registered_config() {
        linux.extra_share_files.extend(
            cfg.extra_share_files
                .iter()
                .map(|rel| format!("{pkg}/{rel}")),
        );
    }
    linux
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_apply_config() -> rune_update::linux::LinuxUpdateConfig {
    let updater = build_updater_config();
    build_linux_config(&updater)
}

/// Constructs the active OS platform updater backend on the background worker thread.
pub(crate) fn make_platform() -> Option<Arc<dyn Platform>> {
    let (exe, updates) = (std::env::current_exe().ok()?, crate::updates_dir()?);
    let service = active_service_url();
    if !allowed_update_url(&service) {
        opencode_kernel::diag_eprintln!("updater: off: refusing insecure feed URL {service}");
        return None;
    }
    let mut cfg = build_updater_config();
    cfg.updates_dir = Some(updates);
    let feed = build_feed(&service, &cfg.feed_channel);
    let transport: Arc<dyn Transport> = Arc::new(NetTrustTransport::new());
    let store: Arc<dyn UpdateStore> = Arc::new(OpenCodeUpdateStore);
    let hooks: Arc<dyn UpdateHooks> = Arc::new(OpenCodeUpdateHooks);

    #[cfg(windows)]
    {
        let force_owned = cfg!(debug_assertions) && is_loopback_http(&service);
        let windows = crate::windows::build_platform(crate::windows::WindowsBuildArgs {
            exe: &exe,
            config: cfg,
            feed,
            transport,
            store,
            hooks,
            product: crate::windows_product(),
            force_owned,
        })?;
        let inner: Arc<dyn Platform> = windows.clone();
        Some(Arc::new(LocalizedPlatform {
            inner,
            windows: Some(windows),
        }) as Arc<dyn Platform>)
    }

    #[cfg(not(windows))]
    {
        let inner: Option<Arc<dyn Platform>> = {
            #[cfg(target_os = "macos")]
            {
                let engine = Arc::new(rune_update::engine::UpdateEngine::new(
                    cfg.clone(),
                    feed,
                    transport,
                    store,
                ));
                let skip_gk = debug_skip_gatekeeper() && is_loopback_http(&service);
                let mac_cfg = rune_update::macos::MacUpdateConfig {
                    warm: mac_warm_config(),
                    legacy_stage_slug: Some("OpenCode-Rune".to_owned()),
                    skip_gatekeeper: skip_gk,
                    require_gatekeeper: Some(!skip_gk),
                    auto_install_env: Some("OPENCODE_RUNE_AUTO_INSTALL_ON_READY".to_owned()),
                    allow_any_bundle_id: false,
                    allowed_bundle_ids: Vec::new(),
                    preferred_targets: Vec::new(),
                    external_target_suffix: rune_update::macos::DEFAULT_EXTERNAL_TARGET_SUFFIX
                        .to_owned(),
                    version_key: rune_update::macos::DEFAULT_VERSION_KEY.to_owned(),
                };
                rune_update::macos::MacPlatform::with_engine(&exe, cfg, mac_cfg, engine, hooks)
                    .map(|p| Arc::new(p) as Arc<dyn Platform>)
            }
            #[cfg(target_os = "linux")]
            {
                let engine = Arc::new(rune_update::engine::UpdateEngine::new(
                    cfg.clone(),
                    feed,
                    transport,
                    store,
                ));
                let linux_cfg = build_linux_config(&cfg);
                rune_update::linux::Linux::with_engine(&exe, linux_cfg, engine, hooks)
                    .map(|p| Arc::new(p) as Arc<dyn Platform>)
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            {
                let _ = (exe, cfg, feed, transport, store, hooks);
                None
            }
        };
        inner.map(|inner| Arc::new(LocalizedPlatform { inner }) as Arc<dyn Platform>)
    }
}
