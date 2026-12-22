//! Shared classification and handling for browser `401`/`403` auth responses so reverse-proxy and
//! SSO gates trigger a guarded same-origin reload without discarding saved OpenCode credentials.

use std::time::Duration;

use rune_core::time::Instant;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use super::backoff::with_idle;
use super::{INFO_FETCH_TIMEOUT, ProbePolicy, cancel_body, probe_info_cached};
use crate::async_task::{BoxFuture, spawn_async};
use crate::client::Server;
use crate::servers::probe::{clear_intercepted, note_intercepted};
use crate::wire_error::is_json;

/// Exact `WWW-Authenticate` header emitted by OpenCode's authorization middleware when
/// `Sec-Fetch-Mode` is absent (for example plain HTTP LAN) or `"navigate"`
/// (`packages/server/src/middleware/authorization.ts`).
const OPENCODE_WWW_AUTHENTICATE: &str = "Basic realm=\"Secure Area\"";
/// Upper bound on reading a JSON `401`/`403` response body when confirming OpenCode's `_tag`.
const MAX_AUTH_BODY_BYTES: usize = 16 << 10;

pub(in crate::client) enum AuthBody<'a> {
    /// Request method (`HEAD`) forbids a response body; confirm ambiguous JSON refusals via
    /// `GET /api/info` before revoking credentials.
    Head,
    /// Buffered error body bytes (empty if the server sent no body).
    Bytes(&'a [u8]),
    /// Body exceeded the inspection bound, timed out, or was skipped because headers already ruled
    /// out an OpenCode JSON auth challenge.
    Unreadable,
}

pub(in crate::client) struct AuthResponse<'a> {
    pub(in crate::client) status: u16,
    pub(in crate::client) from_info: bool,
    pub(in crate::client) redirected: bool,
    pub(in crate::client) content_type: &'a str,
    pub(in crate::client) www_authenticate: Option<&'a str>,
    pub(in crate::client) body: AuthBody<'a>,
}

pub(super) fn is_html_content_type(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/html"))
}

fn is_foreign_www_authenticate(value: Option<&str>) -> bool {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    !raw.eq_ignore_ascii_case(OPENCODE_WWW_AUTHENTICATE)
}

fn headers_may_be_opencode(
    redirected: bool,
    content_type: &str,
    www_authenticate: Option<&str>,
) -> bool {
    !redirected
        && !is_html_content_type(content_type)
        && is_json(content_type)
        && !is_foreign_www_authenticate(www_authenticate)
}

fn has_expected_opencode_tag(status: u16, body: &[u8]) -> bool {
    let expected = match status {
        401 => "UnauthorizedError",
        403 => "ForbiddenError",
        _ => return false,
    };
    let slice = &body[..body.len().min(MAX_AUTH_BODY_BYTES)];
    crate::json::from_slice::<serde_json::Value>(slice)
        .ok()
        .and_then(|v| {
            v.get("_tag")
                .and_then(serde_json::Value::as_str)
                .map(|tag| tag == expected)
        })
        .unwrap_or(false)
}

enum AuthClassification {
    ProxyIntercepted,
    AmbiguousHead,
    ConfirmedOpenCode,
}

fn classify_auth_response(resp: &AuthResponse<'_>) -> AuthClassification {
    if !headers_may_be_opencode(resp.redirected, resp.content_type, resp.www_authenticate) {
        return AuthClassification::ProxyIntercepted;
    }
    match resp.body {
        AuthBody::Bytes(bytes) if has_expected_opencode_tag(resp.status, bytes) => {
            AuthClassification::ConfirmedOpenCode
        }
        AuthBody::Head => AuthClassification::AmbiguousHead,
        AuthBody::Bytes(_) | AuthBody::Unreadable => AuthClassification::ProxyIntercepted,
    }
}

/// Notifies the hosting web page (`window.opencodeAuthRejected(base, auth)`) on a confirmed
/// runtime credential refusal so the page clears the matching rejected token and legacy cookies
/// without waiting for manual sign-out (while ignoring stale responses for a different credential).
fn notify_page_auth_rejected(base: &str, auth: Option<&str>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(cb) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeAuthRejected"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return;
    };
    let _ = cb.call2(
        &window,
        &JsValue::from_str(base),
        &JsValue::from_str(auth.unwrap_or("")),
    );
}

fn cancel_reader(reader: &web_sys::ReadableStreamDefaultReader) {
    let cancel = reader.cancel();
    drop(spawn_async("web-cancel-reader", async move {
        let _ = JsFuture::from(cancel).await;
    }));
}

#[cold]
#[inline(never)]
fn read_auth_body_bounded<'a>(
    resp: &'a web_sys::Response,
    timeout: Duration,
    abort: &'a web_sys::AbortController,
) -> BoxFuture<'a, Option<Vec<u8>>> {
    Box::pin(async move {
        if resp
            .headers()
            .get("content-length")
            .ok()
            .flatten()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .is_some_and(|n| n > MAX_AUTH_BODY_BYTES as u64)
        {
            cancel_body(resp);
            return None;
        }
        let Some(body) = resp.body() else {
            return Some(Vec::new());
        };
        let Ok(reader) = body
            .get_reader()
            .dyn_into::<web_sys::ReadableStreamDefaultReader>()
        else {
            cancel_body(resp);
            return None;
        };
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                cancel_reader(&reader);
                return None;
            }
            let Ok(chunk) = with_idle(reader.read(), remaining, abort).await else {
                cancel_reader(&reader);
                return None;
            };
            if js_sys::Reflect::get(&chunk, &JsValue::from_str("done"))
                .ok()
                .and_then(|d| d.as_bool())
                .unwrap_or(true)
            {
                return Some(out);
            }
            let Ok(data) = js_sys::Reflect::get(&chunk, &JsValue::from_str("value"))
                .and_then(|v| v.dyn_into::<js_sys::Uint8Array>())
            else {
                cancel_reader(&reader);
                return None;
            };
            let len = data.length() as usize;
            if out.len().saturating_add(len) > MAX_AUTH_BODY_BYTES {
                cancel_reader(&reader);
                return None;
            }
            if len > 0 {
                let start = out.len();
                out.resize(start + len, 0);
                data.copy_to(&mut out[start..]);
            }
        }
    })
}

/// Centralized runtime `401`/`403` handler shared across all `wasm32` response paths (HTTP
/// `exchange_with_limit`, uploads, SSE `/api/event`, `/api/info`, and client-MCP ticket requests).
///
/// Returns `true` when the response looks like a reverse-proxy/SSO gate (redirected, HTML,
/// non-JSON, foreign `WWW-Authenticate`, unreadable/oversized, or missing OpenCode's `_tag`):
/// records interception via [`note_intercepted`] (which triggers a guarded same-origin reload) and
/// preserves saved OpenCode credentials.
///
/// Returns `false` when OpenCode itself refused the request or a bodyless JSON `HEAD` needs
/// confirmation:
/// - Confirmed `401` (or `403` directly from `/api/info`) clears any stale interception hint and
///   notifies the page to revoke matching credentials.
/// - Confirmed `403` from any other endpoint and bodyless JSON `HEAD` `401`/`403` responses
///   confirm `(base, auth)` via a fresh `GET /api/info` probe (never recursing into `HEAD`)
///   before revoking stored credentials.
#[cold]
#[inline(never)]
pub(in crate::client) fn handle_auth_response(server: &Server, resp: AuthResponse<'_>) -> bool {
    if !matches!(resp.status, 401 | 403) {
        return false;
    }
    match classify_auth_response(&resp) {
        AuthClassification::ProxyIntercepted => {
            note_intercepted(&server.base);
            true
        }
        AuthClassification::ConfirmedOpenCode if resp.status == 401 || resp.from_info => {
            clear_intercepted(&server.base);
            notify_page_auth_rejected(&server.base, server.auth.as_deref());
            false
        }
        AuthClassification::ConfirmedOpenCode | AuthClassification::AmbiguousHead => {
            let server = server.clone();
            drop(spawn_async("web-auth-probe", async move {
                let _ =
                    probe_info_cached(&server, INFO_FETCH_TIMEOUT, ProbePolicy::Fresh, None).await;
            }));
            false
        }
    }
}

/// Inspects a `web_sys::Response` for `401`/`403`, reading at most [`MAX_AUTH_BODY_BYTES`] only
/// when headers could belong to an OpenCode JSON error response (cancelling otherwise), and
/// delegates to [`handle_auth_response`]. Returns `true` when classified as proxy-intercepted.
#[cold]
#[inline(never)]
pub(in crate::client) fn handle_fetch_auth_response<'a>(
    server: &'a Server,
    resp: &'a web_sys::Response,
    from_info: bool,
    timeout: Duration,
    abort: &'a web_sys::AbortController,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let status = resp.status();
        if !matches!(status, 401 | 403) {
            return false;
        }
        let redirected = resp.redirected() || resp.type_() == web_sys::ResponseType::Opaqueredirect;
        let content_type = resp
            .headers()
            .get("content-type")
            .ok()
            .flatten()
            .unwrap_or_default();
        let www_authenticate = resp.headers().get("www-authenticate").ok().flatten();
        let buffered =
            if headers_may_be_opencode(redirected, &content_type, www_authenticate.as_deref()) {
                read_auth_body_bounded(resp, timeout, abort).await
            } else {
                cancel_body(resp);
                None
            };
        let body = match buffered.as_deref() {
            Some(bytes) => AuthBody::Bytes(bytes),
            None => AuthBody::Unreadable,
        };
        handle_auth_response(
            server,
            AuthResponse {
                status,
                from_info,
                redirected,
                content_type: &content_type,
                www_authenticate: www_authenticate.as_deref(),
                body,
            },
        )
    })
}
