//! Process-wide build metadata for the settings crate, registered once by the host binary.

use std::sync::OnceLock;

/// Process-wide configuration registered once at startup by the host binary.
#[derive(Clone, Copy)]
pub struct SettingsConfig {
    pub build_channel: &'static str,
    pub build_version: &'static str,
}

const DEFAULT_CONFIG: SettingsConfig = SettingsConfig {
    build_channel: "local",
    build_version: "0.0.0",
};

static CONFIG: OnceLock<SettingsConfig> = OnceLock::new();

/// Registers the host's build channel and version fallback.
/// Call once at startup before reading build metadata.
pub fn configure(config: SettingsConfig) {
    CONFIG.set(config).ok();
}

pub fn build_channel() -> &'static str {
    CONFIG.get().map_or(DEFAULT_CONFIG.build_channel, |c| c.build_channel)
}

pub fn build_version() -> &'static str {
    CONFIG.get().map_or(DEFAULT_CONFIG.build_version, |c| c.build_version)
}
