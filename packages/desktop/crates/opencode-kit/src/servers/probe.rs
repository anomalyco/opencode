//! The health probe: `GET /api/info` with the server's password (`checkServerHealth`,
//! `runtime/server/health.ts:97-143`), plus its plain [`HttpBase`] endpoint and [`ProbeResult`]
//! value types. Blocking, so off the app's thread only.

use std::borrow::Cow;
use std::time::Duration;

use rune_core::time::Instant;
use serde_json::Value;

/// Masks any `userinfo@` in a `scheme://userinfo@host...` URL as `scheme://[REDACTED]@host...`,
/// returning the input borrowed unchanged when no scheme or authority userinfo is present.
pub fn redact_url_userinfo(raw: &str) -> Cow<'_, str> {
    let Some(scheme_end) = raw.find("://") else {
        return Cow::Borrowed(raw);
    };
    let after_scheme = scheme_end + 3;
    let rest = &raw[after_scheme..];
    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let Some(at) = rest[..authority_end].rfind('@') else {
        return Cow::Borrowed(raw);
    };
    let mut out = String::with_capacity(after_scheme + "[REDACTED]".len() + (rest.len() - at));
    out.push_str(&raw[..after_scheme]);
    out.push_str("[REDACTED]");
    out.push_str(&rest[at..]);
    Cow::Owned(out)
}

/// An endpoint and its optional HTTP Basic credentials (`ServerConnection.HttpBase`, `persistence.ts:6-9`).
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct HttpBase {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl std::fmt::Debug for HttpBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpBase")
            .field("url", &redact_url_userinfo(&self.url))
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl HttpBase {
    pub fn new(url: impl Into<String>) -> HttpBase {
        HttpBase { url: url.into(), username: None, password: None }
    }

    pub fn with_username(mut self, username: impl Into<String>) -> HttpBase {
        let u = username.into();
        let trimmed = u.trim();
        self.username = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self
    }

    pub fn with_password(mut self, password: impl Into<String>) -> HttpBase {
        self.password = Some(password.into());
        self
    }

    /// Applies this endpoint's HTTP Basic credentials to `server` when a password is present,
    /// using `username` (defaulting to `"opencode"` when absent or empty).
    pub fn apply_auth(&self, server: crate::client::Server) -> crate::client::Server {
        match self.password.as_deref().filter(|p| !p.trim().is_empty()) {
            Some(p) => server.with_basic_auth(self.username.as_deref(), p),
            None => server,
        }
    }

    /// `endpointCredentials` (`runtime/server/machine.ts:92-94`): `<url>\n<password>` (or
    /// `<url>\n<username>\n<password>` when a non-empty username is set), what a probe answered
    /// for and what a controller is bound to.
    pub fn credentials(&self) -> String {
        match self.username.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => [self.url.as_str(), "\n", u, "\n", self.password.as_deref().unwrap_or("")].concat(),
            None => [self.url.as_str(), "\n", self.password.as_deref().unwrap_or("")].concat(),
        }
    }
}

/// `loopbackOrigin` (`registry.tsx:41-48`): `<scheme>//127.0.0.1:<port>` for a loopback address.
pub fn loopback_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    // ASCII case-insensitive compares on borrowed slices: no lowercased scheme or host copies.
    let scheme = if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else if scheme.eq_ignore_ascii_case("http") {
        "http"
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let loopback = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']')?;
            host.eq_ignore_ascii_case("::1").then(|| after.strip_prefix(':').unwrap_or(""))
        }
        None => {
            let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
            (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host.eq_ignore_ascii_case("[::1]")).then_some(port)
        }
    };
    let port = loopback?;
    let default = if scheme == "https" { "443" } else { "80" };
    let port = if port.is_empty() || port == default { default } else { port };
    Some(format!("{scheme}://127.0.0.1:{port}"))
}

/// The answer of one `/api/info` probe (`ServerProbeResult`, `health-machine.ts:7-11`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProbeResult {
    Healthy { version: Option<String>, hostname: Option<String> },
    Unauthorized,
    Unreachable,
}

/// `defaultTimeoutMs` (`health.ts:26`): the whole probe, retries included.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// `defaultRetryCount` and `defaultRetryDelayMs` (`health.ts:28-30`): a transport failure tries
/// again after 100 ms, then 200 ms.
pub const PROBE_RETRIES: u32 = 2;
pub const PROBE_RETRY_DELAY: Duration = Duration::from_millis(100);

/// `ServerInfo` (`/api/info`'s answer).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerInfo {
    pub version: String,
    pub pid: Option<u64>,
    pub hostname: Option<String>,
    pub urls: Vec<String>,
    pub tmp: Option<String>,
    pub persistent_pty: bool,
}

impl ServerInfo {
    pub fn from_json(v: &Value) -> Option<ServerInfo> {
        let text = |v: &Value| v.as_str().map(str::to_owned);
        Some(ServerInfo {
            version: text(&v["version"])?,
            pid: v["pid"].as_u64(),
            hostname: text(&v["hostname"]),
            urls: v["urls"].as_array().into_iter().flatten().filter_map(text).collect(),
            tmp: text(&v["paths"]["tmp"]),
            persistent_pty: v["capabilities"]["persistentPty"].as_bool().unwrap_or(false),
        })
    }
}

/// Why a request didn't answer with JSON (`24 B` on 64-bit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// The connection failed: retryable (`ClientError` reason `Transport`).
    Transport(Box<str>),
    /// The time ran out.
    Timeout,
    /// The server answered with this status.
    Status(u16),
    /// The server answered something that isn't the JSON asked for.
    Body(Box<str>),
}

impl RequestError {
    #[cold]
    #[inline(never)]
    pub fn transport(msg: impl Into<Box<str>>) -> Self {
        Self::Transport(msg.into())
    }

    #[cold]
    #[inline(never)]
    pub fn body(msg: impl Into<Box<str>>) -> Self {
        Self::Body(msg.into())
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<RequestError>() == 24);

/// `checkServerHealth`: healthy with the version and hostname it reports, unauthorized on 401,
/// unreachable otherwise. Only a transport failure tries again, within [`PROBE_TIMEOUT`].
pub fn probe(http: &HttpBase) -> ProbeResult {
    probe_with(http, PROBE_TIMEOUT, PROBE_RETRIES, PROBE_RETRY_DELAY)
}

pub fn probe_with(http: &HttpBase, timeout: Duration, retries: u32, delay: Duration) -> ProbeResult {
    let deadline = Instant::now() + timeout;
    let mut count = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return ProbeResult::Unreachable;
        }
        match get_json(http, "/api/info", left).map(|v| ServerInfo::from_json(&v)) {
            Ok(Some(info)) => return ProbeResult::Healthy { version: Some(info.version), hostname: info.hostname },
            Ok(None) => return ProbeResult::Unreachable,
            Err(RequestError::Status(401)) => return ProbeResult::Unauthorized,
            Err(RequestError::Transport(_)) if count < retries => {
                count += 1;
                let wait = delay * count;
                if Instant::now() + wait >= deadline {
                    return ProbeResult::Unreachable;
                }
                rune_core::task::sleep(wait);
            }
            Err(_) => return ProbeResult::Unreachable,
        }
    }
}

/// `/api/info` itself, for a caller that wants more than health.
pub fn info(http: &HttpBase, timeout: Duration) -> Result<ServerInfo, RequestError> {
    let v = get_json(http, "/api/info", timeout)?;
    ServerInfo::from_json(&v).ok_or_else(|| RequestError::body("no version"))
}

/// `GET <url><path>` with Basic auth when the endpoint has a password, parsed as JSON.
/// A redirect or an answer that isn't OpenCode's (a captive portal's page) is `Body`: whatever
/// answered, it wasn't this server.
pub(super) fn get_json(http: &HttpBase, path: &str, timeout: Duration) -> Result<Value, RequestError> {
    use crate::wire_error::WireKind;
    let base = http.url.trim_end_matches('/');
    let server = http.apply_auth(crate::client::Server::anonymous(base));
    server.get_json(path, None, timeout).map(|(v, _)| v).map_err(|e| match e.kind {
        WireKind::TimedOut => RequestError::Timeout,
        WireKind::Status { status, .. } => RequestError::Status(status),
        WireKind::Unreachable(_) | WireKind::Dropped(_) | WireKind::Tls(_) | WireKind::Other(_) => RequestError::transport(e.to_string()),
        WireKind::Redirected { .. } | WireKind::NotOpenCode { .. } | WireKind::TooLarge { .. } | WireKind::PartialOutput { .. } | WireKind::Shape(_) => RequestError::body(e.to_string()),
    })
}
