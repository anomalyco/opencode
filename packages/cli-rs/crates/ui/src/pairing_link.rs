//! Universal `https://opencode.ai/pair#<base64url>` pairing links, matching `@opencode/util/pairing-link`
//! and iOS `OpenCodePairingLink.swift` byte-for-byte.

use std::collections::HashSet;
use std::net::Ipv4Addr;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use opencode_api_types::js::parse_url;
use serde::Serialize;

const PAGE: &str = "https://opencode.ai/pair";
const PAGE_ORIGIN: &str = "https://opencode.ai";

// QR version 11 at error correction level L, 61 modules wide.
const QR_LINK_BYTES: usize = 321;
const UNLIKELY: u8 = 5;

#[derive(Serialize)]
struct Payload<'a> {
    code: &'a str,
    urls: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
}

/// `pairPageLink`: the `https://opencode.ai/pair#<base64url>` link a pairing QR code carries.
pub fn pair_page_link(code: &str, urls: &[String], name: Option<&str>) -> String {
    let name = name.map(str::trim).filter(|value| !value.is_empty());
    let json = serde_json::to_string(&Payload { code, urls, name }).expect("serializable pairing payload");
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    format!("{PAGE}#{encoded}")
}

/// `pairingQRLink`: the reachable addresses that fit in a scannable QR code, in their original order, or `None`
/// when none are reachable or none fit.
pub fn pairing_qr_link(code: &str, urls: &[String], name: Option<&str>) -> Option<String> {
    let all = reachable_urls(urls);
    let likely: Vec<String> = all.iter().filter(|url| rank(url) < UNLIKELY).cloned().collect();
    let reachable = if likely.is_empty() { &all } else { &likely };
    let with_name = fit_qr_link(code, reachable, name);
    if with_name.is_some() || name.map(str::trim).is_none_or(str::is_empty) {
        return with_name;
    }
    fit_qr_link(code, reachable, None)
}

fn fit_qr_link(code: &str, reachable: &[String], name: Option<&str>) -> Option<String> {
    let mut ordered: Vec<&str> = reachable.iter().map(String::as_str).collect();
    ordered.sort_by_key(|url| rank(url));
    let mut kept: HashSet<&str> = HashSet::new();
    let link = |kept: &HashSet<&str>| {
        let selected: Vec<String> = reachable.iter().filter(|url| kept.contains(url.as_str())).cloned().collect();
        pair_page_link(code, &selected, name)
    };
    for url in ordered {
        kept.insert(url);
        if link(&kept).len() > QR_LINK_BYTES {
            kept.remove(url);
        }
    }
    (!kept.is_empty()).then(|| link(&kept))
}

fn rank(value: &str) -> u8 {
    let Ok(url) = parse_url(value) else { return UNLIKELY };
    if url.scheme() == "https" {
        return 0;
    }
    let Some(host) = url.host_str() else { return UNLIKELY };
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        let octets = ip.octets();
        if octets[0] == 100 && (64..128).contains(&octets[1]) {
            return 1;
        }
        if octets[0] == 192 && octets[1] == 168 {
            return 2;
        }
        if octets[0] == 10 {
            return 3;
        }
        if octets[0] == 172 && (16..32).contains(&octets[1]) {
            return UNLIKELY;
        }
        if octets[0] == 169 && octets[1] == 254 {
            return UNLIKELY;
        }
    }
    let lower = host.to_ascii_lowercase();
    if ["[fe8", "[fe9", "[fea", "[feb"].iter().any(|prefix| lower.starts_with(prefix)) {
        return UNLIKELY;
    }
    4
}

/// `isLoopbackHost`: whether a URL hostname addresses only the machine itself or an unspecified bind address.
pub fn is_loopback_host(hostname: &str) -> bool {
    let lower = hostname.to_ascii_lowercase();
    let normalized = lower.strip_suffix('.').unwrap_or(&lower);
    normalized.is_empty()
        || matches!(normalized, "localhost" | "::1" | "[::1]" | "0.0.0.0" | "::" | "[::]")
        || normalized.ends_with(".localhost")
        || normalized.starts_with("[::ffff:7f")
        || normalized.starts_with("::ffff:7f")
        || normalized.starts_with("[::ffff:127.")
        || normalized.starts_with("::ffff:127.")
        || normalized.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// `reachableURLs`: HTTP(S) origins without credentials, query or fragment that another device can reach,
/// normalized to origin and deduplicated in input order.
pub fn reachable_urls(urls: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for value in urls {
        let Ok(url) = parse_url(value) else { continue };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        if !url.username().is_empty()
            || url.password().is_some()
            || url.port() == Some(0)
            || url.query().is_some()
            || url.fragment().is_some()
        {
            continue;
        }
        let Some(host) = url.host_str() else { continue };
        if is_loopback_host(host) {
            continue;
        }
        let origin = url.origin().ascii_serialization();
        if seen.insert(origin.clone()) {
            result.push(origin);
        }
    }
    result
}

/// `pairPagePayload`: decodes the JSON string inside an `https://opencode.ai/pair#<base64url>` link.
pub fn pair_page_payload(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.len() >= "https://opencode.ai:".len()
        && trimmed[.."https://opencode.ai:".len()].eq_ignore_ascii_case("https://opencode.ai:")
    {
        return None;
    }
    let url = parse_url(trimmed).ok()?;
    if url.origin().ascii_serialization() != PAGE_ORIGIN || !matches!(url.path(), "/pair" | "/pair/") {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() || url.query().is_some() {
        return None;
    }
    let fragment = url.fragment().filter(|fragment| !fragment.is_empty())?;
    let trimmed_pad = fragment.trim_end_matches('=');
    if trimmed_pad.is_empty()
        || fragment.len() - trimmed_pad.len() > 2
        || !trimmed_pad.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let mut base64 = trimmed_pad.replace('-', "+").replace('_', "/");
    base64.push_str(&"=".repeat((4 - base64.len() % 4) % 4));
    let bytes = STANDARD.decode(base64).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_byte_identically_to_typescript_and_ios() {
        let urls = vec!["https://abc.opentunnel.xyz".to_owned(), "http://192.168.1.10:4096".to_owned()];
        let link = pair_page_link("Ab3_x-9Q", &urls, None);
        assert_eq!(
            link,
            "https://opencode.ai/pair#eyJjb2RlIjoiQWIzX3gtOVEiLCJ1cmxzIjpbImh0dHBzOi8vYWJjLm9wZW50dW5uZWwueHl6IiwiaHR0cDovLzE5Mi4xNjguMS4xMDo0MDk2Il19"
        );
        assert_eq!(
            pair_page_payload(&link).as_deref(),
            Some(r#"{"code":"Ab3_x-9Q","urls":["https://abc.opentunnel.xyz","http://192.168.1.10:4096"]}"#)
        );

        let named = pair_page_link("Ab3_x-9Q", &urls, Some("  Anomaly Box  "));
        assert_eq!(
            pair_page_payload(&named).as_deref(),
            Some(
                r#"{"code":"Ab3_x-9Q","urls":["https://abc.opentunnel.xyz","http://192.168.1.10:4096"],"name":"Anomaly Box"}"#
            )
        );
        assert_eq!(pair_page_link("Ab3_x-9Q", &urls, Some("   ")), link);
    }

    #[test]
    fn filters_loopback_and_container_bridges_within_qr_budget() {
        let mut urls = vec![
            "http://127.0.0.1:4096".to_owned(),
            "http://localhost.:4096".to_owned(),
            "http://[::1]:4096".to_owned(),
            "http://192.168.1.9:0".to_owned(),
            "http://192.168.1.9:4096?".to_owned(),
            "http://192.168.1.9:4096#".to_owned(),
            "http://169.254.10.20:4096".to_owned(),
            "http://[fe80::1]:4096".to_owned(),
        ];
        for i in 0..84 {
            urls.push(format!("http://172.{}.{i}.1:4096", 17 + (i % 15)));
        }
        urls.push("http://192.168.1.2:4096/".to_owned());
        urls.push("https://r1.example.opentunnel.xyz".to_owned());

        let qr = pairing_qr_link("abc_DEF-123_4567890123", &urls, Some("Workstation")).unwrap();
        assert!(qr.len() <= 321);
        assert_eq!(
            pair_page_payload(&qr).as_deref(),
            Some(
                r#"{"code":"abc_DEF-123_4567890123","urls":["http://192.168.1.2:4096","https://r1.example.opentunnel.xyz"],"name":"Workstation"}"#
            )
        );

        assert_eq!(pairing_qr_link("abc", &["http://127.0.0.1:4096".into()], None), None);
        assert_eq!(pairing_qr_link("abc", &["http://192.168.1.2:0".into()], None), None);
        assert_eq!(pair_page_payload("https://opencode.ai/pair?#eyJjb2RlIjoiYWJjIiwidXJscyI6W119"), None);
        assert_eq!(pairing_qr_link("abc", &[format!("http://{}.example:4096", "a".repeat(400))], None), None);
    }
}
