//! Update feed protocol parser and decision rules supporting both legacy Anomaly Release v1
//! (`https://anoma.ly/release`) and the unified OpenCode Update feed (`https://opencode.ai/update`).
//! Versions are display text and never ordered: an install updates whenever the channel's current
//! release differs from the running build.

use serde_json::Value;

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
pub const DEFAULT_SERVICE_URL: &str = "https://anoma.ly/release";
pub const APP_NAME: &str = "opencode";
pub const ARTIFACT_NAME: &str = "desktop-rune";
/// Product name and distribution segments on `opencode.ai/update` (`/api/{channel}/desktop/opencode`).
pub const UPDATE_NAME: &str = "desktop";
pub const UPDATE_DISTRIBUTION: &str = "opencode";
pub const TARGET_MACOS_ARM64: &str = "macos-arm64";
pub const PATCH_FORMAT_OCPATCH_V1: &str = "ocpatch-v1";

/// Which update service wire format a feed base URL or manifest speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedProtocol {
    /// Legacy Anomaly Release v1 (`https://anoma.ly/release`):
    /// `{base}/opencode/desktop-rune/{channel}.json` and `{base}/opencode/desktop-rune/{channel}/{target}`.
    AnomalyRelease,
    /// Unified OpenCode Update service (`https://opencode.ai/update`):
    /// `{base}/api/{channel}/desktop/opencode` and `{base}/api/{channel}/desktop/opencode/{target}`.
    OpenCodeUpdate,
}

/// Detects whether `service_base` targets an `opencode.ai/update`-style feed (host `opencode.ai` /
/// `*.opencode.ai`, or a path ending in `/update` or `/api` so loopback debug servers can serve
/// either protocol cleanly) or legacy `anoma.ly/release`.
pub fn feed_protocol(service_base: &str) -> FeedProtocol {
    let Some((host, path)) = super::feed::url_host_and_path(service_base) else {
        return FeedProtocol::AnomalyRelease;
    };
    let is_opencode_host = host.eq_ignore_ascii_case("opencode.ai")
        || (host.len() > ".opencode.ai".len()
            && host.as_bytes()[host.len() - ".opencode.ai".len()..].eq_ignore_ascii_case(b".opencode.ai"));
    let trimmed_path = path.trim_end_matches('/');
    let is_update_path = trimmed_path.ends_with("/update") || trimmed_path.ends_with("/api");
    if is_opencode_host || is_update_path {
        FeedProtocol::OpenCodeUpdate
    } else {
        FeedProtocol::AnomalyRelease
    }
}

/// Maps a build channel to the `opencode.ai/update` channel segment: `"stable"` -> `"latest"`,
/// while `"dev"`, `"beta"`, etc. pass through unchanged.
pub fn update_channel(channel: &str) -> &str {
    match channel {
        "stable" => "latest",
        other => other,
    }
}

/// The channel segment sent on the wire for `service_base` (`"stable"` -> `"latest"` on
/// `opencode.ai/update`; unchanged on legacy `anoma.ly/release`).
pub fn wire_channel<'a>(service_base: &str, channel: &'a str) -> &'a str {
    match feed_protocol(service_base) {
        FeedProtocol::AnomalyRelease => channel,
        FeedProtocol::OpenCodeUpdate => update_channel(channel),
    }
}

/// Archive format of an update target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarZst,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub from_sha256: String,
    pub from_version: Option<String>,
    pub format: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub format: ArchiveFormat,
    pub patches: Vec<Patch>,
}

impl Target {
    /// Selects a supported binary delta patch for the currently installed build.
    ///
    /// Prefers an exact `from_sha256` match when the installed archive digest is recorded; if no
    /// patch matches by SHA-256 (fresh DMG/setup install without `rune.installedRelease`, or
    /// transitioning from a legacy `.zip` install to a `-zst` target), falls back to matching
    /// `from_version`. Safety never depends on this hint: every patched file is SHA-256 verified
    /// and the reconstructed bundle passes full OS code-signature and version verification,
    /// falling back to the full archive on any mismatch.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    pub fn select_patch(&self, installed_sha256: Option<&str>, running_version: &str) -> Option<&Patch> {
        let eligible = |p: &&Patch| p.format == PATCH_FORMAT_OCPATCH_V1 && p.size > 0 && p.size < self.size;
        if let Some(sha) = installed_sha256.filter(|s| !s.is_empty())
            && let Some(patch) = self.patches.iter().find(|p| eligible(p) && p.from_sha256.eq_ignore_ascii_case(sha))
        {
            return Some(patch);
        }
        self.patches
            .iter()
            .find(|p| eligible(p) && p.from_version.as_deref() == Some(running_version))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes_url: Option<String>,
    pub rollout_percent: u8,
    pub required: bool,
    pub target: Option<Target>,
    /// Secondary target for the same release (e.g. legacy `.zip` alongside `.tar.zst`) used for
    /// runtime fallback if the primary target fails to download, unpack, or verify.
    pub fallback: Option<Target>,
    /// SHA-256 digests of fallback targets for the same release (e.g. legacy `.zip` alongside
    /// `.tar.zst`) so an install already running this release from another archive format is
    /// recognized as up to date.
    pub alternate_sha256s: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub protocol: FeedProtocol,
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub sequence: u64,
    pub release: Release,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    UpToDate,
    NoTarget,
    RolloutDeferred { version: String },
    Install { version: String, target: Target, fallback: Option<Target> },
}

fn opencode_update_endpoint(service_base: &str, channel: &str) -> String {
    let base = service_base.trim_end_matches('/');
    let mapped = update_channel(channel);
    if base.ends_with("/api") {
        format!("{base}/{mapped}/{UPDATE_NAME}/{UPDATE_DISTRIBUTION}")
    } else {
        format!("{base}/api/{mapped}/{UPDATE_NAME}/{UPDATE_DISTRIBUTION}")
    }
}

fn append_current_query(endpoint: String, current_version: Option<&str>) -> String {
    if let Some(version) = current_version
        .filter(|v| !v.chars().any(char::is_control))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        && let Ok(mut parsed) = url::Url::parse(&endpoint)
    {
        parsed.query_pairs_mut().append_pair("current", version);
        return parsed.into();
    }
    endpoint
}

/// Manifest URL for `service_base` and `channel`.
///
/// For unified `opencode.ai/update` feeds, appends URL-encoded `?current=<version>` when
/// `current_version` is provided so the live `opencode.ai/update` Worker receives the running
/// version for `minimum`-version stepping while desktop keeps `User-Agent:
/// opencode/<channel>/<version>/desktop` verbatim. Legacy `anoma.ly/release` manifest URLs
/// carry no query string.
pub fn manifest_url(service_base: &str, channel: &str, current_version: Option<&str>) -> String {
    match feed_protocol(service_base) {
        FeedProtocol::AnomalyRelease => {
            format!("{}/{APP_NAME}/{ARTIFACT_NAME}/{channel}.json", service_base.trim_end_matches('/'))
        }
        FeedProtocol::OpenCodeUpdate => {
            append_current_query(opencode_update_endpoint(service_base, channel), current_version)
        }
    }
}

/// Direct download URL for `target_slug` on `service_base` and `channel`.
///
/// For unified `opencode.ai/update` feeds, appends URL-encoded `?current=<version>` when
/// `current_version` is provided so system browser downloads (which omit the updater's
/// `User-Agent`) still preserve `minimum`-version stepping on the 302 redirect. Legacy
/// `anoma.ly/release` links carry no query string.
pub fn artifact_url(
    service_base: &str,
    channel: &str,
    target_slug: &str,
    current_version: Option<&str>,
) -> String {
    match feed_protocol(service_base) {
        FeedProtocol::AnomalyRelease => {
            format!("{}/{APP_NAME}/{ARTIFACT_NAME}/{channel}/{target_slug}", service_base.trim_end_matches('/'))
        }
        FeedProtocol::OpenCodeUpdate => {
            let endpoint = format!("{}/{target_slug}", opencode_update_endpoint(service_base, channel));
            append_current_query(endpoint, current_version)
        }
    }
}

/// Resolves a manifest target or patch URL (absolute `https://`, root-relative `/...`, or
/// path-relative such as `./files/build.tar.zst` or `patches/from-prev.ocpatch`) against
/// `manifest_url`, rejecting network-path references, disallowed schemes, and non-HTTPS URLs
/// (except loopback `http://` in debug builds).
pub fn resolve_target_url(manifest_url: &str, target_url: &str) -> Result<String, String> {
    if !super::feed::allowed_update_url(manifest_url) {
        return Err(fail(format_args!("refusing insecure manifest URL: {manifest_url}")));
    }
    if target_url.chars().any(char::is_control) {
        return Err(fail(format_args!("invalid target URL: {target_url}")));
    }
    let target = target_url.trim();
    if target.is_empty() {
        return Err("empty target URL".into());
    }
    let starts_network_path = target
        .as_bytes()
        .get(..2)
        .is_some_and(|pair| matches!(pair[0], b'/' | b'\\') && matches!(pair[1], b'/' | b'\\'));
    if starts_network_path || target.starts_with('\\') {
        return Err(fail(format_args!("refusing network-path target URL: {target_url}")));
    }
    if let Some((scheme, _)) = target.split_once(':')
        && !scheme.contains('/')
        && !scheme.contains('\\')
        && !scheme.contains('?')
        && !scheme.contains('#')
        && !scheme.eq_ignore_ascii_case("https")
        && !scheme.eq_ignore_ascii_case("http")
    {
        return Err(fail(format_args!("refusing disallowed scheme in target URL: {target_url}")));
    }
    let base = url::Url::parse(manifest_url)
        .map_err(|e| fail(format_args!("invalid manifest URL {manifest_url}: {e}")))?;
    let resolved = base
        .join(target)
        .map_err(|e| fail(format_args!("invalid target URL {target_url}: {e}")))?;
    if !matches!(resolved.scheme(), "https" | "http") {
        return Err(fail(format_args!("refusing disallowed scheme in target URL: {resolved}")));
    }
    if !super::feed::allowed_update_url(resolved.as_str()) {
        return Err(fail(format_args!("refusing insecure target URL: {resolved}")));
    }
    Ok(resolved.into())
}

fn archive_format(target_name: &str, url: &str) -> ArchiveFormat {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if target_name.ends_with("-zst") || path.ends_with(".tar.zst") {
        ArchiveFormat::TarZst
    } else {
        ArchiveFormat::Zip
    }
}

pub fn parse_manifest(text: &str, manifest_url: &str, target_name: &str) -> Result<Manifest, String> {
    parse_manifest_targets(text, manifest_url, &[target_name])
}

/// Parses a release manifest in either the legacy Anomaly Release v1 envelope (`schema: 1`) or
/// the unified `opencode.ai/update` envelope (`{ channel, name, distribution, version, minimum,
/// metadata }`), selecting the first target present from `preferred_targets` (in priority order)
/// and recording the SHA-256 of any remaining present candidates in `Release::alternate_sha256s`.
pub fn parse_manifest_targets(text: &str, manifest_url: &str, preferred_targets: &[&str]) -> Result<Manifest, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| fail(format_args!("malformed manifest JSON: {e}")))?;
    if v.get("schema").is_some() {
        parse_anomaly_release_manifest(&v, manifest_url, preferred_targets)
    } else if v.get("distribution").is_some() || v.get("name").is_some() || v.get("metadata").is_some() {
        parse_opencode_update_manifest(&v, manifest_url, preferred_targets)
    } else {
        Err("unsupported manifest schema".into())
    }
}

fn str_field(obj: &Value, key: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| fail(format_args!("manifest missing {key}")))
}

fn parse_target(candidate: &str, t: &Value, manifest_url: &str) -> Result<Target, String> {
    let raw_url = str_field(t, "url")?;
    let url = resolve_target_url(manifest_url, &raw_url)?;
    let size = t.get("size").and_then(Value::as_u64).ok_or_else(|| "target missing size".to_owned())?;
    let sha256 = str_field(t, "sha256")?.to_ascii_lowercase();
    if !is_sha256_hex(&sha256) {
        return Err("target sha256 must be 64 hex chars".into());
    }
    let format = archive_format(candidate, &url);
    let patches = parse_patches(t.get("patches"), manifest_url, &sha256);
    Ok(Target { url, size, sha256, format, patches })
}

struct ParsedTargets {
    target: Option<Target>,
    fallback: Option<Target>,
    alternate_sha256s: Vec<String>,
}

fn parse_targets(
    targets: Option<&Value>,
    manifest_url: &str,
    preferred_targets: &[&str],
) -> Result<ParsedTargets, String> {
    let mut target = None;
    let mut fallback = None;
    let mut alternate_sha256s = Vec::new();
    if let Some(targets) = targets {
        for &candidate in preferred_targets {
            let Some(t) = targets.get(candidate) else { continue };
            if target.is_none() {
                target = Some(parse_target(candidate, t, manifest_url)?);
            } else if fallback.is_none()
                && let Ok(fb) = parse_target(candidate, t, manifest_url)
            {
                alternate_sha256s.push(fb.sha256.clone());
                fallback = Some(fb);
            } else if let Some(sha) = t.get("sha256").and_then(Value::as_str)
                && is_sha256_hex(sha)
            {
                alternate_sha256s.push(sha.to_ascii_lowercase());
            }
        }
    }
    Ok(ParsedTargets { target, fallback, alternate_sha256s })
}

fn parse_anomaly_release_manifest(
    v: &Value,
    manifest_url: &str,
    preferred_targets: &[&str],
) -> Result<Manifest, String> {
    if v.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported manifest schema".into());
    }
    let app = str_field(v, "app")?;
    let artifact = str_field(v, "artifact")?;
    let channel = str_field(v, "channel")?;
    let sequence = v
        .get("sequence")
        .and_then(Value::as_u64)
        .ok_or_else(|| "manifest missing sequence".to_owned())?;
    let rel = v.get("release").ok_or_else(|| "manifest missing release".to_owned())?;
    let version = str_field(rel, "version")?;
    let rollout_u64 = rel
        .get("rollout_percent")
        .and_then(Value::as_u64)
        .ok_or_else(|| "manifest missing rollout_percent".to_owned())?;
    let rollout_percent = u8::try_from(rollout_u64)
        .ok()
        .filter(|p| *p <= 100)
        .ok_or_else(|| "manifest rollout_percent out of range".to_owned())?;
    let required = match rel.get("required") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err("manifest release.required must be a boolean".into()),
    };
    let notes_url = rel.get("notes_url").and_then(Value::as_str).map(str::to_owned);
    let ParsedTargets { target, fallback, alternate_sha256s } = parse_targets(rel.get("targets"), manifest_url, preferred_targets)?;
    Ok(Manifest {
        protocol: FeedProtocol::AnomalyRelease,
        app,
        artifact,
        channel,
        sequence,
        release: Release { version, notes_url, rollout_percent, required, target, fallback, alternate_sha256s },
    })
}

fn parse_opencode_update_manifest(
    v: &Value,
    manifest_url: &str,
    preferred_targets: &[&str],
) -> Result<Manifest, String> {
    let channel = str_field(v, "channel")?;
    let name = str_field(v, "name")?;
    let distribution = str_field(v, "distribution")?;
    let version = str_field(v, "version")?;
    let required = match v.get("minimum") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err("manifest minimum must be a boolean".into()),
    };
    let meta = v
        .get("metadata")
        .filter(|m| m.is_object())
        .ok_or_else(|| "manifest missing metadata".to_owned())?;
    let notes_url = meta
        .get("notes_url")
        .or_else(|| v.get("notes_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let ParsedTargets { target, fallback, alternate_sha256s } = parse_targets(meta.get("targets"), manifest_url, preferred_targets)?;
    Ok(Manifest {
        protocol: FeedProtocol::OpenCodeUpdate,
        app: distribution,
        artifact: name,
        channel,
        sequence: 0,
        release: Release {
            version,
            notes_url,
            rollout_percent: 100,
            required,
            target,
            fallback,
            alternate_sha256s,
        },
    })
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses optional `patches` entries leniently so unknown future formats or malformed patch
/// metadata never prevent a valid full-archive update.
fn parse_patches(value: Option<&Value>, manifest_url: &str, target_sha256: &str) -> Vec<Patch> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let from_sha256 = item.get("from_sha256").and_then(Value::as_str)?.to_ascii_lowercase();
            let sha256 = item.get("sha256").and_then(Value::as_str)?.to_ascii_lowercase();
            if !is_sha256_hex(&from_sha256) || !is_sha256_hex(&sha256) {
                return None;
            }
            if from_sha256 == target_sha256 || sha256 == target_sha256 || sha256 == from_sha256 {
                return None;
            }
            let format = item.get("format").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
            let raw_url = item.get("url").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let url = resolve_target_url(manifest_url, raw_url).ok()?;
            let size = item.get("size").and_then(Value::as_u64).filter(|s| *s > 0)?;
            let from_version = item.get("from_version").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            Some(Patch { from_sha256, from_version, format, url, size, sha256 })
        })
        .collect()
}

pub fn decide(
    manifest: &Manifest,
    expected_channel: &str,
    running_version: &str,
    installed_sha256: Option<&str>,
    rollout_bucket: u8,
) -> Result<Decision, String> {
    let (expected_app, expected_artifact, expected_feed_channel) = match manifest.protocol {
        FeedProtocol::AnomalyRelease => (APP_NAME, ARTIFACT_NAME, expected_channel),
        FeedProtocol::OpenCodeUpdate => (UPDATE_DISTRIBUTION, UPDATE_NAME, update_channel(expected_channel)),
    };
    if manifest.app != expected_app {
        return Err(fail(format_args!("wrong app in manifest: {}", manifest.app)));
    }
    if manifest.artifact != expected_artifact {
        return Err(fail(format_args!("wrong artifact in manifest: {}", manifest.artifact)));
    }
    if manifest.channel != expected_feed_channel {
        return Err(fail(format_args!("wrong channel in manifest: {}", manifest.channel)));
    }
    let Some(target) = &manifest.release.target else {
        return Ok(Decision::NoTarget);
    };
    let already_running = match installed_sha256 {
        Some(sha) if !sha.is_empty() => {
            sha.eq_ignore_ascii_case(&target.sha256)
                || manifest.release.alternate_sha256s.iter().any(|alt| sha.eq_ignore_ascii_case(alt))
        }
        _ => manifest.release.version == running_version,
    };
    if already_running {
        return Ok(Decision::UpToDate);
    }
    if !manifest.release.required
        && (manifest.release.rollout_percent == 0 || rollout_bucket >= manifest.release.rollout_percent)
    {
        return Ok(Decision::RolloutDeferred { version: manifest.release.version.clone() });
    }
    Ok(Decision::Install {
        version: manifest.release.version.clone(),
        target: target.clone(),
        fallback: manifest.release.fallback.clone(),
    })
}
