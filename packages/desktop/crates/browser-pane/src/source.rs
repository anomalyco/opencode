//! Where a new engine comes from and which engines this build accepts: the inputs a release
//! sets (`SOURCE`, `TRUST`, `CEF_TRUST`), and the release this platform picks from the index.
//!
//! The single index (`browser-engine/stable.json`) carries `release.version` and per-platform
//! targets under `release.targets`:
//! - Split release (preferred): `<os>-<arch>-cef` (CEF runtime, cached once under
//!   `browser-engine/cef/<cef>/`) and `<os>-<arch>-wrapper` (lightweight ~1.8–3.4 MB wrapper),
//!   published atomically in the same manifest.
//! - Legacy combined fallback: `<os>-<arch>` when `*-cef` / `*-wrapper` are absent.

use std::time::Duration;

pub(crate) use net_trust::sidecar::SidecarTrust as Trust;
use net_trust::sidecar::{SmallFetchError, debug_env_string, is_local_source, resolve_relative_url};
use serde_json::Value;

use crate::installer::{Distrust, Fault, Version};

/// The index's URL: `https://`, `http://` (loopback only, unless the trust rule is a publisher or
/// hashes), or `file:`. Set when the app is built (`OPENCODE_BROWSER_ENGINE_SOURCE`).
pub const SOURCE: &str = match option_env!("OPENCODE_BROWSER_ENGINE_SOURCE") {
    Some(s) => s,
    None => DEV_SOURCE,
};
/// Which engine archives install (`OPENCODE_BROWSER_ENGINE_TRUST`, set when the app is built):
/// - `publisher:<name>`: every program and library in it is signed by `<name>`.
/// - `sha256:<hex>[,<hex>...]`: the archive is one of these.
/// - `local`: whatever a loopback or `file:` source lists, checked against size and SHA-256.
pub const TRUST: &str = match option_env!("OPENCODE_BROWSER_ENGINE_TRUST") {
    Some(t) => t,
    None => DEV_TRUST,
};

/// Optional separate trust rule for the CEF runtime archive (`OPENCODE_BROWSER_CEF_TRUST`).
/// When empty, `Publisher` and `Local` trust rules inherit `TRUST`; Linux `sha256:` builds
/// pin the CEF archive's hash here explicitly so wrapper and CEF hashes stay distinct.
pub const CEF_TRUST: &str = match option_env!("OPENCODE_BROWSER_CEF_TRUST") {
    Some(t) => t,
    None => "",
};

#[cfg(any(all(windows, not(debug_assertions)), target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
const RELEASE_SOURCE: &str = "https://anoma.ly/release/opencode-rune/browser-engine/stable.json";

/// Windows, a debug build: `bun apps/browser-engine/scripts/serve.ts` serves a local package here.
#[cfg(all(windows, debug_assertions))]
const DEV_SOURCE: &str = "http://127.0.0.1:47981/index.json";
#[cfg(all(windows, debug_assertions))]
const DEV_TRUST: &str = "local";
/// Windows release builds verify every `.exe` and `.dll` against the app's Authenticode signer.
#[cfg(all(windows, not(debug_assertions)))]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(all(windows, not(debug_assertions)))]
const DEV_TRUST: &str = "publisher:Anomaly Innovations, Inc https://anoma.ly/";
/// macOS (arm64 and x64) verifies the engine bundle against the Developer ID team (`SEER_TEAM_ID`).
#[cfg(target_os = "macos")]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(target_os = "macos")]
const DEV_TRUST: &str = "publisher:5NZ4Q7NXJ4";
/// Linux x86_64 archives are unsigned; release builds pin `OPENCODE_BROWSER_ENGINE_TRUST` to `sha256:<hex>`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DEV_TRUST: &str = "";
/// Linux aarch64 archives are unsigned; release builds pin `OPENCODE_BROWSER_ENGINE_TRUST` to `sha256:<hex>`.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DEV_TRUST: &str = "";
/// Targets without a published engine.
#[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
const DEV_SOURCE: &str = "";
#[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
const DEV_TRUST: &str = "";

/// This platform's target in the index (audited directly by `.github/release/opencode-rune-check-engine.sh`).
const TARGET: &str = if cfg!(all(windows, target_arch = "aarch64")) {
    "windows-arm64"
} else if cfg!(windows) {
    "windows-x64"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-arm64"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "macos-x64"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "linux-x64"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "linux-arm64"
} else {
    "unsupported"
};

/// One downloadable, verifiable archive entry from the index.
#[derive(Clone, Debug)]
pub(crate) struct Artifact {
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub trust: Trust,
}

/// Whether the release delivers a legacy combined archive or a split CEF + wrapper pair from
/// the same atomic manifest.
#[derive(Clone, Debug)]
pub(crate) enum Payload {
    Combined(Artifact),
    Split {
        cef: Artifact,
        wrapper: Artifact,
        /// Optional combined `<TARGET>` archive from the same manifest, used as an automatic
        /// fallback on macOS if a split wrapper fails joined code-signature verification.
        fallback: Option<Artifact>,
    },
}

/// The release the index offers this platform.
#[derive(Clone, Debug)]
pub(crate) struct Release {
    pub version: Version,
    pub payload: Payload,
}

/// The engine source and trust rule in force: the build's, or in debug builds the env overrides.
fn inputs() -> (String, String) {
    (
        debug_env_string("OPENCODE_BROWSER_ENGINE_SOURCE").unwrap_or_else(|| SOURCE.to_owned()),
        debug_env_string("OPENCODE_BROWSER_ENGINE_TRUST").unwrap_or_else(|| TRUST.to_owned()),
    )
}

/// The resolved trust rule for CEF runtime archives, if split CEF installs are configured.
fn cef_trust() -> Option<Trust> {
    let explicit = debug_env_string("OPENCODE_BROWSER_CEF_TRUST").unwrap_or_else(|| CEF_TRUST.to_owned());
    if !explicit.trim().is_empty() {
        return Trust::parse(&explicit);
    }
    match Trust::parse(&inputs().1)? {
        t @ (Trust::Publisher(_) | Trust::Local) => Some(t),
        // Linux SHA-256 builds must pin CEF explicitly via `OPENCODE_BROWSER_CEF_TRUST`.
        Trust::Sha256(_) => None,
    }
}

/// Whether this build has both a source and a trust rule to download an engine.
pub(crate) fn configured() -> bool {
    let (source, trust) = inputs();
    TARGET != "unsupported" && !source.trim().is_empty() && !trust.trim().is_empty()
}

/// Whether the source is on this machine (a development build's stand-in, or a `file:` index).
pub(crate) fn local() -> bool {
    is_local_source(inputs().0.trim())
}

/// Whether this build has a valid trust rule for an installed engine.
pub(crate) fn has_trust() -> bool {
    TARGET != "unsupported" && Trust::parse(&inputs().1).is_some()
}

fn parse_target_artifact(source: &str, target: &Value, trust: &Trust) -> Result<Option<Artifact>, Fault> {
    let (Some(url), Some(size), Some(sha256)) = (target["url"].as_str(), target["size"].as_u64(), target["sha256"].as_str()) else {
        return Ok(None);
    };
    let sha256 = trust.validate_sha256(sha256).ok_or(Fault::Untrusted(Distrust::Rule))?;
    Ok(Some(Artifact { url: resolve_relative_url(source, url), size, sha256, trust: trust.clone() }))
}

/// Reads the index and picks this platform's release: preferring the atomic split pair
/// (`<TARGET>-cef` + `<TARGET>-wrapper`) when configured and present, with fallback to `<TARGET>`.
pub(crate) fn latest() -> Result<Release, Fault> {
    let (source, trust) = inputs();
    let source = source.trim();
    if source.is_empty() || trust.trim().is_empty() {
        return Err(Fault::NotPublished);
    }
    let trust = Trust::parse(&trust).ok_or(Fault::Untrusted(Distrust::Rule))?;
    if trust == Trust::Local && !is_local_source(source) {
        return Err(Fault::Untrusted(Distrust::Rule));
    }
    let index: Value = serde_json::from_slice(&fetch_small(source)?).map_err(|_| Fault::Unexpected { host: Fault::host(source) })?;
    let release = &index["release"];
    let version = release["version"].as_str().and_then(Version::parse).ok_or(Fault::NotPublished)?;
    let (wrapper_key, cef_key) = (format!("{TARGET}-wrapper"), format!("{TARGET}-cef"));
    let targets = &release["targets"];
    let has_split = targets[&wrapper_key].is_object() && targets[&cef_key].is_object();
    let has_legacy = targets[TARGET].is_object();
    if !has_split && !has_legacy {
        return Err(Fault::NotPublished);
    }
    if !version.accepted() {
        return Err(Fault::Incompatible { expected: crate::installer::ENGINE_REVISION, served: version });
    }
    if has_split
        && let Some(cef_trust) = cef_trust()
        && let (Some(cef), Some(wrapper)) = (
            parse_target_artifact(source, &targets[&cef_key], &cef_trust)?,
            parse_target_artifact(source, &targets[&wrapper_key], &trust)?,
        )
    {
        // Only keep the combined target as a fallback when it also satisfies `trust` (macOS/Windows
        // `Publisher` or `Local`; Linux `Sha256` pins the wrapper hash so combined legitimately yields `None`).
        let fallback = if has_legacy { parse_target_artifact(source, &targets[TARGET], &trust).ok().flatten() } else { None };
        return Ok(Release { version, payload: Payload::Split { cef, wrapper, fallback } });
    }
    let combined = parse_target_artifact(source, &targets[TARGET], &trust)?.ok_or(Fault::NotPublished)?;
    Ok(Release { version, payload: Payload::Combined(combined) })
}

/// Current configured trust rule for installed engine bundles, if valid.
#[cfg(target_os = "macos")]
pub(crate) fn current_trust() -> Option<Trust> {
    Trust::parse(&inputs().1)
}

/// Whether this build starts the engine installed in `version_dir`.
pub(crate) fn accepts_install(version_dir: &std::path::Path) -> bool {
    let Some(trust) = Trust::parse(&inputs().1) else { return false };
    let marker = std::fs::read_to_string(version_dir.join(crate::installer::TRUST_MARKER)).ok();
    let trusted = (marker.is_none() && cfg!(target_os = "macos") && matches!(trust, Trust::Sha256(_)))
        || trust.accepts_marker(marker.as_deref());
    if !trusted {
        return false;
    }
    #[cfg(target_os = "macos")]
    if matches!(trust, Trust::Publisher(_)) && !crate::cef_runtime::seals_framework(&version_dir.join(crate::installer::ENGINE_BUNDLE_NAME)) {
        return false;
    }
    true
}

/// Whether this build trusts the cached CEF runtime installed in `cef_dir`.
pub(crate) fn accepts_cef_install(cef_dir: &std::path::Path) -> bool {
    cef_trust().is_some_and(|t| t.accepts_dir(cef_dir, crate::installer::TRUST_MARKER))
}

/// The index, whole (it's a few hundred bytes; at most 1 MB is read).
fn fetch_small(url: &str) -> Result<Vec<u8>, Fault> {
    net_trust::sidecar::fetch_small(url, || crate::download::agent(Duration::from_secs(15))).map_err(|err| match err {
        SmallFetchError::FileNotFound => Fault::NotPublished,
        SmallFetchError::Request(e) => crate::download::request_fault(url, *e),
        SmallFetchError::Io(e) => crate::download::io_fault(url, &e),
    })
}
