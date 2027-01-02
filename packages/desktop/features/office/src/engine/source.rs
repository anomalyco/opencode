//! Where a new office engine comes from and which engines this build accepts: the two inputs a
//! release sets, [`SOURCE`] and [`TRUST`], and the release this platform picks from the source's
//! index (both `opencode.ai/update` 3-segment envelopes with in-manifest `metadata.history` and
//! legacy `anoma.ly/release` indexes with `/history/<seq>.json`). Mirrors
//! `crates/browser-pane/src/source.rs`.

#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use net_trust::sidecar::SidecarTrust as Trust;
#[cfg(not(target_arch = "wasm32"))]
use net_trust::sidecar::{CheckedFetchError, Prefer, beside_index, bundled_index, is_loopback_or_local_url, mirror, pick, resolve_relative_url};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use super::installer::{Distrust, Fault, OFFICE_ENGINE_REVISION, TRUST_MARKER, Version};

/// Maximum accepted archive byte size (512 MiB).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of prior immutable history manifests checked when the live index is newer.
#[cfg(not(target_arch = "wasm32"))]
const MAX_HISTORY_LOOKBACK: u64 = 16;
/// Total wall-clock budget for scanning immutable history manifests.
#[cfg(not(target_arch = "wasm32"))]
const HISTORY_DEADLINE: Duration = Duration::from_secs(10);

/// The index's URL: `https://`, `http://` (loopback only, unless the trust rule is a publisher or
/// hashes), or `file:`. Set when the app is built (`OPENCODE_OFFICE_ENGINE_SOURCE`); the same
/// variable set when the app runs names a mirror (`net_trust::sidecar::mirror`).
pub const SOURCE: &str = match option_env!("OPENCODE_OFFICE_ENGINE_SOURCE") {
    Some(s) => s,
    None => DEV_SOURCE,
};

/// Which archives install (`OPENCODE_OFFICE_ENGINE_TRUST`, set when the app is built):
/// - `publisher:<name>`: every program and library in it is signed by `<name>`.
/// - `sha256:<hex>[,<hex>...]`: the archive is one of these.
/// - `local`: whatever a loopback or `file:` source lists, checked against size and SHA-256.
pub const TRUST: &str = match option_env!("OPENCODE_OFFICE_ENGINE_TRUST") {
    Some(t) => t,
    None => DEV_TRUST,
};

const RELEASE_SOURCE: &str = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(ch) if matches!(ch.as_bytes(), b"stable" | b"latest") => {
        "https://opencode.ai/update/api/latest/office-engine/opencode"
    }
    Some(ch) if matches!(ch.as_bytes(), b"dev") => {
        "https://opencode.ai/update/api/dev/office-engine/opencode"
    }
    Some(ch) if matches!(ch.as_bytes(), b"beta") => "",
    None => {
        if cfg!(debug_assertions) {
            "https://opencode.ai/update/api/dev/office-engine/opencode"
        } else {
            ""
        }
    }
    Some(ch) if matches!(ch.as_bytes(), b"" | b"local") => {
        if cfg!(debug_assertions) {
            "https://opencode.ai/update/api/dev/office-engine/opencode"
        } else {
            ""
        }
    }
    Some(_) => panic!(
        "unknown OPENCODE_RUNE_BUILD_CHANNEL; expected 'dev', 'stable', 'latest', 'beta', or 'local'"
    ),
};
const _: &str = RELEASE_SOURCE;

#[cfg(all(windows, debug_assertions))]
const DEV_SOURCE: &str = "http://127.0.0.1:47982/index.json";
#[cfg(all(windows, debug_assertions))]
const DEV_TRUST: &str = "local";

#[cfg(all(windows, not(debug_assertions)))]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(all(windows, not(debug_assertions)))]
const DEV_TRUST: &str = "publisher:Anomaly Innovations, Inc https://anoma.ly/";

#[cfg(target_os = "macos")]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(target_os = "macos")]
const DEV_TRUST: &str = "publisher:5NZ4Q7NXJ4";

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DEV_TRUST: &str = "";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DEV_SOURCE: &str = RELEASE_SOURCE;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DEV_TRUST: &str = "";

#[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
const DEV_SOURCE: &str = "";
#[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
const DEV_TRUST: &str = "";

/// This platform's target in the release index (audited directly by `.github/release/opencode-rune-check-office.sh`).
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

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub(crate) struct Release {
    pub version: Version,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub trust: Trust,
}

/// The offline package's folder for this engine (`net_trust::sidecar::bundled_index`).
#[cfg(not(target_arch = "wasm32"))]
const BUNDLED: &str = "office";

/// The engine source and trust rule in force: a mirror or the build's source, and the build's trust
/// rule. Only debug builds take the rule from the environment: a mirror's archives have to pass it.
#[cfg(not(target_arch = "wasm32"))]
fn inputs() -> (String, String) {
    (
        mirror("OPENCODE_OFFICE_ENGINE_SOURCE").unwrap_or_else(|| SOURCE.to_owned()),
        net_trust::sidecar::debug_env_string("OPENCODE_OFFICE_ENGINE_TRUST").unwrap_or_else(|| TRUST.to_owned()),
    )
}

#[cfg(target_arch = "wasm32")]
fn inputs() -> (String, String) {
    (SOURCE.to_owned(), TRUST.to_owned())
}

/// The offline package's index, unless a mirror takes its place.
#[cfg(not(target_arch = "wasm32"))]
fn bundled() -> Option<String> {
    if mirror("OPENCODE_OFFICE_ENGINE_SOURCE").is_some() { None } else { bundled_index(BUNDLED) }
}

#[cfg(target_arch = "wasm32")]
fn bundled() -> Option<String> {
    None
}

/// Whether this build has both a source and a trust rule to download an office engine.
pub fn configured() -> bool {
    let (source, trust) = inputs();
    TARGET != "unsupported" && !trust.trim().is_empty() && (!source.trim().is_empty() || bundled().is_some())
}

/// The source read first: the offline package's index or the configured URL (for diagnostics
/// and `--office-check`).
pub fn source_url() -> String {
    bundled().unwrap_or_else(|| inputs().0)
}

/// Parsed manifest envelope: either the `opencode.ai/update` 3-segment JSON envelope or the
/// legacy `anoma.ly/release` manifest.
#[cfg(not(target_arch = "wasm32"))]
enum Envelope<'a> {
    Update { version: &'a str, metadata: &'a Value },
    Legacy { release: &'a Value, version: &'a str },
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn latest() -> Result<Release, Fault> {
    let (source, trust) = inputs();
    pick(bundled().as_deref(), source.trim(), Prefer::Bundled, |index| latest_from(index, &trust))
}

#[cfg(not(target_arch = "wasm32"))]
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
                return Err(Fault::Incompatible { expected: OFFICE_ENGINE_REVISION, served: version });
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
                if version.revision > OFFICE_ENGINE_REVISION
                    && let Some(compatible) = find_compatible_in_history(&index, source, &trust)
                {
                    return Ok(compatible);
                }
                return Err(Fault::Incompatible { expected: OFFICE_ENGINE_REVISION, served: version });
            }
            parse_release(release, version, &final_url, &trust)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_release(release: &Value, version: Version, source: &str, trust: &Trust) -> Result<Release, Fault> {
    let target = &release["targets"][TARGET];
    let (Some(url), Some(size), Some(sha256)) = (target["url"].as_str(), target["size"].as_u64(), target["sha256"].as_str()) else {
        return Err(Fault::NotPublished);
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
    Ok(Release { version, url: resolved, size, sha256, trust: trust.clone() })
}

#[cfg(not(target_arch = "wasm32"))]
fn matches_manifest_coords(doc: &Value, app: &str, artifact: &str, channel: &str) -> bool {
    doc["app"].as_str() == Some(app) && doc["artifact"].as_str() == Some(artifact) && doc["channel"].as_str() == Some(channel)
}

#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
fn is_revoked_version(revoked: &[String], raw_version: &str, version: Version) -> bool {
    revoked.iter().any(|e| e == raw_version || Version::parse(e) == Some(version))
}

/// Searches in-manifest `metadata.history` entries from an `opencode.ai/update` envelope for the
/// newest non-revoked compatible revision satisfying this build's trust rule, with zero extra
/// HTTP requests.
#[cfg(not(target_arch = "wasm32"))]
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
/// when the live channel serves a newer `OFFICE_ENGINE_REVISION`, picking the newest non-revoked
/// compatible engine satisfying this build's trust rule. Fails closed if `revoked_versions` is absent.
#[cfg(not(target_arch = "wasm32"))]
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
        if version.revision < OFFICE_ENGINE_REVISION {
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn accepts_install(version_dir: &std::path::Path) -> bool {
    Trust::parse(&inputs().1).is_some_and(|t| t.accepts_dir(version_dir, TRUST_MARKER))
}

/// The index, whole (it's a few hundred bytes; at most 1 MB is read), validating every redirect
/// hop against `trust` under one shared whole-request `timeout` and returning `(final_url, bytes)`.
#[cfg(not(target_arch = "wasm32"))]
fn fetch_small(url: &str, timeout: Duration, trust: &Trust) -> Result<(String, Vec<u8>), Fault> {
    net_trust::sidecar::fetch_small_checked(url, timeout, trust).map_err(|err| match err {
        CheckedFetchError::FileNotFound => Fault::NotPublished,
        CheckedFetchError::Untrusted => Fault::Untrusted(Distrust::Rule),
        CheckedFetchError::Request(e) => super::download::request_fault(url, *e),
        CheckedFetchError::Io(e) => super::download::io_fault(url, &e),
    })
}
