//! Pure server address and pairing-link parsers (Desktop's `servers/connect/pairing.ts`,
//! `normalizeServerUrl`): what the Add server / Edit server form accepts, without network I/O.

use serde_json::Value;

/// `normalizeServerUrl`: trimmed, `http://` when it names no scheme, no trailing slashes.
pub use opencode_kit::servers::key::normalize_server_url as normalize;

/// The parts of an `http(s)` URL this form looks at, borrowed from the input.
struct Parsed<'a> {
    scheme: &'static str,
    /// `host[:port]`, as written.
    authority: &'a str,
    host: &'a str,
    port: Option<u16>,
    path: &'a str,
    query: bool,
}

fn authority_host(authority: &str) -> &str {
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, rest)| rest);
    if host_port.starts_with('[') {
        host_port.find(']').map_or(host_port, |i| &host_port[..=i])
    } else {
        host_port.split_once(':').map_or(host_port, |(host, _)| host)
    }
}

/// Matches `http` 1.5.0 `MAX_LEN` (`u16::MAX` is reserved for an absent query).
const MAX_URI_LEN: usize = (u16::MAX - 1) as usize;

/// Scans the non-empty authority prefix after `://` using `http` 1.5.0's `URI_CHARS` and
/// bracket, colon, `@`, and `%` rules (caller already rejected `#` and whitespace).
fn parse_authority(bytes: &[u8]) -> Option<usize> {
    let mut colons = 0u8;
    let mut open = false;
    let mut close = false;
    let mut percent = false;
    let mut end = bytes.len();
    let mut at = bytes.len();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'/' | b'?' => { end = i; break; }
            b'%' => percent = true,
            b':' if colons >= 8 => return None,
            b':' => colons += 1,
            b'[' if percent || open => return None,
            b'[' => open = true,
            b']' if !open || close => return None,
            b']' => { close = true; colons = 0; percent = false; }
            b'@' => { at = i; colons = 0; percent = false; }
            _ if !b.is_ascii_graphic() || matches!(b, b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}') => return None,
            _ => {}
        }
    }
    (end > 0 && open == close && colons <= 1 && at != end - 1 && !percent).then_some(end)
}

/// Parses a trailing `:port` (ASCII digits only; RFC 3986 rejects a leading `+`).
fn authority_port(authority: &str) -> Option<u16> {
    let (_, port) = authority.rsplit_once(':')?;
    if port.is_empty() || !port.as_bytes().iter().all(u8::is_ascii_digit) {
        return None;
    }
    port.parse().ok()
}

fn parse(value: &str) -> Option<Parsed<'_>> {
    if value.len() > MAX_URI_LEN || value.contains('#') || value.chars().any(char::is_whitespace) {
        return None;
    }
    let (raw_scheme, rest) = value.split_once("://")?;
    let scheme = if raw_scheme.eq_ignore_ascii_case("http") {
        "http"
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        return None;
    };
    let (authority, path_and_query) = rest.split_at_checked(parse_authority(rest.as_bytes())?)?;
    let (raw_path, query) = path_and_query.split_once('?').map_or((path_and_query, None), |(p, q)| (p, Some(q)));
    // Matches `http` 1.5.0 `PATH_MAP` / `QUERY_MAP` (valid UTF-8 plus ASCII graphic minus disallowed bytes).
    if raw_path.bytes().any(|b| b.is_ascii() && (!b.is_ascii_graphic() || matches!(b, b'<' | b'>' | b'`')))
        || query.is_some_and(|q| q.bytes().any(|b| b.is_ascii() && (!b.is_ascii_graphic() || matches!(b, b'"' | b'<' | b'>'))))
    {
        return None;
    }
    let path = if raw_path.is_empty() { "/" } else { raw_path };
    Some(Parsed {
        scheme,
        authority,
        host: authority_host(authority),
        port: authority_port(authority),
        path,
        query: query.is_some(),
    })
}

fn parse_server_address(value: &str, accept: fn(&Parsed<'_>) -> bool) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.split_once("://").is_some_and(|(scheme, _)| !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https")) {
        return None;
    }
    let normalized = normalize(value)?;
    let url = parse(&normalized)?;
    if url.authority.contains('@') || url.query || !accept(&url) {
        return None;
    }
    Some(normalized)
}

fn is_bare_host(url: &Parsed<'_>) -> bool {
    (url.path.is_empty() || url.path == "/")
        && (url.host.eq_ignore_ascii_case("localhost")
            || url.host.contains('.')
            || url.host.starts_with('[')
            || url.port.is_some())
}

/// `serverAddress`: an `http(s)` address without credentials, query or fragment, normalized.
pub fn server_address(value: &str) -> Option<String> {
    parse_server_address(value, |_| true)
}

/// `bareServerAddress`: a server address typed where a pairing link was expected. A host with no
/// path, so a bare code or a cut-off link is not mistaken for a server.
pub fn bare_server_address(value: &str) -> Option<String> {
    parse_server_address(value, is_bare_host)
}

const MAX_RELAYS: usize = 16;

/// Validates a `ws://` or `wss://` relay URL without credentials, whitespace, or fragment.
pub fn relay_url(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URI_LEN
        || trimmed.contains('#')
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }
    let (raw_scheme, rest) = trimmed.split_once("://")?;
    let scheme = if raw_scheme.eq_ignore_ascii_case("ws") {
        "ws"
    } else if raw_scheme.eq_ignore_ascii_case("wss") {
        "wss"
    } else {
        return None;
    };
    let (authority, path_and_query) = rest.split_at_checked(parse_authority(rest.as_bytes())?)?;
    if authority.contains('@') || authority_host(authority).is_empty() {
        return None;
    }
    let (raw_path, query) = path_and_query.split_once('?').map_or((path_and_query, None), |(p, q)| (p, Some(q)));
    if raw_path.bytes().any(|b| b.is_ascii() && (!b.is_ascii_graphic() || matches!(b, b'<' | b'>' | b'`')))
        || query.is_some_and(|q| q.bytes().any(|b| b.is_ascii() && (!b.is_ascii_graphic() || matches!(b, b'"' | b'<' | b'>'))))
    {
        return None;
    }
    Some([scheme, "://", rest].concat())
}

/// A pairing link's code and every address it names.
#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    pub urls: Vec<String>,
    pub relays: Vec<String>,
    pub code: String,
    pub name: Option<String>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link").field("addresses", &self.urls.len())
            .field("relays", &self.relays.len())
            .field("code", &"[REDACTED]").field("name", &self.name).finish()
    }
}

fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub use opencode_kit::pairing::{is_pair_token, parse_pair_token};

/// `pairingLink`: `opencode pair`'s `<server>/auth/connect/<code>` link, its QR code's
/// `{"code","urls"}` JSON, `opencode://link#<token>`, `https://opencode.ai/link#<token>`,
/// or a bare 22-character canonical base64url pairing token.
pub fn pairing_link(value: &str) -> Option<Link> {
    let trimmed = value.trim();
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed).ok()?;
        let code = v["code"].as_str()?;
        let urls = match v.get("urls") {
            None | Some(Value::Null) => Vec::new(),
            Some(raw) => {
                let list = raw.as_array()?;
                if list.iter().any(|u| !u.is_string()) {
                    return None;
                }
                let mut seen: Vec<&str> = Vec::new();
                for u in list.iter().filter_map(Value::as_str) {
                    if !seen.contains(&u) {
                        seen.push(u);
                    }
                }
                seen.iter().map(|u| server_address(u)).collect::<Option<Vec<_>>>()?
            }
        };
        if !valid_code(code) || (urls.is_empty() && parse_pair_token(code).is_none()) {
            return None;
        }
        let mut relays = Vec::new();
        if let Some(list) = v.get("relays").and_then(Value::as_array) {
            for raw in list.iter().filter_map(Value::as_str) {
                if relays.len() >= MAX_RELAYS {
                    break;
                }
                if let Some(url) = relay_url(raw)
                    && !relays.contains(&url)
                {
                    relays.push(url);
                }
            }
        }
        let name = match v.get("name") {
            None | Some(Value::Null) => None,
            Some(name) => Some(name.as_str()?.to_owned()),
        };
        return Some(Link { urls, relays, code: code.to_owned(), name });
    }
    if let Some(code) = parse_pair_token(trimmed) {
        return Some(Link { urls: Vec::new(), relays: Vec::new(), code, name: None });
    }
    let without_fragment = trimmed.split_once('#').map_or(trimmed, |(base, _)| base);
    let url = parse(without_fragment)?;
    let code = url.path.strip_prefix("/auth/connect/")?.trim_end_matches('/');
    if code.contains('/') || url.authority.contains('@') || !valid_code(code) {
        return None;
    }
    let address = [url.scheme, "://", url.authority].concat();
    Some(Link { urls: vec![address], relays: Vec::new(), code: code.to_owned(), name: None })
}

/// `legacyPairingLink`: servers before one-time links paired with `/connect#<credentials>` or
/// `/connect?data=<credentials>`.
pub fn legacy_pairing_link(value: &str) -> bool {
    let trimmed = value.trim();
    let (base, hash) = trimmed.split_once('#').map_or((trimmed, ""), |(b, h)| (b, h));
    let Some(url) = parse(base) else { return false };
    let query = base.split_once('?').map_or("", |(_, q)| q);
    url.path == "/connect" && (!hash.is_empty() || query.split('&').any(|kv| kv == "data" || kv.starts_with("data=")))
}
