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

fn parse(value: &str) -> Option<Parsed<'_>> {
    if value.contains('#') || value.chars().any(char::is_whitespace) {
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
    let uri: http::Uri = value.parse().ok()?;
    let authority_uri = uri.authority()?;
    let (authority, path_and_query) = rest.split_at_checked(authority_uri.as_str().len())?;
    let raw_path = path_and_query.split_once('?').map_or(path_and_query, |(p, _)| p);
    let path = if raw_path.is_empty() { "/" } else { raw_path };
    Some(Parsed {
        scheme,
        authority,
        host: authority_host(authority),
        port: authority_uri.port_u16(),
        path,
        query: uri.query().is_some(),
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

/// A pairing link's code and every address it names.
#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    pub urls: Vec<String>,
    pub code: String,
    pub name: Option<String>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link").field("addresses", &self.urls.len())
            .field("code", &"[REDACTED]").field("name", &self.name).finish()
    }
}

fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `pairingLink`: `opencode pair`'s `<server>/auth/connect/<code>` link, or its QR code's
/// `{"code","urls"}` JSON.
pub fn pairing_link(value: &str) -> Option<Link> {
    let trimmed = value.trim();
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed).ok()?;
        let code = v["code"].as_str()?;
        let list = v["urls"].as_array()?;
        if !valid_code(code) || list.iter().any(|u| !u.is_string()) {
            return None;
        }
        let mut seen: Vec<&str> = Vec::new();
        for u in list.iter().filter_map(Value::as_str) {
            if !seen.contains(&u) {
                seen.push(u);
            }
        }
        let urls: Vec<String> = seen.iter().map(|u| server_address(u)).collect::<Option<_>>()?;
        if urls.is_empty() {
            return None;
        }
        let name = match v.get("name") {
            None => None,
            Some(name) => Some(name.as_str()?.to_owned()),
        };
        return Some(Link { urls, code: code.to_owned(), name });
    }
    let without_fragment = trimmed.split_once('#').map_or(trimmed, |(base, _)| base);
    let url = parse(without_fragment)?;
    let code = url.path.strip_prefix("/auth/connect/")?.trim_end_matches('/');
    if code.contains('/') || url.authority.contains('@') || !valid_code(code) {
        return None;
    }
    let address = [url.scheme, "://", url.authority].concat();
    Some(Link { urls: vec![address], code: code.to_owned(), name: None })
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
