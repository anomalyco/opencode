//! Per-OS `rune_update` platform and supervisor configuration builders.

use std::sync::Arc;

use rune_update::feed::allowed_update_url;
use rune_update::hooks::UpdateHooks;
use rune_update::platform::Platform;
use rune_update::store::UpdateStore;
use rune_update::transport::Transport;

#[cfg(any(windows, target_os = "macos"))]
use rune_update::feed::is_loopback_http;

#[cfg(target_os = "linux")]
use rune_update::config::UpdaterConfig as RuneUpdaterConfig;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::config::PREWARM_DATA_FILES;
#[cfg(target_os = "macos")]
use crate::config::{EXCLUDED_SIBLING_BINARIES, LEGACY_ENV_PREFIX, debug_skip_gatekeeper};
use crate::config::{OpenCodeUpdateHooks, active_service_url, build_feed, build_updater_config};
use crate::store::OpenCodeUpdateStore;
use crate::transport::NetTrustTransport;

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
    // TODO(D-RM): use `SupervisorOptions::merge_env` and set `launch_mode_env` once `PR D-RM` merges.
    let mut opts = rune_update::macos::SupervisorOptions::from_env();
    opts.legacy_env_prefix = Some(LEGACY_ENV_PREFIX.to_owned());
    opts.gui_exe_names = vec!["opencode-desktop".to_owned()];
    opts.excluded_sibling_binaries = EXCLUDED_SIBLING_BINARIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    opts.warm = mac_warm_config();
    opts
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
    let mut linux = rune_update::linux::LinuxUpdateConfig::from_updater(updater)
        .with_package_name(linux_package_name())
        .with_wm_class(linux_wm_class())
        .with_url_scheme(linux_url_scheme())
        .with_stage_root_prefix(".opencode-rune.updates")
        .with_legacy_stage_root_prefix(".opencode-rune.updates")
        .with_version_banner_prefix("opencode-rune")
        .with_managed_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_desktop_prefix_key("X-OpenCode-Prefix=")
        .with_legacy_stage_warm_env("OPENCODE_STAGE_WARM")
        .with_user_data_sentinel("storage")
        .with_user_data_sentinel("opencode.sqlite")
        .with_user_data_sentinel("opencode.db")
        .with_prewarm_data_files(PREWARM_DATA_FILES.iter().map(|s| (*s).to_owned()).collect());
    linux.extra_share_files = vec!["opencode-cli".to_owned(), "opencode-cli.version".to_owned()];
    // TODO(D-RL): populate `linux.forbidden_data_dirs` once `PR D-RL` lands.
    linux
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_apply_config() -> rune_update::linux::LinuxUpdateConfig {
    let updater = build_updater_config();
    build_linux_config(&updater)
}

/// Constructs the active OS platform updater backend on the background worker thread.
pub(crate) fn make_platform() -> Option<Arc<dyn Platform>> {
    let exe = std::env::current_exe().ok()?;
    let service = active_service_url();
    if !allowed_update_url(&service) {
        eprintln!("updater: off: refusing insecure feed URL {service}");
        return None;
    }
    let cfg = build_updater_config();
    let feed = build_feed(&service, &cfg.feed_channel);
    let transport: Arc<dyn Transport> = Arc::new(NetTrustTransport::new());
    let store: Arc<dyn UpdateStore> = Arc::new(OpenCodeUpdateStore);
    let hooks: Arc<dyn UpdateHooks> = Arc::new(OpenCodeUpdateHooks);

    #[cfg(windows)]
    {
        let force_owned = cfg!(debug_assertions) && is_loopback_http(&service);
        crate::windows::build_platform(
            &exe,
            cfg,
            feed,
            transport,
            store,
            hooks,
            crate::windows_product(),
            force_owned,
        )
    }
    #[cfg(target_os = "macos")]
    {
        let engine = Arc::new(rune_update::engine::UpdateEngine::new(
            cfg.clone(),
            feed,
            transport,
            store.clone(),
        ));
        let mac_cfg = rune_update::macos::MacUpdateConfig {
            warm: mac_warm_config(),
            legacy_stage_slug: Some("OpenCode-Rune".to_owned()),
            skip_gatekeeper: debug_skip_gatekeeper() && is_loopback_http(&service),
            auto_install_env: Some("OPENCODE_RUNE_AUTO_INSTALL_ON_READY".to_owned()),
            allow_any_bundle_id: false,
            // TODO(D-RM): set `allowed_bundle_ids`, `preferred_targets`, `require_gatekeeper` once `PR D-RM` lands.
        };
        // Pass `store` directly via `from_bundle` so macOS shares `OpenCodeUpdateStore` with `engine`.
        rune_update::macos::MacPlatform::from_bundle(&exe, cfg, mac_cfg, Some(engine), store, hooks)
            .map(|p| Arc::new(p) as Arc<dyn Platform>)
    }
    #[cfg(target_os = "linux")]
    {
        // TODO(D-RL): switch to `Linux::with_engine` once `PR D-RL` lands if desired.
        let linux_cfg = build_linux_config(&cfg);
        rune_update::linux::Linux::new(&exe, linux_cfg, feed, transport, store, hooks)
            .map(|p| Arc::new(p) as Arc<dyn Platform>)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (exe, cfg, feed, transport, store, hooks);
        None
    }
}
