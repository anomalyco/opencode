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
pub(crate) fn build_platform(
    exe: &std::path::Path,
    config: rune_update::config::UpdaterConfig,
    feed: std::sync::Arc<dyn rune_update::feed::Feed>,
    transport: std::sync::Arc<dyn rune_update::transport::Transport>,
    store: std::sync::Arc<dyn rune_update::store::UpdateStore>,
    hooks: std::sync::Arc<dyn rune_update::hooks::UpdateHooks>,
    product: Option<win_install::Product>,
    force_owned: bool,
) -> Option<std::sync::Arc<dyn rune_update::platform::Platform>> {
    let opts = rune_update::windows::WindowsOptions {
        policy_key: Some(POLICY_KEY.to_owned()),
        product: product.map(|p| p.to_spec()),
        preferred_targets: Vec::new(),
        relaunch_args: None,
        force_owned,
    };
    rune_update::windows::WindowsPlatform::build(
        exe,
        config,
        feed,
        transport,
        Some(store),
        Some(hooks),
        opts,
    )
    .map(|p| p as std::sync::Arc<dyn rune_update::platform::Platform>)
}

#[cfg(windows)]
pub(crate) fn supervisor_config(
    product: &win_install::Product,
) -> rune_update::windows::supervisor::SupervisorConfig {
    rune_update::windows::supervisor::SupervisorConfig {
        companion_dll: Some(win_install::DLL.to_owned()),
        product: Some(product.to_spec()),
        registry_base: None,
        store: Some(std::sync::Arc::new(crate::store::OpenCodeUpdateStore)),
        exit_wait_ms: None,
    }
}
