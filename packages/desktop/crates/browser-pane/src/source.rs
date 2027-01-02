//! Where a new engine comes from and which engines this build accepts: the inputs a release
//! sets (`SOURCE`, `TRUST`, `CEF_TRUST`), and the release this platform picks from the index.
//!
//! Supports both the `opencode.ai/update` 3-segment envelope (`version` + `metadata.{targets,
//! revoked_versions, history}`) and the legacy `anoma.ly/release` index (`release.version` +
//! `release.targets` + `/history/<seq>.json`). Per-platform targets carry:
//! - Split release (preferred): `<os>-<arch>-cef` (CEF runtime, cached once under
//!   `browser-engine/cef/<cef>/`) and `<os>-<arch>-wrapper` (lightweight ~1.8–3.4 MB wrapper),
//!   published atomically in the same manifest.
//! - Legacy combined fallback: `<os>-<arch>` when `*-cef` / `*-wrapper` are absent.

use std::time::Duration;

pub(crate) use net_trust::sidecar::SidecarTrust as Trust;
use net_trust::sidecar::{
    CheckedFetchError, Prefer, beside_index, bundled_index, debug_env_string, is_local_source, is_loopback_or_local_url,
    mirror, pick, resolve_relative_url,
};
use rune::time::Instant;
use serde_json::Value;

use crate::installer::{Distrust, ENGINE_REVISION, Fault, Version};

/// Maximum accepted archive byte size (512 MiB).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of prior immutable history manifests checked when the live index is newer.
const MAX_HISTORY_LOOKBACK: u64 = 16;
/// Total wall-clock budget for scanning immutable history manifests.
const HISTORY_DEADLINE: Duration = Duration::from_secs(10);

/// The index's URL: `https://`, `http://` (loopback only, unless the trust rule is a publisher or
/// hashes), or `file:`. Set when the app is built (`OPENCODE_BROWSER_ENGINE_SOURCE`); the same
/// variable set when the app runs names a mirror (`net_trust::sidecar::mirror`).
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

const RELEASE_SOURCE: &str = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(ch) if matches!(ch.as_bytes(), b"stable" | b"latest") => {
        "https://opencode.ai/update/api/latest/browser-engine/opencode"
    }
    Some(ch) if matches!(ch.as_bytes(), b"dev") => {
        "https://opencode.ai/update/api/dev/browser-engine/opencode"
    }
    Some(ch) if matches!(ch.as_bytes(), b"beta") => "",
    None => {
        if cfg!(debug_assertions) {
            "https://opencode.ai/update/api/dev/browser-engine/opencode"
        } else {
            ""
        }
    }
    Some(ch) if matches!(ch.as_bytes(), b"" | b"local") => {
        if cfg!(debug_assertions) {
            "https://opencode.ai/update/api/dev/browser-engine/opencode"
        } else {
            ""
        }
    }
    Some(_) => panic!(
        "unknown OPENCODE_RUNE_BUILD_CHANNEL; expected 'dev', 'stable', 'latest', 'beta', or 'local'"
    ),
};
const _: &str = RELEASE_SOURCE;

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

/// The offline package's folder for this engine (`net_trust::sidecar::bundled_index`).
const BUNDLED: &str = "browser";

/// The engine source and trust rule in force: a mirror or the build's source, and the build's trust
/// rule. Only debug builds take the rule from the environment: a mirror's archives have to pass it.
fn inputs() -> (String, String) {
    (
        mirror("OPENCODE_BROWSER_ENGINE_SOURCE").unwrap_or_else(|| SOURCE.to_owned()),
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
    TARGET != "unsupported" && !trust.trim().is_empty() && (!source.trim().is_empty() || bundled_index(BUNDLED).is_some())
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
    if size == 0 || size > MAX_ARCHIVE_BYTES {
        return Err(Fault::Corrupt);
    }
    let sha256 = trust.validate_sha256(sha256).ok_or(Fault::Untrusted(Distrust::Rule))?;
    let resolved = beside_index(source, url).unwrap_or_else(|| resolve_relative_url(source, url));
    // Never let a remote index redirect an archive download to a local file:/UNC or loopback URL.
    if (resolved.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"))
        && !source.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")))
        || (!is_loopback_or_local_url(source) && is_loopback_or_local_url(&resolved))
        || !trust.allows_url(&resolved)
    {
        return Err(Fault::Untrusted(Distrust::Rule));
    }
    Ok(Some(Artifact { url: resolved, size, sha256, trust: trust.clone() }))
}

fn parse_release(release: &Value, version: Version, source: &str, trust: &Trust) -> Result<Release, Fault> {
    let (wrapper_key, cef_key) = (format!("{TARGET}-wrapper"), format!("{TARGET}-cef"));
    let targets = &release["targets"];
    let has_split = targets[&wrapper_key].is_object() && targets[&cef_key].is_object();
    let has_legacy = targets[TARGET].is_object();
    if !has_split && !has_legacy {
        return Err(Fault::NotPublished);
    }
    if has_split
        && let Some(cef_trust) = cef_trust()
        && let (Some(cef), Some(wrapper)) = (
            parse_target_artifact(source, &targets[&cef_key], &cef_trust)?,
            parse_target_artifact(source, &targets[&wrapper_key], trust)?,
        )
    {
        // Only keep the combined target as a fallback when it also satisfies `trust` (macOS/Windows
        // `Publisher` or `Local`; Linux `Sha256` pins the wrapper hash so combined legitimately yields `None`).
        let fallback = if has_legacy { parse_target_artifact(source, &targets[TARGET], trust).ok().flatten() } else { None };
        return Ok(Release { version, payload: Payload::Split { cef, wrapper, fallback } });
    }
    let combined = parse_target_artifact(source, &targets[TARGET], trust)?.ok_or(Fault::NotPublished)?;
    Ok(Release { version, payload: Payload::Combined(combined) })
}

/// Parsed manifest envelope: either the `opencode.ai/update` 3-segment JSON envelope or the
/// legacy `anoma.ly/release` manifest.
enum Envelope<'a> {
    Update { version: &'a str, metadata: &'a Value },
    Legacy { release: &'a Value, version: &'a str },
}

fn parse_envelope(index: &Value) -> Option<Envelope<'_>> {
    if let Some(metadata) = index.get("metadata").filter(|v| v.is_object())
        && let Some(version) = index.get("version").and_then(Value::as_str)
    {
        return Some(Envelope::Update { version, metadata });
    }
    let release = index.get("release").filter(|v| v.is_object())?;
    let version = release.get("version").and_then(Value::as_str)?;
    Some(Envelope::Legacy { release, version })
}

/// Reads the index and picks this platform's release: preferring the atomic split pair
/// (`<TARGET>-cef` + `<TARGET>-wrapper`) when configured and present, with fallback to `<TARGET>`.
///
/// A mirror is the only source read; otherwise the offline package's index is read too (`pick`).
pub(crate) fn latest(prefer: Prefer) -> Result<Release, Fault> {
    let (source, trust) = inputs();
    let bundled = if mirror("OPENCODE_BROWSER_ENGINE_SOURCE").is_some() { None } else { bundled_index(BUNDLED) };
    pick(bundled.as_deref(), source.trim(), prefer, |index| latest_from(index, &trust))
}

fn latest_from(source: &str, trust: &str) -> Result<Release, Fault> {
    if source.is_empty() || trust.trim().is_empty() {
        return Err(Fault::NotPublished);
    }
    let trust = Trust::parse(trust).ok_or(Fault::Untrusted(Distrust::Rule))?;
    if !trust.allows_url(source) {
        return Err(Fault::Untrusted(Distrust::Rule));
    }
    let (final_url, bytes) = fetch_small(source, Duration::from_secs(15), &trust)?;
    let index: Value = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| serde_json::from_str(text).ok())
        .ok_or_else(|| Fault::Unexpected { host: Fault::host(&final_url) })?;
    match parse_envelope(&index).ok_or(Fault::NotPublished)? {
        Envelope::Update { version: raw_version, metadata } => {
            let version = Version::parse(raw_version).ok_or(Fault::NotPublished)?;
            let revoked = collect_revoked_versions(
                &[
                    metadata.get("revoked_versions"),
                    metadata.get("revokedVersions"),
                    index.get("revoked_versions"),
                    index.get("revokedVersions"),
                ],
                false,
            )
            .ok_or_else(|| Fault::Unexpected { host: Fault::host(&final_url) })?;
            let current_revoked = is_revoked_version(&revoked, raw_version, version);
            if !version.accepted() || current_revoked {
                if let Some(compatible) = find_compatible_in_metadata_history(metadata, &revoked, &final_url, &trust) {
                    return Ok(compatible);
                }
                if current_revoked && version.accepted() {
                    return Err(Fault::Untrusted(Distrust::Rule));
                }
                return Err(Fault::Incompatible { expected: ENGINE_REVISION, served: version });
            }
            match parse_release(metadata, version, &final_url, &trust) {
                Ok(release) => Ok(release),
                Err(Fault::Untrusted(Distrust::Rule)) => {
                    find_compatible_in_metadata_history(metadata, &revoked, &final_url, &trust)
                        .ok_or(Fault::Untrusted(Distrust::Rule))
                }
                Err(err) => Err(err),
            }
        }
        Envelope::Legacy { release, version: raw_version } => {
            let version = Version::parse(raw_version).ok_or(Fault::NotPublished)?;
            if !version.accepted() {
                if version.revision > ENGINE_REVISION
                    && let Some(compatible) = find_compatible_in_history(&index, source, &trust)
                {
                    return Ok(compatible);
                }
                return Err(Fault::Incompatible { expected: ENGINE_REVISION, served: version });
            }
            parse_release(release, version, &final_url, &trust)
        }
    }
}

fn matches_manifest_coords(doc: &Value, app: &str, artifact: &str, channel: &str) -> bool {
    doc["app"].as_str() == Some(app) && doc["artifact"].as_str() == Some(artifact) && doc["channel"].as_str() == Some(channel)
}

fn history_spec<'a>(source: &'a str, index: &Value) -> Option<(&'a str, &'a str, &'a str, &'a str, u64)> {
    if source.contains(['?', '#']) {
        return None;
    }
    let (before_channel, channel) = source.strip_suffix(".json")?.rsplit_once('/')?;
    let (app_prefix, artifact) = before_channel.rsplit_once('/')?;
    let (before_app, app) = app_prefix.rsplit_once('/')?;
    let valid_seg = |s: &str| !s.is_empty() && s != "." && s != "..";
    if before_app.is_empty() || before_app.ends_with('/') || !valid_seg(app) || !valid_seg(artifact) || !valid_seg(channel) {
        return None;
    }
    if !matches_manifest_coords(index, app, artifact, channel) {
        return None;
    }
    let seq = index["sequence"].as_u64()?;
    (seq > 1).then_some((app_prefix, app, artifact, channel, seq))
}

/// Extracts revocation entries from `slots`. Fails closed (`None`) if any present slot is not a
/// JSON array of strings (including explicit `null`) or if `require_explicit` is true and no
/// array slot is present.
fn collect_revoked_versions(slots: &[Option<&Value>], require_explicit: bool) -> Option<Vec<String>> {
    let mut revoked = Vec::new();
    let mut has_array = false;
    for slot in slots {
        match slot {
            None => {}
            Some(Value::Array(arr)) => {
                has_array = true;
                for entry in arr {
                    revoked.push(entry.as_str()?.to_owned());
                }
            }
            Some(_) => return None,
        }
    }
    (!require_explicit || has_array).then_some(revoked)
}

fn is_revoked_version(revoked: &[String], raw_version: &str, version: Version) -> bool {
    revoked.iter().any(|e| e == raw_version || Version::parse(e) == Some(version))
}

/// Searches in-manifest `metadata.history` entries from an `opencode.ai/update` envelope for the
/// newest non-revoked compatible revision satisfying this build's trust rule, with zero extra
/// HTTP requests.
fn find_compatible_in_metadata_history(
    metadata: &Value,
    revoked: &[String],
    final_url: &str,
    trust: &Trust,
) -> Option<Release> {
    let history = metadata.get("history")?.as_array()?;
    let mut best: Option<Release> = None;
    for entry in history {
        if !entry.is_object() {
            continue;
        }
        let Some(raw_version) = entry["version"].as_str() else { continue };
        let Some(version) = Version::parse(raw_version) else { continue };
        if !version.accepted() || is_revoked_version(revoked, raw_version, version) {
            continue;
        }
        if best.as_ref().is_some_and(|cur| cur.version >= version) {
            continue;
        }
        if let Ok(found) = parse_release(entry, version, final_url, trust) {
            best = Some(found);
        }
    }
    best
}

/// Walks immutable history manifests (`<app_prefix>/history/<artifact>/<channel>/<seq>.json`)
/// when the live channel serves a newer `ENGINE_REVISION`, picking the newest non-revoked
/// compatible engine satisfying this build's trust rule. Fails closed if `revoked_versions` is absent.
fn find_compatible_in_history(index: &Value, source: &str, trust: &Trust) -> Option<Release> {
    let (app_prefix, app, artifact, channel, latest_seq) = history_spec(source, index)?;
    let revoked = collect_revoked_versions(
        &[
            index["release"].get("revoked_versions"),
            index["release"].get("revokedVersions"),
            index.get("revoked_versions"),
            index.get("revokedVersions"),
        ],
        true,
    )?;
    let min_seq = latest_seq.saturating_sub(MAX_HISTORY_LOOKBACK).max(1);
    let started = Instant::now();

    for seq in (min_seq..latest_seq).rev() {
        let Some(remaining) = HISTORY_DEADLINE.checked_sub(started.elapsed()).filter(|d| !d.is_zero()) else { break };
        let history_url = format!("{app_prefix}/history/{artifact}/{channel}/{seq}.json");
        if !trust.allows_url(&history_url) {
            break;
        }
        let (final_hist_url, bytes) = match fetch_small(&history_url, remaining.min(Duration::from_secs(5)), trust) {
            Ok(fetched) => fetched,
            Err(Fault::Unreachable { .. } | Fault::Blocked { .. }) => break,
            Err(_) => continue,
        };
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        let Ok(hist) = serde_json::from_str::<Value>(text) else { continue };
        if !matches_manifest_coords(&hist, app, artifact, channel) || hist["sequence"].as_u64() != Some(seq) {
            continue;
        }
        let release = &hist["release"];
        let Some(raw_version) = release["version"].as_str() else { continue };
        let Some(version) = Version::parse(raw_version) else { continue };
        if version.revision < ENGINE_REVISION {
            break;
        }
        if !version.accepted() || is_revoked_version(&revoked, raw_version, version) {
            continue;
        }
        if let Ok(found) = parse_release(release, version, &final_hist_url, trust) {
            return Some(found);
        }
    }
    None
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

/// The index, whole (it's a few hundred bytes; at most 1 MB is read), validating every redirect
/// hop against `trust` under one shared whole-request `timeout` and returning `(final_url, bytes)`.
fn fetch_small(url: &str, timeout: Duration, trust: &Trust) -> Result<(String, Vec<u8>), Fault> {
    net_trust::sidecar::fetch_small_checked(url, timeout, trust).map_err(|err| match err {
        CheckedFetchError::FileNotFound => Fault::NotPublished,
        CheckedFetchError::Untrusted => Fault::Untrusted(Distrust::Rule),
        CheckedFetchError::Request(e) => crate::download::request_fault(url, *e),
        CheckedFetchError::Io(e) => crate::download::io_fault(url, &e),
    })
}
