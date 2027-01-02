//! Why a call to a server didn't give what it asked for, as the client saw it: no connection, no
//! answer in time, OpenCode's own refusal (with the explanation it sent), or an answer that
//! didn't come from OpenCode at all (a captive portal's sign-in page, a proxy's error page).

use std::fmt;
use std::time::Duration;

/// Maximum `Retry-After` delay honoured by client backoff (`5 min`) so a bogus or distant header
/// cannot wedge reconnects indefinitely.
pub const MAX_RETRY_AFTER_SECS: u64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError {
    pub method: &'static str,
    /// The path asked for, query included.
    pub path: String,
    pub kind: WireKind,
    session_not_found: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireKind {
    /// No connection was made: nothing listening, the host unknown, the network unreachable. The
    /// request never left.
    Unreachable(String),
    /// No answer within the call's time limit; the request may have arrived.
    TimedOut,
    /// The connection broke after the request went (reset, closed early); it may have arrived.
    Dropped(String),
    /// The secure connection couldn't be set up (an untrusted certificate, say).
    Tls(String),
    /// A redirect. OpenCode's API never redirects, so something on the network answered: a
    /// captive portal's sign-in page, a proxy, a wrong address.
    Redirected { status: u16, location: Option<String> },
    /// An answer that isn't OpenCode's: a web page, another type, a body that doesn't parse.
    NotOpenCode { status: u16, what: String },
    /// OpenCode answered with an error status; `message` is its own explanation when it sent one,
    /// `tag` its error's name (`SessionNotFoundError`).
    Status { status: u16, tag: Option<String>, message: Option<String> },
    /// OpenCode's answer, without what the call needed from it.
    Shape(String),
    /// The response exceeded its inline budget. Length is the declared transfer length when
    /// the headers alone established the refusal, not the size of a tool string inside JSON.
    TooLarge { limit: u64, length: Option<u64> },
    /// Decoded prefix of one tool's interrupted text item. Never the full output or its size.
    PartialOutput { head: std::sync::Arc<str>, at_least: u64 },
    /// Anything else the transport reported.
    Other(String),
}

/// The words an error's text carries when the answer wasn't OpenCode's, so a reading of the text
/// never takes it for OpenCode's refusal.
pub const NOT_OPENCODE: &str = "not OpenCode's answer";

impl WireError {
    #[cold]
    #[inline(never)]
    pub fn new(method: &'static str, path: &str, kind: WireKind) -> WireError {
        WireError { method, path: path.to_owned(), kind, session_not_found: false }
    }

    pub(crate) fn set_session_not_found(&mut self, value: bool) {
        self.session_not_found = value;
    }

    /// The HTTP status OpenCode answered with, when it refused.
    pub fn status(&self) -> Option<u16> {
        match self.kind {
            WireKind::Status { status, .. } => Some(status),
            _ => None,
        }
    }

    /// Whether OpenCode answered HTTP `404` with its `SessionNotFoundError` JSON object
    /// (`packages/protocol/src/errors.ts`: `_tag`, `sessionID`, `message`) under a JSON
    /// `Content-Type`, rather than a proxy/captive-portal HTML, text, empty, or generic JSON 404.
    pub fn is_session_not_found(&self) -> bool {
        self.session_not_found && matches!(self.kind, WireKind::Status { status: 404, .. })
    }

    /// The server's own explanation, when it sent one.
    pub fn message(&self) -> Option<&str> {
        match &self.kind {
            WireKind::Status { message: Some(m), .. } if !m.trim().is_empty() => Some(m.trim()),
            _ => None,
        }
    }

    /// Structured `SkillLoadError` returned when preparing a prompt or loading a skill fails
    /// (`packages/protocol/src/groups/session.ts`, `opencode#66207`).
    pub fn is_skill_load_error(&self) -> bool {
        matches!(&self.kind, WireKind::Status { tag: Some(t), .. } if t == "SkillLoadError")
    }

    /// Structured `InvalidCursorError` (HTTP 400) returned when a pagination cursor is stale or
    /// malformed (e.g. after a session revert or compaction removed its anchor).
    pub fn is_invalid_cursor_error(&self) -> bool {
        match &self.kind {
            WireKind::Status { status: 400, tag: Some(t), .. } if t == "InvalidCursorError" => true,
            WireKind::Status { status: 400, message: Some(m), .. } => {
                contains_ignore_ascii_case(m, b"invalid cursor")
            }
            _ => false,
        }
    }

    /// Whether a `2xx` HTML response (captive portal / SSO login wall) answered in place of
    /// OpenCode's JSON/bytes. Restricted to `200..300` so `502`/`503`/`504` gateway HTML error
    /// pages are never misclassified as auth walls.
    pub fn is_html_login_wall(&self) -> bool {
        matches!(
            &self.kind,
            WireKind::NotOpenCode { status, what }
                if (200..300).contains(status) && contains_ignore_ascii_case(what, b"text/html")
        )
    }

    /// Whether the error indicates expired/rejected credentials (`401`/`403`), an SSO/proxy
    /// redirect (`3xx`), or a `2xx` HTML login wall answering in OpenCode's place.
    pub fn is_auth_or_redirect(&self) -> bool {
        matches!(self.kind, WireKind::Status { status: 401 | 403, .. } | WireKind::Redirected { .. })
            || self.is_html_login_wall()
    }

    /// Whether the call certainly never reached OpenCode: no connection was made, a redirect
    /// or `2xx` HTML login wall intercepted the request under `max_redirects(0)` (e.g. expired
    /// Cloudflare Access / SSO), or OpenCode refused it (a 4xx or a pre-admission
    /// `SkillLoadError`). A timeout, a dropped connection or any other 5xx may have arrived.
    pub fn failed_for_sure(&self) -> bool {
        matches!(self.kind, WireKind::Unreachable(_) | WireKind::Redirected { .. })
            || self.is_html_login_wall()
            || self.status().is_some_and(|s| (400..500).contains(&s))
            || self.is_skill_load_error()
    }

    /// Whether the same call is worth asking again: the server may be rate-limiting (`429`), busy,
    /// or briefly gone. Other 4xx responses, a structured `SkillLoadError` (HTTP 502), or an
    /// answer that isn't OpenCode's won't change on a retry.
    pub fn transient(&self) -> bool {
        matches!(self.kind, WireKind::Unreachable(_) | WireKind::TimedOut | WireKind::Dropped(_))
            || matches!(&self.kind, WireKind::Status { status: 429 | 502..=504, tag, .. } if tag.as_deref() != Some("SkillLoadError"))
    }
}

/// Parses an RFC 9110 `Retry-After` header value (delta-seconds or IMF-fixdate HTTP-date),
/// clamped to [`MAX_RETRY_AFTER_SECS`].
pub fn parse_retry_after(raw: &str) -> Option<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)));
    }
    parse_retry_after_date(trimmed)
}

#[cfg(target_arch = "wasm32")]
fn parse_retry_after_date(trimmed: &str) -> Option<Duration> {
    let target_ms = js_sys::Date::parse(trimmed);
    if !target_ms.is_finite() {
        return None;
    }
    let delta_ms = (target_ms - js_sys::Date::now()).max(0.0);
    let max_ms = (MAX_RETRY_AFTER_SECS * 1_000) as f64;
    Some(Duration::from_millis(delta_ms.min(max_ms) as u64))
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_retry_after_date(trimmed: &str) -> Option<Duration> {
    let target_secs = parse_imf_fixdate(trimmed)?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let delta = (target_secs - now_secs).max(0) as u64;
    Some(Duration::from_secs(delta.min(MAX_RETRY_AFTER_SECS)))
}

/// Parses RFC 9110 IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`) into Unix epoch seconds.
#[cfg(not(target_arch = "wasm32"))]
fn parse_imf_fixdate(s: &str) -> Option<i64> {
    let rest = s.split_once(',').map_or(s, |(_, r)| r).trim();
    let mut parts = rest.split_ascii_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month_str = parts.next()?;
    let year: i64 = parts.next()?.parse().ok()?;
    let time_str = parts.next()?;
    let tz = parts.next()?;
    if !tz.eq_ignore_ascii_case("GMT") && !tz.eq_ignore_ascii_case("UTC") {
        return None;
    }
    let month: i64 = match month_str {
        "Jan" => 1, "Feb" => 2, "Mar" => 3, "Apr" => 4, "May" => 5, "Jun" => 6,
        "Jul" => 7, "Aug" => 8, "Sep" => 9, "Oct" => 10, "Nov" => 11, "Dec" => 12,
        _ => return None,
    };
    let mut t = time_str.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let min: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.parse().ok()?;
    if t.next().is_some()
        || !(1..=31).contains(&day)
        || !(1970..=9999).contains(&year)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse (`days_from_civil`), UTC.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.method.is_empty() {
            return write!(f, "{}", self.kind);
        }
        write!(f, "{} {}: {}", self.method, self.path, self.kind)
    }
}

/// A failure of a chain of calls that isn't one call's (a rewrite stopped, a step that never ran):
/// `Other`, with no call of its own.
impl From<&str> for WireError {
    fn from(what: &str) -> WireError {
        WireError::new("", "", WireKind::Other(what.to_owned()))
    }
}

impl From<String> for WireError {
    fn from(what: String) -> WireError {
        WireError::new("", "", WireKind::Other(what))
    }
}

impl fmt::Display for WireKind {
    // The text keeps ureq's `http status: <n>` at the end of a refusal and `connection failed` for
    // no connection, which readers of error text (`plain_error`) still look for.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireKind::Unreachable(e) => write!(f, "connection failed: {e}"),
            WireKind::TimedOut => write!(f, "timeout"),
            WireKind::TooLarge { limit, length } => write!(f, "body length {length:?} exceeds {limit} bytes"),
            WireKind::PartialOutput { at_least, .. } => write!(f, "partial tool output, at least {at_least} bytes"),
            WireKind::Dropped(e) => write!(f, "connection dropped: {e}"),
            WireKind::Tls(e) => write!(f, "tls: {e}"),
            WireKind::Redirected { status, location } => {
                let to = location.as_deref().map_or("another page", |l| l.split('?').next().unwrap_or(l));
                write!(f, "{NOT_OPENCODE}: a redirect ({status}) to {to}")
            }
            WireKind::NotOpenCode { status, what } => write!(f, "{NOT_OPENCODE}: {what}, status {status}"),
            WireKind::Status { status, message, .. } => match message {
                Some(m) => write!(f, "{m}: http status: {status}"),
                None => write!(f, "http status: {status}"),
            },
            WireKind::Shape(e) | WireKind::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WireError {}

impl WireError {
    /// The error back from its text ([`Display`](fmt::Display)): the app's channels carry a
    /// failed call as text (`Incoming::Status`, `SendFailed`), so the UI reads it back into what
    /// it was to say it in words. `None` for text no call wrote.
    pub fn parse(text: &str) -> Option<WireError> {
        let (call, rest) = text.split_once(": ")?;
        let (method, path) = call.split_once(' ')?;
        let method = ["GET", "POST", "PATCH", "PUT", "DELETE"].into_iter().find(|m| *m == method)?;
        let kind = if let Some(e) = rest.strip_prefix("connection failed: ") {
            WireKind::Unreachable(e.to_owned())
        } else if rest == "timeout" {
            WireKind::TimedOut
        } else if let Some(e) = rest.strip_prefix("connection dropped: ") {
            WireKind::Dropped(e.to_owned())
        } else if let Some(e) = rest.strip_prefix("tls: ") {
            WireKind::Tls(e.to_owned())
        } else if let Some(what) = rest.strip_prefix(NOT_OPENCODE).and_then(|r| r.strip_prefix(": ")) {
            match what.strip_prefix("a redirect (") {
                Some(r) => {
                    let (status, to) = r.split_once(") to ").unwrap_or((r, ""));
                    WireKind::Redirected { status: status.parse().unwrap_or(302), location: (!to.is_empty() && to != "another page").then(|| to.to_owned()) }
                }
                None => {
                    let (what, status) = what.rsplit_once(", status ").unwrap_or((what, "200"));
                    WireKind::NotOpenCode { status: status.parse().unwrap_or(200), what: what.to_owned() }
                }
            }
        } else if let Some((message, status)) = rest.rsplit_once("http status: ") {
            let message = message.trim_end_matches(": ").trim();
            WireKind::Status { status: status.trim().parse().ok()?, tag: None, message: (!message.is_empty()).then(|| message.to_owned()) }
        } else {
            WireKind::Other(rest.to_owned())
        };
        Some(WireError::new(method, path, kind))
    }
}

impl From<WireError> for String {
    fn from(e: WireError) -> String {
        e.to_string()
    }
}

/// A transport failure in our words.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
pub(crate) fn transport(e: ureq::Error) -> WireKind {
    use std::io::ErrorKind;
    match e {
        ureq::Error::Timeout(_) => WireKind::TimedOut,
        ureq::Error::BodyExceedsLimit(limit) => WireKind::TooLarge { limit, length: None },
        ureq::Error::HostNotFound => WireKind::Unreachable("host not found".into()),
        ureq::Error::ConnectionFailed => WireKind::Unreachable("no connection".into()),
        ureq::Error::Io(io) => {
            if opencode_p2p::P2pAuthRejected::is_io(&io) {
                return WireKind::Status { status: 401, tag: None, message: Some(io.to_string()) };
            }
            match io.kind() {
                ErrorKind::ConnectionRefused | ErrorKind::AddrNotAvailable | ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable | ErrorKind::NetworkDown => {
                    WireKind::Unreachable(io.to_string())
                }
                ErrorKind::TimedOut | ErrorKind::WouldBlock => WireKind::TimedOut,
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe => WireKind::Dropped(io.to_string()),
                _ => WireKind::Other(io.to_string()),
            }
        }
        ureq::Error::Tls(e) => WireKind::Tls(e.to_owned()),
        // rustls's errors exist only in builds with that feature; their words say what they are.
        e => {
            let msg = e.to_string();
            if contains_ignore_ascii_case(&msg, b"certificate") {
                WireKind::Tls(msg)
            } else {
                WireKind::Other(msg)
            }
        }
    }
}

/// A read of a body already coming that failed: the connection broke or went silent past the
/// read's limit.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_failure(e: std::io::Error) -> WireKind {
    use std::io::ErrorKind;
    if opencode_p2p::P2pAuthRejected::is_io(&e) {
        return WireKind::Status { status: 401, tag: None, message: Some(e.to_string()) };
    }
    match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => WireKind::TimedOut,
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe => WireKind::Dropped(e.to_string()),
        _ => {
            let text = e.to_string();
            // ureq hands its own errors (its read timeout) through as the io error's source.
            match e.into_inner().and_then(|b| b.downcast::<ureq::Error>().ok()) {
                Some(u) => transport(*u),
                None => WireKind::Dropped(text),
            }
        }
    }
}

/// A browser says only that it couldn't make the request (no server, or CORS refused).
#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
pub(crate) fn transport(e: ureq::Error) -> WireKind {
    match e {
        ureq::Error::Timeout(_) => WireKind::TimedOut,
        ureq::Error::BodyExceedsLimit(limit) => WireKind::TooLarge { limit, length: None },
        ureq::Error::StatusCode(status) => WireKind::Status { status, tag: None, message: None },
        ureq::Error::Io(e) if e.contains("connection failed") => WireKind::Unreachable(e),
        ureq::Error::Io(e) => WireKind::Other(e),
    }
}

fn is_session_not_found_json(v: &serde_json::Value) -> bool {
    let Some(obj) = v.as_object() else { return false };
    obj.get("_tag").and_then(serde_json::Value::as_str) == Some("SessionNotFoundError")
        && obj.get("sessionID").and_then(serde_json::Value::as_str).is_some_and(|s| !s.is_empty())
        && obj.get("message").and_then(serde_json::Value::as_str).is_some_and(|m| !m.is_empty())
}

/// OpenCode's explanation in an error's body: `{_tag, message}` (its errors), or the shapes older
/// servers and proxies in front of them use (`{error: {message}}`, `{data: {message}}`,
/// `{message}`); a short plain-text body as it is. Also reports whether a JSON object body matches
/// OpenCode's `SessionNotFoundError` schema (`_tag`, `sessionID`, `message`).
#[cold]
#[inline(never)]
pub(crate) fn explanation(content_type: &str, body: &[u8]) -> (Option<String>, Option<String>, bool) {
    let text = String::from_utf8_lossy(&body[..body.len().min(64 << 10)]);
    if is_json(content_type) {
        let Ok(v) = crate::json::from_str::<serde_json::Value>(&text) else { return (None, None, false) };
        let session_not_found = is_session_not_found_json(&v);
        let tag = v["_tag"].as_str().or_else(|| v["name"].as_str()).or_else(|| v["error"]["code"].as_str()).map(str::to_owned);
        let mut message = [&v["message"], &v["error"]["message"], &v["data"]["message"], &v["error"]]
            .into_iter()
            .find_map(|m| m.as_str().map(str::trim).filter(|m| !m.is_empty()))
            .map(|m| m.lines().next().unwrap_or(m).to_owned());
        // Include the failing skill identifier for structured SkillLoadError responses (opencode#66207).
        if tag.as_deref() == Some("SkillLoadError")
            && let Some(skill) = v["skill"].as_str().map(str::trim).filter(|s| !s.is_empty())
        {
            message = Some(match message {
                Some(m) if m.contains(skill) => m,
                Some(m) => format!("Skill \"{skill}\": {m}"),
                None => format!("Failed to load skill \"{skill}\""),
            });
        }
        return (tag, message, session_not_found);
    }
    let plain = content_type.split(';').next().is_some_and(|t| t.trim().eq_ignore_ascii_case("text/plain"));
    let line = text.trim();
    (None, (plain && !line.is_empty() && line.len() <= 300 && !line.contains('\n')).then(|| line.to_owned()), false)
}

pub(crate) fn is_json(content_type: &str) -> bool {
    let t = content_type.split(';').next().unwrap_or("").trim();
    t.eq_ignore_ascii_case("application/json") || ends_with_ignore_ascii_case(t, b"+json")
}

fn contains_ignore_ascii_case(hay: &str, needle: &[u8]) -> bool {
    hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn ends_with_ignore_ascii_case(hay: &str, suffix: &[u8]) -> bool {
    hay.len() >= suffix.len()
        && hay.as_bytes()[hay.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}
