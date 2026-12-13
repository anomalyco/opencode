//! Where updates come from and what this build is: the release feed, its channel, the target
//! this build installs, and the overrides a local test uses.
//!
//! | Variable | Builds | What it does |
//! | --- | --- | --- |
//! | `OPENCODE_RUNE_UPDATE_FEED` | debug | The feed's base URL, such as a local loopback feed served by `bun`; turns the updater on in a development build, and on Windows lets an unsigned update from a loopback feed (`http://127.0.0.1:`, `localhost`, `[::1]`) install. Non-loopback `http://` is always refused. |
//! | `OPENCODE_RUNE_RELEASE_URL` | debug (macOS, Linux) | Legacy alias for `OPENCODE_RUNE_UPDATE_FEED`; ignored in release builds. |
//! | `OPENCODE_RUNE_UPDATE_INITIAL_DELAY_MS` | all | How long after launch the first check waits (10 s). |
//! | `OPENCODE_RUNE_AUTO_INSTALL_ON_READY` | all (macOS) | `1`: install as soon as an update is ready. |
//! | `OPENCODE_RUNE_ALLOW_HARNESS_UPDATES` | all | `1`: opt in to running the updater in an isolated `RUNE_DIRS_ROOT` / `--harness-writes` window (needed on signed release/dev builds, where `OPENCODE_RUNE_UPDATE_FEED` is ignored). Has no effect on normal or headless runs, and never weakens feed URL or signature checks. |
//! | `OPENCODE_RUNE_SKIP_GATEKEEPER` | debug (macOS) | `1`, with a loopback feed and an unsigned running bundle: skip the signing team and Gatekeeper checks. Ignored in release builds. |

use std::time::Duration;

#[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(unused_imports))]
pub use super::protocol::DEFAULT_SERVICE_URL;

/// The feed Windows builds read: the release workflow publishes each signed build's install
/// folder there as target `windows-x64-zst` / `windows-arm64-zst` (plus legacy `.zip` targets
/// `windows-x64` / `windows-arm64`). Only a build that the release's publisher signed reads it
/// (`windows::EXPECTED_PUBLISHER`); a debug build reaches a local feed through
/// `OPENCODE_RUNE_UPDATE_FEED` instead.
#[cfg_attr(not(windows), allow(dead_code))]
pub const WINDOWS_SERVICE_URL: &str = DEFAULT_SERVICE_URL;

/// The first check waits this long after launch, so it never competes with the first frames.
pub const INITIAL_DELAY: Duration = Duration::from_secs(10);
/// Then every ten minutes (Desktop's `machine.ts`, `Effect.sleep("10 minutes")`).
pub const INTERVAL: Duration = Duration::from_secs(600);

/// The release target this build installs.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux", windows)), allow(dead_code))]
pub fn target_name() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        super::protocol::TARGET_MACOS_ARM64
    } else if cfg!(target_os = "macos") {
        "macos-x64"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "windows-arm64"
    } else if cfg!(windows) {
        "windows-x64"
    } else if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x64"
    }
}

/// Preferred in-app update target keys in priority order: `.tar.zst` first on macOS,
/// Windows, and Linux, falling back to the legacy target when a manifest does not publish a `-zst`
/// entry. Format-specific Linux installs (AppImage, `.deb`, `.rpm`) select their target via
/// `Engine::check_target` / `Engine::check_targets`.
pub fn preferred_targets() -> &'static [&'static str] {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        &["macos-arm64-zst", super::protocol::TARGET_MACOS_ARM64]
    } else if cfg!(target_os = "macos") {
        &["macos-x64-zst", "macos-x64"]
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        &["windows-arm64-zst", "windows-arm64"]
    } else if cfg!(windows) {
        &["windows-x64-zst", "windows-x64"]
    } else if cfg!(target_arch = "aarch64") {
        &["linux-arm64-zst", "linux-arm64"]
    } else {
        &["linux-x64-zst", "linux-x64"]
    }
}

/// Only an explicit stable build uses the production feed and install identity.
pub(crate) const STABLE: bool = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(channel) => matches!(channel.as_bytes(), b"stable"),
    None => false,
};
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const CHANNEL: &str = if STABLE { "stable" } else { "dev" };

/// The service base URL this build follows (honoring debug feed overrides).
pub(crate) fn active_service_url() -> String {
    #[cfg(windows)]
    {
        debug_feed().unwrap_or_else(|| WINDOWS_SERVICE_URL.to_owned())
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        debug_release_url().unwrap_or_else(|| DEFAULT_SERVICE_URL.to_owned())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        DEFAULT_SERVICE_URL.to_owned()
    }
}

/// Resolves the feed channel from the build channel and target service URL.
///
/// Legacy `anoma.ly/release` publishes only `stable` and `dev`, so non-stable builds map to
/// `"dev"`. Unified `opencode.ai/update` feeds also serve `"beta"`, so `"beta"` is preserved
/// end-to-end across manifest requests, external download links, User-Agent, and validation.
pub fn feed_channel_for(service_base: &str, build_channel: &str) -> String {
    match (super::protocol::feed_protocol(service_base), build_channel) {
        (_, "stable") => "stable".to_owned(),
        (super::protocol::FeedProtocol::OpenCodeUpdate, "beta") => "beta".to_owned(),
        _ => "dev".to_owned(),
    }
}

/// The feed channel this build follows for its active service URL.
pub fn feed_channel() -> String {
    let service = active_service_url();
    let build_ch = super::build_channel();
    let effective = if build_ch == "local" {
        option_env!("OPENCODE_RUNE_BUILD_CHANNEL").filter(|s| !s.is_empty()).unwrap_or(build_ch)
    } else {
        build_ch
    };
    feed_channel_for(&service, effective)
}

pub fn initial_delay() -> Duration {
    env("OPENCODE_RUNE_UPDATE_INITIAL_DELAY_MS").and_then(|v| v.parse::<u64>().ok()).map_or(INITIAL_DELAY, Duration::from_millis)
}

/// The local test feed (`OPENCODE_RUNE_UPDATE_FEED`), honoured only by debug builds.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn debug_feed() -> Option<String> {
    if cfg!(debug_assertions) { env("OPENCODE_RUNE_UPDATE_FEED") } else { None }
}

/// The local test feed (`OPENCODE_RUNE_UPDATE_FEED` or legacy `OPENCODE_RUNE_RELEASE_URL`),
/// honoured only by debug builds. Release builds always use [`DEFAULT_SERVICE_URL`].
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
pub fn debug_release_url() -> Option<String> {
    if cfg!(debug_assertions) {
        env("OPENCODE_RUNE_UPDATE_FEED").or_else(|| env("OPENCODE_RUNE_RELEASE_URL"))
    } else {
        None
    }
}

/// Skips macOS signing-team and Gatekeeper checks for an unsigned loopback test build; debug only.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn debug_skip_gatekeeper() -> bool {
    cfg!(debug_assertions) && env("OPENCODE_RUNE_SKIP_GATEKEEPER").as_deref() == Some("1")
}

/// Whether an isolated scratch-root / harness window explicitly opted in to running the updater.
pub fn harness_opt_in() -> bool {
    let update_feed = env("OPENCODE_RUNE_UPDATE_FEED");
    let release_url = env("OPENCODE_RUNE_RELEASE_URL");
    let allow = env("OPENCODE_RUNE_ALLOW_HARNESS_UPDATES");
    super::policy::opt_in_active(
        cfg!(debug_assertions),
        cfg!(any(target_os = "macos", target_os = "linux")),
        update_feed.as_deref(),
        release_url.as_deref(),
        allow.as_deref(),
    )
}

/// A variable's trimmed value, when set and not empty.
#[allow(clippy::disallowed_methods)]
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Extracts `(host, path)` from an `http(s)://` URL with no userinfo, rejecting malformed IPv6
/// brackets and empty hosts.
pub(crate) fn url_host_and_path(url: &str) -> Option<(&str, &str)> {
    let (_, rest) = url.split_once("://")?;
    let without_qf = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = match without_qf.find('/') {
        Some(idx) => (&without_qf[..idx], &without_qf[idx..]),
        None => (without_qf, ""),
    };
    if authority.contains('@') {
        return None;
    }
    let host = if let Some(after) = authority.strip_prefix('[') {
        let (h, tail) = after.split_once(']')?;
        if !tail.is_empty() && !tail.starts_with(':') {
            return None;
        }
        h
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    (!host.is_empty()).then_some((host, path))
}

/// True for an `http://` URL whose authority targets loopback (`127.0.0.1`, `localhost`, `[::1]`)
/// with no userinfo.
pub fn loopback(url: &str) -> bool {
    url.starts_with("http://")
        && url_host_and_path(url).is_some_and(|(host, _)| matches!(host, "127.0.0.1" | "localhost" | "::1"))
}

/// True when `url` is permitted for update manifest or payload fetches: `https://` everywhere,
/// plus loopback `http://` in debug builds only. Non-loopback `http://` is always refused.
pub fn allowed_update_url(url: &str) -> bool {
    url.starts_with("https://") || (cfg!(debug_assertions) && loopback(url))
}

/// Whether the HTTP transport must enforce HTTPS-only (including across redirects).
pub fn requires_https(url: &str) -> bool {
    !(cfg!(debug_assertions) && loopback(url))
}
