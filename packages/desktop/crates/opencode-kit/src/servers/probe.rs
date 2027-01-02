//! The health probe: `GET /api/info` with the server's password (`checkServerHealth`,
//! `runtime/server/health.ts:97-143`), plus its plain [`HttpBase`] endpoint and [`ProbeResult`]
//! value types. Blocking, so off the app's thread only.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rune_core::time::Instant;
use serde_json::Value;

/// Maximum number of normalized server base URLs tracked for SSO/proxy interception hints.
const MAX_INTERCEPTED_TRACKED: usize = 64;

#[derive(Default)]
struct InterceptState {
    intercepted: HashSet<String>,
    /// Normalized server bases where OpenCode itself answered at least once in this process.
    /// Once reached, later interceptions happen mid-session and must not trigger an automatic
    /// reload that skips terminal/storage flushing; the UI surfaces Sign in / Reload instead.
    reached: HashSet<String>,
}

static INTERCEPTED_URLS: OnceLock<Mutex<InterceptState>> = OnceLock::new();
static INTERCEPTED_VERSION: AtomicU64 = AtomicU64::new(0);

fn normalized_base(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

/// Monotonic counter incremented whenever the tracked intercepted-URL set changes.
pub fn intercepted_version() -> u64 {
    INTERCEPTED_VERSION.load(Ordering::Relaxed)
}

/// Notifies the hosting web page (`window.opencodeAuthIntercepted(base)`) during startup (before
/// OpenCode has answered for `base`) on a newly recorded SSO/proxy redirect, HTML login wall, or
/// proxy `401`/`403` so it can perform a guarded network-navigation reload.
#[cfg(target_arch = "wasm32")]
fn notify_page_auth_intercepted(base: &str) {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(cb) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeAuthIntercepted"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return;
    };
    let _ = cb.call1(&window, &JsValue::from_str(base));
}

/// Records that `url` answered with an SSO/proxy redirect (`3xx`) or HTML login wall so UI panels
/// can offer an actionable "Sign in / Reload" recovery instead of treating it as dead/unreachable.
pub fn note_intercepted(url: &str) {
    let key = normalized_base(url);
    if key.is_empty() {
        return;
    }
    let (inserted, should_notify) = {
        let state = INTERCEPTED_URLS.get_or_init(|| Mutex::new(InterceptState::default()));
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.intercepted.len() >= MAX_INTERCEPTED_TRACKED && !guard.intercepted.contains(key) {
            guard.intercepted.clear();
        }
        let inserted = guard.intercepted.insert(key.to_owned());
        (inserted, inserted && !guard.reached.contains(key))
    };
    if inserted {
        INTERCEPTED_VERSION.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = should_notify;
    #[cfg(target_arch = "wasm32")]
    if should_notify {
        notify_page_auth_intercepted(key);
    }
}

/// Clears any recorded SSO/proxy interception hint for `url` once OpenCode itself answers and
/// marks `url` as reached so subsequent mid-session interceptions do not trigger automatic reloads.
pub fn clear_intercepted(url: &str) {
    let key = normalized_base(url);
    if key.is_empty() {
        return;
    }
    let state = INTERCEPTED_URLS.get_or_init(|| Mutex::new(InterceptState::default()));
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if guard.reached.len() < MAX_INTERCEPTED_TRACKED && !guard.reached.contains(key) {
        guard.reached.insert(key.to_owned());
    }
    if guard.intercepted.remove(key) {
        INTERCEPTED_VERSION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the last probe or call to `url` hit a redirect (`3xx`) or HTML login-wall interception.
pub fn is_intercepted(url: &str) -> bool {
    let key = normalized_base(url);
    if key.is_empty() {
        return false;
    }
    INTERCEPTED_URLS.get().is_some_and(|state| {
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .intercepted
            .contains(key)
    })
}

/// Masks userinfo in an authority, including scheme-less addresses and older double-prefixed URLs.
pub fn redact_url_userinfo(raw: &str) -> Cow<'_, str> {
    let mut rest = raw.trim_start();
    while let Some((scheme, tail)) = rest.split_once("://") {
        if !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            break;
        }
        rest = tail;
    }
    rest = rest.strip_prefix("//").unwrap_or(rest);
    let after_scheme = raw.len() - rest.len();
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
        match self.password.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => server.with_basic_auth(self.username.as_deref(), p),
            None => server,
        }
    }

    /// Identity of the endpoint a probe answered for. NUL separates the fields so a newline
    /// in a password cannot be mistaken for an explicit username.
    pub fn credentials(&self) -> String {
        let user = self.username.as_deref().map(str::trim).unwrap_or("");
        [self.url.as_str(), "\0", user, "\0", self.password.as_deref().unwrap_or("")].concat()
    }
}

/// `loopbackOrigin` (`registry.tsx:41-48`): `<scheme>://<address>:<port>` for a loopback address.
/// `localhost` and `[::1]` read as `127.0.0.1`; any other `127.0.0.0/8` address keeps its own, as
/// each can have a different server on the same port.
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
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']')?;
            if host != "::1" {
                return None;
            }
            ("127.0.0.1", after.strip_prefix(':').unwrap_or(""))
        }
        None => {
            let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
            let host = if host.eq_ignore_ascii_case("localhost") { "127.0.0.1" } else { host };
            (host, port)
        }
    };
    if !host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()) {
        return None;
    }
    let default = if scheme == "https" { "443" } else { "80" };
    let port = if port.is_empty() || port == default { default } else { port };
    Some(format!("{scheme}://{host}:{port}"))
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

    /// Streams `GET /api/info` JSON bytes directly into [`ServerInfo`] without building an
    /// intermediate `serde_json::Value` DOM.
    pub fn parse_json_bytes(bytes: &[u8]) -> Result<Option<ServerInfo>, String> {
        use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

        use crate::json::lenient::{
            KeyStr, StrictIgnored, StrictLenientBool, StrictLenientString, StrictLenientU64,
            lenient_arms, strict_drain_map, strict_drain_seq,
        };

        struct StringSeq(Vec<String>);
        impl<'de> Deserialize<'de> for StringSeq {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    lenient_arms!(StringSeq, StringSeq(Vec::new()));
                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                        strict_drain_map(map)?;
                        Ok(StringSeq(Vec::new()))
                    }
                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                        let mut out = Vec::new();
                        while let Some(item) = seq.next_element::<StrictLenientString>()? {
                            if let Some(s) = item.0 {
                                out.push(s);
                            }
                        }
                        Ok(StringSeq(out))
                    }
                }
                d.deserialize_any(V)
            }
        }

        struct PathsTmp(Option<String>);
        impl<'de> Deserialize<'de> for PathsTmp {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    lenient_arms!(PathsTmp, PathsTmp(None));
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                        strict_drain_seq(seq)?;
                        Ok(PathsTmp(None))
                    }
                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                        let mut tmp = None;
                        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                            if &*k == "tmp" {
                                tmp = map.next_value::<StrictLenientString>()?.0;
                            } else {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                        Ok(PathsTmp(tmp))
                    }
                }
                d.deserialize_any(V)
            }
        }

        struct Capabilities(bool);
        impl<'de> Deserialize<'de> for Capabilities {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    lenient_arms!(Capabilities, Capabilities(false));
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                        strict_drain_seq(seq)?;
                        Ok(Capabilities(false))
                    }
                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                        let mut persistent_pty = false;
                        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                            if &*k == "persistentPty" {
                                persistent_pty =
                                    map.next_value::<StrictLenientBool>()?.0.unwrap_or(false);
                            } else {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                        Ok(Capabilities(persistent_pty))
                    }
                }
                d.deserialize_any(V)
            }
        }

        struct WireServerInfo(Option<ServerInfo>);
        impl<'de> Deserialize<'de> for WireServerInfo {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    lenient_arms!(WireServerInfo, WireServerInfo(None));
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                        strict_drain_seq(seq)?;
                        Ok(WireServerInfo(None))
                    }
                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                        let mut version = None;
                        let mut pid = None;
                        let mut hostname = None;
                        let mut urls = Vec::new();
                        let mut tmp = None;
                        let mut persistent_pty = false;
                        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                            match &*k {
                                "version" => version = map.next_value::<StrictLenientString>()?.0,
                                "pid" => pid = map.next_value::<StrictLenientU64>()?.0,
                                "hostname" => hostname = map.next_value::<StrictLenientString>()?.0,
                                "urls" => urls = map.next_value::<StringSeq>()?.0,
                                "paths" => tmp = map.next_value::<PathsTmp>()?.0,
                                "capabilities" => persistent_pty = map.next_value::<Capabilities>()?.0,
                                _ => {
                                    map.next_value::<StrictIgnored>()?;
                                }
                            }
                        }
                        let Some(version) = version else {
                            return Ok(WireServerInfo(None));
                        };
                        Ok(WireServerInfo(Some(ServerInfo {
                            version,
                            pid,
                            hostname,
                            urls,
                            tmp,
                            persistent_pty,
                        })))
                    }
                }
                d.deserialize_any(V)
            }
        }

        crate::json::from_slice::<WireServerInfo>(bytes)
            .map(|r| r.0)
            .map_err(|e| e.to_string())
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
    /// A proxy or SSO login wall redirected or returned an HTML sign-in page instead of OpenCode.
    Intercepted(Box<str>),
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
    pub fn intercepted(msg: impl Into<Box<str>>) -> Self {
        Self::Intercepted(msg.into())
    }

    #[cold]
    #[inline(never)]
    pub fn body(msg: impl Into<Box<str>>) -> Self {
        Self::Body(msg.into())
    }
}

impl From<crate::wire_error::WireError> for RequestError {
    fn from(e: crate::wire_error::WireError) -> Self {
        use crate::wire_error::WireKind;
        match e.kind {
            WireKind::TimedOut => RequestError::Timeout,
            WireKind::Status { status, .. } => RequestError::Status(status),
            WireKind::Unreachable(_)
            | WireKind::Dropped(_)
            | WireKind::Tls(_)
            | WireKind::Other(_) => RequestError::transport(e.to_string()),
            WireKind::Redirected { .. } => RequestError::intercepted(e.to_string()),
            WireKind::NotOpenCode { status, ref what }
                if (200..300).contains(&status) && what.contains("text/html") =>
            {
                RequestError::intercepted(e.to_string())
            }
            WireKind::NotOpenCode { .. }
            | WireKind::TooLarge { .. }
            | WireKind::PartialOutput { .. }
            | WireKind::Shape(_) => RequestError::body(e.to_string()),
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<RequestError>() == 24);

/// `checkServerHealth`: healthy with the version and hostname it reports, unauthorized on
/// `401`/`403` or an SSO/proxy redirect / HTML login wall (recorded via [`note_intercepted`]),
/// unreachable otherwise. Only a transport failure tries again, within [`PROBE_TIMEOUT`].
pub async fn probe(http: &HttpBase) -> ProbeResult {
    probe_with(http, PROBE_TIMEOUT, PROBE_RETRIES, PROBE_RETRY_DELAY).await
}

enum ProbeStep {
    Done(ProbeResult),
    Retry(Duration),
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn classify_probe_attempt(
    url: &str,
    res: Result<Option<ServerInfo>, RequestError>,
    count: &mut u32,
    retries: u32,
    delay: Duration,
    deadline: Instant,
) -> ProbeStep {
    match res {
        Ok(Some(info)) => {
            clear_intercepted(url);
            ProbeStep::Done(ProbeResult::Healthy { version: Some(info.version), hostname: info.hostname })
        }
        Ok(None) => ProbeStep::Done(ProbeResult::Unreachable),
        Err(RequestError::Intercepted(_)) => {
            note_intercepted(url);
            ProbeStep::Done(ProbeResult::Unauthorized)
        }
        Err(RequestError::Status(401 | 403)) => {
            clear_intercepted(url);
            ProbeStep::Done(ProbeResult::Unauthorized)
        }
        Err(RequestError::Transport(_)) if *count < retries => {
            *count += 1;
            let wait = delay * *count;
            if Instant::now() + wait >= deadline {
                ProbeStep::Done(ProbeResult::Unreachable)
            } else {
                ProbeStep::Retry(wait)
            }
        }
        Err(_) => ProbeStep::Done(ProbeResult::Unreachable),
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_info(res: Result<Option<ServerInfo>, RequestError>) -> Result<ServerInfo, RequestError> {
    res?.ok_or_else(|| RequestError::body("no version"))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn probe_server(http: &HttpBase) -> crate::client::Server {
    http.apply_auth(crate::client::Server::anonymous(http.url.trim_end_matches('/')))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_fetch_info(
    res: Result<Option<ServerInfo>, crate::wire_error::WireError>,
) -> Result<Option<ServerInfo>, RequestError> {
    res.map_err(RequestError::from)
}

pub async fn probe_with(http: &HttpBase, timeout: Duration, retries: u32, delay: Duration) -> ProbeResult {
    let deadline = Instant::now() + timeout;
    let mut count = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return ProbeResult::Unreachable;
        }
        let res = fetch_info(http, left).await;
        match classify_probe_attempt(&http.url, res, &mut count, retries, delay, deadline) {
            ProbeStep::Done(result) => return result,
            ProbeStep::Retry(wait) => crate::async_task::sleep_async(wait).await,
        }
    }
}

/// `/api/info` itself, for a caller that wants more than health.
pub async fn info(http: &HttpBase, timeout: Duration) -> Result<ServerInfo, RequestError> {
    finish_info(fetch_info(http, timeout).await)
}

/// Probes any [`crate::client::Server`] (HTTP or direct `blood-p2p`) with `GET /api/info`.
pub async fn probe_server_conn(
    server: &crate::client::Server,
    timeout: Duration,
    retries: u32,
    delay: Duration,
) -> ProbeResult {
    let deadline = Instant::now() + timeout;
    let mut count = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return ProbeResult::Unreachable;
        }
        let res = finish_fetch_info(
            server.get_json_within_with("/api/info", left, ServerInfo::parse_json_bytes).await,
        );
        match classify_probe_attempt(&server.base, res, &mut count, retries, delay, deadline) {
            ProbeStep::Done(result) => return result,
            ProbeStep::Retry(wait) => crate::async_task::sleep_async(wait).await,
        }
    }
}

/// Fetches `GET /api/info` from any [`crate::client::Server`] (HTTP or direct `blood-p2p`).
pub async fn info_server(
    server: &crate::client::Server,
    timeout: Duration,
) -> Result<ServerInfo, RequestError> {
    finish_info(finish_fetch_info(
        server.get_json_within_with("/api/info", timeout, ServerInfo::parse_json_bytes).await,
    ))
}

/// `GET <url>/api/info` with Basic auth when the endpoint has a password, streamed directly into
/// [`ServerInfo`] without building a `serde_json::Value` DOM.
async fn fetch_info(http: &HttpBase, timeout: Duration) -> Result<Option<ServerInfo>, RequestError> {
    let server = probe_server(http);
    let res = server
        .get_json_within_with("/api/info", timeout, ServerInfo::parse_json_bytes)
        .await;
    drop(server);
    finish_fetch_info(res)
}
