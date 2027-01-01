//! Connect links from `opencode pair`: `<server>/auth/connect/<code>`, universal four-word
//! links (`opencode://pair#<words>`, `https://opencode.ai/pair#<words>`), and bare four-word
//! codes (`word1-word2-word3-word4`). Redeeming an HTTP connect link asks the server for JSON
//! and gets back a session token, which is then the server's password (`Server::with_password`).

use std::time::Duration;

use serde_json::Value;

/// A pasted connect link split into the server's address and its code.
#[derive(Debug, PartialEq)]
pub struct Link {
    pub server: String,
    pub code: String,
}

fn is_valid_word(part: &str) -> bool {
    (2..=24).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Whether `value` is a four-word hyphen-separated pairing code (`word1-word2-word3-word4`).
pub fn is_four_word_code(value: &str) -> bool {
    let mut count = 0usize;
    for part in value.split('-') {
        count += 1;
        if count > 4 || !is_valid_word(part) {
            return false;
        }
    }
    count == 4
}

/// Normalizes a hyphen-separated (`amber-falcon-river-stone`) or space-separated
/// (`amber falcon river stone`) four-word code to canonical lowercase `word1-word2-word3-word4`.
pub fn normalize_four_word_code(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_four_word_code(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() == 4 && parts.iter().all(|p| is_valid_word(p)) {
        return Some(parts.join("-").to_ascii_lowercase());
    }
    None
}

/// Extracts a normalized lowercase four-word pairing code from `opencode://pair#<words>`,
/// `opencode-rune://pair#<words>`, `https://opencode.ai/pair#<words>`, or a bare four-word code
/// (hyphen- or space-separated).
pub fn parse_word_code(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let fragment = if scheme.eq_ignore_ascii_case("opencode") || scheme.eq_ignore_ascii_case("opencode-rune") {
            let (before, frag) = rest.split_once('#')?;
            let host = before.split_once('?').map_or(before, |(h, _)| h).trim_end_matches('/');
            if !host.eq_ignore_ascii_case("pair") {
                return None;
            }
            frag.trim()
        } else if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            let (before, frag) = rest.split_once('#')?;
            let before = before.split_once('?').map_or(before, |(b, _)| b);
            let (host, path) = before.split_once('/')?;
            if !host.eq_ignore_ascii_case("opencode.ai") {
                return None;
            }
            if !path.trim_end_matches('/').eq_ignore_ascii_case("pair") {
                return None;
            }
            frag.trim()
        } else {
            return None;
        };
        return normalize_four_word_code(fragment);
    }
    normalize_four_word_code(trimmed)
}

/// Reads a connect link, or None when `value` isn't one. The server is the link's origin.
pub fn parse(value: &str) -> Option<Link> {
    let value = value.trim();
    let (scheme, rest) = value.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = rest.split_once('/')?;
    if host.is_empty() || host.contains('@') {
        return None;
    }
    let code = path.strip_prefix("auth/connect/")?.trim_end_matches('/');
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    Some(Link { server: format!("{scheme}://{host}"), code: code.to_owned() })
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
