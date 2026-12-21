//! Connect links from `opencode pair`: `<server>/auth/connect/<code>`, where the code is
//! single-use and short-lived. Redeeming one asks the server for JSON and gets back a session
//! token, which is then the server's password (`Server::with_password`).

use std::time::Duration;

use serde_json::Value;

/// A pasted connect link split into the server's address and its code.
#[derive(Debug, PartialEq)]
pub struct Link {
    pub server: String,
    pub code: String,
}

/// Reads a direct connect link, or None when `value` isn't one. The server is the link's origin.
/// Only a single `http(s)://<host>[:port]/auth/connect/<code>` link is accepted: JSON payloads,
/// pair pages, deep links, queries, fragments and trailing slashes are rejected.
#[cfg(opencode_client_core)]
pub fn parse(value: &str) -> Option<Link> {
    let parsed = opencode_client_core::server::pairing::parse_direct_connect_url(value).ok()?;
    Some(Link { server: parsed.urls.into_iter().next()?, code: parsed.code })
}

/// Reads a direct connect link, or None when `value` isn't one. The server is the link's origin.
/// Only a single `http(s)://<host>[:port]/auth/connect/<code>` link is accepted: JSON payloads,
/// pair pages, deep links, queries, fragments and trailing slashes are rejected.
#[cfg(not(opencode_client_core))]
pub fn parse(value: &str) -> Option<Link> {
    parse_direct(value)
}

#[cfg(not(opencode_client_core))]
fn parse_direct(value: &str) -> Option<Link> {
    let value = value.trim();
    if value.chars().any(|c| c.is_whitespace() || c.is_control())
        || value.contains('?')
        || value.contains('#')
    {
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
    let (authority, path) = rest.split_once('/')?;
    let encoded = path.strip_prefix("auth/connect/")?;
    if encoded.is_empty() || encoded.contains('/') {
        return None;
    }
    let code = percent_decode(encoded)?;
    if code.is_empty() || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    Some(Link { server: canonical_origin(scheme, authority)?, code })
}

#[cfg(not(opencode_client_core))]
fn canonical_origin(scheme: &str, authority: &str) -> Option<String> {
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port, ipv6) = if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let raw = &rest[..close];
        let addr: std::net::Ipv6Addr = raw.split('%').next()?.parse().ok()?;
        let port = match &rest[close + 1..] {
            "" => None,
            after => Some(parse_port(after.strip_prefix(':')?)?),
        };
        (addr.to_string(), port, true)
    } else {
        let (raw_host, port) = match authority.find(':') {
            Some(idx) => {
                let after = &authority[idx + 1..];
                if after.contains(':') {
                    return None;
                }
                (&authority[..idx], Some(parse_port(after)?))
            }
            None => (authority, None),
        };
        let host = if let Some(octets) = parse_ipv4_strict(raw_host) {
            format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
        } else {
            if looks_like_numeric_ipv4(raw_host) {
                return None;
            }
            validate_domain(raw_host)?
        };
        (host, port, false)
    };
    let port = match port {
        Some(80) if scheme == "http" => None,
        Some(443) if scheme == "https" => None,
        other => other,
    };
    Some(match (ipv6, port) {
        (true, Some(port)) => format!("{scheme}://[{host}]:{port}"),
        (true, None) => format!("{scheme}://[{host}]"),
        (false, Some(port)) => format!("{scheme}://{host}:{port}"),
        (false, None) => format!("{scheme}://{host}"),
    })
}

#[cfg(not(opencode_client_core))]
fn parse_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = raw.parse().ok()?;
    (port != 0).then_some(port)
}

#[cfg(not(opencode_client_core))]
fn parse_ipv4_strict(input: &str) -> Option<[u8; 4]> {
    let mut octets = [0u8; 4];
    let mut count = 0usize;
    for part in input.split('.') {
        if count >= 4 || part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        let value: u16 = part.parse().ok()?;
        if value > 255 {
            return None;
        }
        octets[count] = value as u8;
        count += 1;
    }
    (count == 4).then_some(octets)
}

#[cfg(not(opencode_client_core))]
fn looks_like_numeric_ipv4(host: &str) -> bool {
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    let last = trimmed.rsplit('.').next().unwrap_or("");
    !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(not(opencode_client_core))]
fn validate_domain(input: &str) -> Option<String> {
    let stripped = input.strip_suffix('.').unwrap_or(input);
    if stripped.is_empty() || stripped.len() > 253 {
        return None;
    }
    for label in stripped.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return None;
        }
        if !bytes.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
    }
    Some(stripped.to_ascii_lowercase())
}

#[cfg(not(opencode_client_core))]
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(not(opencode_client_core))]
fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Maximum response body accepted from `/auth/connect/<code>`.
const MAX_REDEEM_BYTES: u64 = 64 << 10;

/// Trades the link's code for a session token. The code works once: a second try, or one after
/// it expires, is refused. Never follows redirects so the single-use code cannot leak to another host.
pub async fn redeem(link: &Link) -> Result<String, String> {
    let config = net_trust::agent_config_for(&link.server)
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .max_redirects(0);
    let agent = net_trust::build_agent(
        if crate::client::http::loopback(&link.server) {
            config.proxy(None)
        } else {
            config
        }
        .build(),
    );
    let req = agent
        .get(format!("{}/auth/connect/{}", link.server, link.code))
        .header("Accept", "application/json");
    #[cfg(not(target_arch = "wasm32"))]
    let sent = req.call();
    #[cfg(target_arch = "wasm32")]
    let sent = req.call_async().await;
    let mut resp = sent.map_err(|e| failed(format_args!("Can't reach {}: {e}", link.server)))?;
    match resp.status().as_u16() {
        200 => {}
        300..=399 => return Err(format!("{} redirected unexpectedly ({})", link.server, resp.status().as_u16())),
        401 => return Err("That link has expired or was already used. Make a new one with `opencode pair`.".into()),
        n => return Err(format!("{} answered {n}", link.server)),
    }
    let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !crate::wire_error::is_json(content_type) {
        let got = if content_type.is_empty() { "none" } else { content_type };
        return Err(format!("{} sent unexpected content type ({got})", link.server));
    }
    let text = net_trust::read_body_string_limited(resp.body_mut(), MAX_REDEEM_BYTES)
        .map_err(|e| failed(format_args!("Can't read {}'s answer: {e}", link.server)))?;
    let body: Value =
        serde_json::from_str(&text).map_err(|e| failed(format_args!("{} sent something unexpected: {e}", link.server)))?;
    body["token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| failed(format_args!("{} sent no token", link.server)))
}

/// Formats a redeem failure out of line, so the happy path carries no formatting code.
#[cold]
#[inline(never)]
fn failed(message: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(message)
}
