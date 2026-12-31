//! Explicit per-request body byte budgets and bounded JS response decoding for `ureq-web`.

use wasm_bindgen::{JsCast, JsValue};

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

/// Effective byte cap passed into `body.js`'s `boundedBody` / `fetch.js`'s `readAhead`.
pub(crate) fn effective_limit(url: &str, explicit: Option<u64>) -> u64 {
    match explicit {
        Some(u64::MAX) | None => default_body_limit(url),
        Some(limit) => limit,
    }
}

/// Converts a Rust byte cap into the optional JS `maxBytes` argument for `fetch.js`'s `readAhead`.
pub(crate) fn js_limit_arg(limit: u64) -> Option<f64> {
    (limit < u64::MAX).then(|| limit.min(MAX_JS_SAFE_INT) as f64)
}

/// Browser `Request.cache` policy for a `ureq-web` fetch.
///
/// - `Default` (omitted from `RequestInit`): content-addressed
///   `GET /api/experimental/media/<64-lowercase-hex>` responses
///   (`packages/protocol/src/groups/media.ts:5-11`), which are immutable.
/// - `NoCache`: the unhashed same-origin `GET themes.json` catalog and
///   `GET /api/experimental/plugin/<id>/gui/bundle` tar bundles
///   (`crates/opencode-ui/src/themes/web.rs`), matching `sw.js`, `scripts/web-serve.ts`, and
///   `packages/cli/src/services/web-ui.ts` (`Cache-Control: no-cache` + `ETag` conditional
///   revalidation) so repeat loads without an active service worker can take `304 Not Modified`
///   without risking stale RFC 9111 heuristic caching across deploys.
/// - `NoStore`: every other request (all `/api/*` endpoints, non-`GET` methods, and cross-origin
///   URLs), preventing RFC 9111 heuristic browser caching of dynamic or mutable responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheMode {
    Default,
    NoStore,
    NoCache,
}

fn url_path(without_qf: &str) -> Option<&str> {
    match without_qf.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => {
            Some(rest.find('/').map_or("", |i| &rest[i..]))
        }
        None if without_qf.starts_with('/') => Some(without_qf),
        _ => None,
    }
}

fn is_immutable_media_path(without_qf: &str) -> bool {
    let Some(hash) = url_path(without_qf).and_then(|p| p.strip_prefix("/api/experimental/media/")) else {
        return false;
    };
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_plugin_gui_bundle_path(without_qf: &str) -> bool {
    let Some(id) = url_path(without_qf)
        .and_then(|p| p.strip_prefix("/api/experimental/plugin/"))
        .and_then(|r| r.strip_suffix("/gui/bundle"))
    else {
        return false;
    };
    !id.is_empty() && !id.contains('/')
}

pub(crate) fn cache_mode(method: &str, url: &str) -> CacheMode {
    if !method.eq_ignore_ascii_case("GET") {
        return CacheMode::NoStore;
    }
    let without_qf = url.split(['?', '#']).next().unwrap_or(url);
    if matches!(without_qf, "themes.json" | "./themes.json" | "/themes.json")
        || is_plugin_gui_bundle_path(without_qf)
    {
        return CacheMode::NoCache;
    }
    if is_immutable_media_path(without_qf) {
        return CacheMode::Default;
    }
    CacheMode::NoStore
}

#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    type BoundedAnswer;

    #[wasm_bindgen(structural, method, getter, js_name = "type")]
    fn kind(this: &BoundedAnswer) -> Option<String>;

    #[wasm_bindgen(structural, method, getter)]
    fn redirected(this: &BoundedAnswer) -> Option<bool>;

    #[wasm_bindgen(structural, method, getter)]
    fn status(this: &BoundedAnswer) -> Option<f64>;

    #[wasm_bindgen(structural, method, getter)]
    fn headers(this: &BoundedAnswer) -> JsValue;

    #[wasm_bindgen(structural, method, getter)]
    fn body(this: &BoundedAnswer) -> JsValue;

    #[wasm_bindgen(structural, method, getter)]
    fn exceeded(this: &BoundedAnswer) -> Option<bool>;

    #[wasm_bindgen(structural, method, getter)]
    fn limit(this: &BoundedAnswer) -> Option<f64>;
}

fn into_array(value: JsValue) -> js_sys::Array {
    match value.dyn_into::<js_sys::Array>() {
        Ok(arr) => arr,
        Err(other) => js_sys::Array::from(&other),
    }
}

/// Decodes a `boundedBody` / `readAhead` settlement (`{ status, headers, body, type, redirected,
/// exceeded?, limit? }`), preserving backwards compatibility with inline pre-module `boot.js`
/// prefetches that omit `exceeded` and `limit`.
pub(crate) fn parse_answer(done: &JsValue, manual_redirect: bool, method: &str, requested_limit: u64) -> RawAnswer {
    let done = done.unchecked_ref::<BoundedAnswer>();
    let opaque_redirect = done.kind().as_deref() == Some("opaqueredirect");
    if opaque_redirect || (manual_redirect && done.redirected().unwrap_or(false)) {
        return RawAnswer { status: 302, headers: Vec::new(), bytes: Vec::new(), exceeded: None };
    }
    let status = done.status().unwrap_or(0.0) as u16;
    let raw_headers = into_array(done.headers());
    let len = raw_headers.length();
    let mut headers = Vec::with_capacity(len as usize);
    for i in 0..len {
        let pair = into_array(raw_headers.get(i));
        if let (Some(name), Some(value)) = (pair.get(0).as_string(), pair.get(1).as_string()) {
            headers.push((name.to_ascii_lowercase(), value));
        }
    }
    let bytes = match done.body().dyn_into::<js_sys::Uint8Array>() {
        Ok(arr) => arr.to_vec(),
        Err(other) => js_sys::Uint8Array::new(&other).to_vec(),
    };
    let exceeded = if method.eq_ignore_ascii_case("HEAD") || status >= 300 {
        None
    } else if done.exceeded().unwrap_or(false) {
        let js_limit = done
            .limit()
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
