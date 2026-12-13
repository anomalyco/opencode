//! Windows publisher constant (checked by release verification) and thin `rune_update::windows`
//! platform / supervisor builders.

/// Who signs every program and library of a release: the signing certificate's subject name as
/// `CertGetNameStringW` reads it (`CERT_NAME_SIMPLE_DISPLAY_TYPE`: the CN). The release
/// workflow's `verify-windows` job reads it from here.
pub const EXPECTED_PUBLISHER: &str = "Anomaly Innovations, Inc https://anoma.ly/";

#[cfg(windows)]
pub use authenticode::ACCEPTED_PUBLISHERS;

#[cfg(windows)]
pub(crate) const POLICY_KEY: &str = r"SOFTWARE\Policies\Anomaly\OpenCode";

#[cfg(windows)]
pub(crate) struct WindowsBuildArgs<'a> {
    pub exe: &'a std::path::Path,
    pub config: rune_update::config::UpdaterConfig,
    pub feed: std::sync::Arc<dyn rune_update::feed::Feed>,
    pub transport: std::sync::Arc<dyn rune_update::transport::Transport>,
    pub store: std::sync::Arc<dyn rune_update::store::UpdateStore>,
    pub hooks: std::sync::Arc<dyn rune_update::hooks::UpdateHooks>,
    pub product: Option<win_install::Product>,
    pub force_owned: bool,
}

#[cfg(windows)]
pub(crate) fn build_platform(
    args: WindowsBuildArgs<'_>,
) -> Option<std::sync::Arc<dyn rune_update::platform::Platform>> {
    let preferred_targets = if cfg!(target_arch = "aarch64") {
        vec!["windows-arm64-zst".to_owned(), "windows-arm64".to_owned()]
    } else {
        vec!["windows-x64-zst".to_owned(), "windows-x64".to_owned()]
    };
    let opts = rune_update::windows::WindowsOptions {
        policy_key: Some(POLICY_KEY.to_owned()),
        product: args.product.map(|p| p.to_spec()),
        preferred_targets,
        relaunch_args: None,
        external_installer_url: None,
        force_owned: args.force_owned,
    };
    rune_update::windows::WindowsPlatform::build(
        args.exe,
        args.config,
        args.feed,
        args.transport,
        Some(args.store),
        Some(args.hooks),
        opts,
    )
    .map(|p| p as std::sync::Arc<dyn rune_update::platform::Platform>)
}

#[cfg(windows)]
pub(crate) fn supervisor_config(
    product: &win_install::Product,
) -> rune_update::windows::supervisor::SupervisorConfig {
    // `--apply-update` exits before `storage::start()`, so pass `store: None` instead of an
    // unconfigured `OpenCodeUpdateStore`.
    let refresh_product = product.clone();
    rune_update::windows::supervisor::SupervisorConfig {
        companion_dll: Some(win_install::DLL.to_owned()),
        product: Some(product.to_spec()),
        registry_base: None,
        on_post_publish_refresh: Some(std::sync::Arc::new(move |root: &std::path::Path| {
            let registered =
                win_install::registered_product_for_root(&refresh_product, root).is_some();
            win_install::refresh(&refresh_product, root)?;
            Ok(registered)
        })),
        store: None,
        exit_wait_ms: None,
        ready_timeout: None,
    }
}
