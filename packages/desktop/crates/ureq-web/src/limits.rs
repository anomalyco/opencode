//! Explicit per-request body byte budgets and bounded JS response decoding for `ureq-web`.

use wasm_bindgen::JsValue;

/// Default response body cap when a caller does not set an explicit per-request limit (`64 MiB`).
pub(crate) const DEFAULT_BODY_LIMIT: u64 = 64 << 20;
/// Multi-message session page body cap (`32 MiB`, matching `opencode-kit::client::http`).
pub(crate) const MESSAGE_BODY_LIMIT: u64 = 32 << 20;
/// Single-message fallback body cap (`64 MiB` on `wasm32`).
pub(crate) const SINGLE_MESSAGE_BODY_LIMIT: u64 = 64 << 20;
/// Largest exact integer representable in a JS `Number` (`2^53 - 1`).
const MAX_JS_SAFE_INT: u64 = (1u64 << 53) - 1;

/// Decoded response from `body.js`'s `boundedBody`, carrying explicit overflow metadata so
/// oversized bodies become [`crate::Error::BodyExceedsLimit`] instead of silent `0`-byte `200 OK`.
pub(crate) struct RawAnswer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub bytes: Vec<u8>,
    pub exceeded: Option<u64>,
}

pub(crate) fn is_message_url(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    path.contains("/api/session/") && path.contains("/message")
}

fn is_single_message_url(url: &str) -> bool {
    if !is_message_url(url) {
        return false;
    }
    if url.contains("?limit=1") || url.contains("&limit=1") {
        // Confirm `limit=1` is not a prefix of `limit=10` / `limit=12`.
        let query = url.split_once('?').map_or("", |(_, q)| q.split('#').next().unwrap_or(q));
        if query.split('&').any(|pair| pair == "limit=1") {
            return true;
        }
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit_once("/message/").is_some_and(|(_, tail)| !tail.is_empty() && !tail.contains('/'))
}

/// Default body budget for `url` when the caller did not specify `RequestConfig::max_body_bytes`.
pub(crate) fn default_body_limit(url: &str) -> u64 {
    if is_single_message_url(url) {
        SINGLE_MESSAGE_BODY_LIMIT
    } else if is_message_url(url) {
        MESSAGE_BODY_LIMIT
    } else {
        DEFAULT_BODY_LIMIT
    }
}

/// Effective byte cap passed into `body.js`'s `boundedBody` / `readAhead`.
pub(crate) fn effective_limit(url: &str, explicit: Option<u64>) -> u64 {
    match explicit {
        Some(u64::MAX) | None => default_body_limit(url),
        Some(limit) => limit,
    }
}

/// Converts a Rust byte cap into the optional JS `maxBytes` argument for `readAhead`.
pub(crate) fn js_limit_arg(limit: u64) -> Option<f64> {
    (limit < u64::MAX).then(|| limit.min(MAX_JS_SAFE_INT) as f64)
}

/// Only content-addressed `GET /api/experimental/media/<64-lowercase-hex>` responses
/// (`packages/protocol/src/groups/media.ts:5-11`) are immutable and safe for browser HTTP caching;
/// every other endpoint sets `RequestCache::NoStore` to prevent RFC 9111 heuristic caching.
pub(crate) fn is_immutable_media_get(method: &str, url: &str) -> bool {
    if !method.eq_ignore_ascii_case("GET") {
        return false;
    }
    let without_qf = url.split(['?', '#']).next().unwrap_or(url);
    let path = match without_qf.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => {
            rest.find('/').map_or("", |i| &rest[i..])
        }
        None if without_qf.starts_with('/') => without_qf,
        _ => return false,
    };
    let Some(hash) = path.strip_prefix("/api/experimental/media/") else {
        return false;
    };
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn field(object: &JsValue, name: &str) -> JsValue {
    js_sys::Reflect::get(object, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

/// Decodes a `boundedBody` / `readAhead` settlement (`{ status, headers, body, type, redirected,
/// exceeded?, limit? }`), preserving backwards compatibility with inline pre-module `boot.js`
/// prefetches that omit `exceeded` and `limit`.
pub(crate) fn parse_answer(done: &JsValue, manual_redirect: bool, method: &str, requested_limit: u64) -> RawAnswer {
    let opaque_redirect = field(done, "type").as_string().as_deref() == Some("opaqueredirect");
    if opaque_redirect || (manual_redirect && field(done, "redirected").as_bool().unwrap_or(false)) {
        return RawAnswer { status: 302, headers: Vec::new(), bytes: Vec::new(), exceeded: None };
    }
    let status = field(done, "status").as_f64().unwrap_or(0.0) as u16;
    let headers = js_sys::Array::from(&field(done, "headers"))
        .iter()
        .filter_map(|pair| {
            let pair = js_sys::Array::from(&pair);
            Some((pair.get(0).as_string()?.to_ascii_lowercase(), pair.get(1).as_string()?))
        })
        .collect();
    let bytes = js_sys::Uint8Array::new(&field(done, "body")).to_vec();
    let exceeded = if method.eq_ignore_ascii_case("HEAD") || status >= 300 {
        None
    } else if field(done, "exceeded").as_bool().unwrap_or(false) {
        let js_limit = field(done, "limit")
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| v as u64);
        Some(js_limit.map_or(requested_limit, |l| l.min(requested_limit)))
    } else if bytes.len() as u64 > requested_limit {
        Some(requested_limit)
    } else {
        None
    };
    RawAnswer { status, headers, bytes, exceeded }
}
