//! Local OpenCode background service registration parsing, `/api/info` probing, and
//! compatibility/replacement decisions (`packages/client/src/service-probe.ts`,
//! `service-version.ts`).

#![forbid(unsafe_code)]

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;

/// Info (`packages/client/src/service.ts:47-58`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct Info {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) version: Option<String>,
    pub(super) url: String,
    pub(super) pid: u32,
    #[serde(default)]
    pub(super) password: Option<String>,
}

/// Endpoint (`packages/client/src/service.ts:2-13`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub(super) url: String,
    pub(super) password: Option<String>,
}

/// LocalService.state (`packages/client/src/service-probe.ts:14`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServiceState {
    Ready,
    Waiting,
    Failed,
}

/// LocalService (`packages/client/src/service-probe.ts:10-16`).
#[derive(Clone, Debug)]
pub(super) struct LocalService {
    pub(super) info: Info,
    pub(super) endpoint: Endpoint,
    pub(super) version: Option<String>,
    pub(super) state: ServiceState,
    pub(super) compatible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PtyMode {
    Clear,
    Handoff,
}

/// decide outcome (`packages/client/src/service-probe.ts:22-32`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Reuse,
    Wait,
    Replace { pty: PtyMode },
    Fail(String),
}

/// Normalizes a local service URL to `<scheme>://<host>[:<port>]`, matching
/// `opencode_kit::local_service::parse_service_json` (`0.0.0.0` / `localhost` -> `127.0.0.1`,
/// `[::]` -> `[::1]`).
pub(super) fn normalize_origin(raw: &str) -> Option<String> {
    let mut parsed = url::Url::parse(raw.trim()).ok()?;
    match parsed.host_str() {
        Some("0.0.0.0" | "localhost") => {
            let _ = parsed.set_host(Some("127.0.0.1"));
        }
        Some("[::]" | "::") => {
            let _ = parsed.set_host(Some("[::1]"));
        }
        _ => {}
    }
    let scheme = parsed.scheme();
    let host = parsed.host_str()?;
    match parsed.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

/// headers() (`packages/client/src/service-probe.ts:90-95`).
pub(super) fn auth_header(password: Option<&str>) -> Option<String> {
    let pw = password.filter(|p| !p.is_empty())?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("opencode:{pw}"));
    Some(format!("Basic {encoded}"))
}

/// same() (`packages/client/src/service-probe.ts:44-46`).
pub(super) fn same_info(left: &Info, right: &Info) -> bool {
    left.id == right.id && left.version == right.version && left.url == right.url && left.pid == right.pid
}

pub(super) fn same_registration(left: &Info, right: &Info) -> bool {
    same_info(left, right) && left.password == right.password
}

/// How a running local background service's version is matched before reusing or replacing it
/// (`packages/cli-rs/parity/deviations/S03-never-replace.md`, `#55429`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VersionRequirement<'a> {
    /// Accept any version (reconnects, beta channel, unbundled CLI, or reused dev server).
    Any,
    /// Reject only strictly older ordered releases; keep newer releases, same-core prereleases,
    /// and unordered builds (`0.0.0-dev-*`, `0.0.0-beta-*`, `local`) so launch never downgrades.
    AtLeast(&'a str),
    /// Require exact string equality (explicit user-triggered "Restart local server").
    Exact(&'a str),
}

/// Parses the ordered `[major, minor, patch]` release core from a version string, matching
/// `packages/cli-rs/crates/service/src/discover.rs::older` and
/// `packages/cli/src/services/service-version.ts::older`.
///
/// Builds without a release number (`local`, `0.0.0`, `0.0.0-dev-*`, `0.0.0-beta-*`, malformed
/// strings) return `None` and have no release order; prereleases share their release core.
fn release_core(version: &str) -> Option<[u64; 3]> {
    let trimmed = version.trim();
    let trimmed = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    let (core, rest) = match trimmed.find(['-', '+']) {
        Some(idx) => (&trimmed[..idx], Some(&trimmed[idx..])),
        None => (trimmed, None),
    };
    if let Some(suffix) = rest {
        let valid_ident = |s: &str| {
            !s.is_empty()
                && s.split('.').all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        };
        if let Some(after_dash) = suffix.strip_prefix('-') {
            let (pre, build) = match after_dash.split_once('+') {
                Some((p, b)) => (p, Some(b)),
                None => (after_dash, None),
            };
            if !valid_ident(pre) || build.is_some_and(|b| !valid_ident(b)) {
                return None;
            }
        } else if let Some(build) = suffix.strip_prefix('+')
            && !valid_ident(build)
        {
            return None;
        }
    }
    let parse_part = |part: &str| -> Option<u64> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let mut parts = core.split('.');
    let release = [parse_part(parts.next()?)?, parse_part(parts.next()?)?, parse_part(parts.next()?)?];
    (parts.next().is_none() && release != [0, 0, 0]).then_some(release)
}

/// Whether `running` is strictly older than `required` by ordered release number.
/// Unordered builds (`local`, `0.0.0-dev-*`, `0.0.0-beta-*`, unparseable strings) are never
/// considered older than anything, and nothing is considered older than them.
fn is_older_release(running: &str, required: &str) -> bool {
    matches!((release_core(running), release_core(required)), (Some(a), Some(b)) if a < b)
}

/// matchesVersion() (`packages/client/src/service-version.ts:3-8`,
/// `packages/cli-rs/parity/deviations/S03-never-replace.md`).
pub(super) fn matches_version(version: Option<&str>, required: VersionRequirement<'_>) -> bool {
    match required {
        VersionRequirement::Any => true,
        VersionRequirement::AtLeast(req) => {
            version.is_some_and(|ver| !ver.trim().is_empty() && !is_older_release(ver, req))
        }
        VersionRequirement::Exact(req) => version == Some(req),
    }
}

pub(super) const ERR_INCOMPATIBLE_PROTOCOL: &str =
    "Background service uses an incompatible health protocol. Update this client or explicitly restart the service.";
pub(super) const ERR_START_FAILED: &str = "Background service failed to start";

/// decide() (`packages/client/src/service-probe.ts:22-32`).
pub(super) fn decide(service: &LocalService, required: VersionRequirement<'_>) -> Decision {
    if !matches_version(service.version.as_deref(), required) {
        let pty = if service.state == ServiceState::Ready { PtyMode::Handoff } else { PtyMode::Clear };
        return Decision::Replace { pty };
    }
    if !service.compatible {
        return Decision::Fail(ERR_INCOMPATIBLE_PROTOCOL.into());
    }
    match service.state {
        ServiceState::Ready => Decision::Reuse,
        ServiceState::Failed => Decision::Fail(ERR_START_FAILED.into()),
        ServiceState::Waiting => Decision::Wait,
    }
}

/// Validates that `file` (`service.json`) registers the same local endpoint (`base`, `auth`)
/// and satisfies `required`, so `launch::head_start` never adopts an outdated pre-update daemon
/// while still adopting a newer or cross-channel daemon.
pub(super) fn registration_matches(
    file: &Path,
    base: &str,
    auth: Option<&str>,
    required: VersionRequirement<'_>,
) -> bool {
    let Some(info) = read_info(file) else { return false };
    if !matches_version(info.version.as_deref(), required) {
        return false;
    }
    if auth_header(info.password.as_deref()).as_deref() != auth {
        return false;
    }
    normalize_origin(&info.url).as_deref() == Some(base)
}

/// Reads and parses `service.json`.
pub(super) fn read_info(file: &Path) -> Option<Info> {
    let text = std::fs::read_to_string(file).ok()?;
    serde_json::from_str::<Info>(&text).ok()
}

fn build_probe_agent(origin: &str, timeout: Duration) -> ureq::Agent {
    net_trust::build_agent(
        net_trust::agent_config_for(origin)
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build(),
    )
}

/// Reuses one `ureq::Agent` per scheme (`http://` vs `https://`) across a `service::ensure`
/// loop while keeping plain `http://` probes free of OS certificate-store initialization.
pub(super) struct ProbeAgent {
    timeout: Duration,
    http: Option<ureq::Agent>,
    https: Option<ureq::Agent>,
}

impl ProbeAgent {
    pub(super) fn new(timeout: Duration) -> Self {
        Self { timeout, http: None, https: None }
    }

    fn for_origin(&mut self, origin: &str) -> &ureq::Agent {
        let slot = if origin.starts_with("http://") { &mut self.http } else { &mut self.https };
        slot.get_or_insert_with(|| build_probe_agent(origin, self.timeout))
    }
}

pub(super) enum ProbeOutcome {
    Service(Box<LocalService>),
    TimedOut,
    AuthRejected,
    NonOpenCodeError,
    Unavailable,
}

/// probeResult() (`packages/client/src/service-probe.ts:48-87`).
pub(super) fn probe_result(info: &Info, agent: &mut ProbeAgent) -> ProbeOutcome {
    let Some(origin) = normalize_origin(&info.url) else {
        return ProbeOutcome::Unavailable;
    };
    let endpoint = Endpoint { url: origin.clone(), password: info.password.clone() };
    let mut req = agent.for_origin(&origin).get(format!("{origin}/api/info"));
    let sent_auth = auth_header(info.password.as_deref());
    if let Some(auth) = &sent_auth {
        req = req.header("Authorization", auth);
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Timeout(_)) => return ProbeOutcome::TimedOut,
        Err(_) => return ProbeOutcome::Unavailable,
    };
    let status = resp.status().as_u16();
    if status == 404 {
        return ProbeOutcome::Service(Box::new(LocalService {
            info: info.clone(),
            endpoint,
            version: info.version.clone(),
            state: ServiceState::Ready,
            compatible: false,
        }));
    }
    if status == 401 && sent_auth.is_some() {
        return ProbeOutcome::AuthRejected;
    }
    let invalid_body = || {
        if status == 500 || status == 401 { ProbeOutcome::NonOpenCodeError } else { ProbeOutcome::Unavailable }
    };
    let Ok(bytes) = resp.body_mut().with_config().limit(256 << 10).read_to_vec() else {
        return invalid_body();
    };
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return invalid_body();
    };
    let Some(version) = body.get("version").and_then(Value::as_str).map(str::to_owned) else {
        return invalid_body();
    };
    let Some(pid) = body.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()) else {
        return invalid_body();
    };
    if pid != info.pid {
        return ProbeOutcome::Unavailable;
    }
    if let Some(expected) = &info.version
        && *expected != version
    {
        return ProbeOutcome::Unavailable;
    }
    let state = match status {
        200..=299 => ServiceState::Ready,
        500 => ServiceState::Failed,
        _ => ServiceState::Waiting,
    };
    ProbeOutcome::Service(Box::new(LocalService {
        info: info.clone(),
        endpoint,
        version: Some(version),
        state,
        compatible: true,
    }))
}
