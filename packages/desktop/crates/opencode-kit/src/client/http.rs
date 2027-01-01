//! Every request a [`Server`] makes, and what counts as OpenCode's answer to it. A redirect is
//! never followed (OpenCode's API never sends one, so it's a captive portal or a proxy talking),
//! an error status is read rather than thrown (OpenCode's explanation is in its body), and an
//! answer only counts when it has the type OpenCode gives it: JSON for its API, a download for a
//! file's bytes. Anything else is a [`WireError`] that says what answered instead.

#[cfg(not(target_arch = "wasm32"))]
mod native;

#[cfg(not(target_arch = "wasm32"))]
use std::io::ErrorKind;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::time::Duration;

use rune_core::time::Instant;
use serde_json::Value;

use super::Server;
#[cfg(target_arch = "wasm32")]
use crate::async_task::BoxFuture;
#[cfg(target_arch = "wasm32")]
use crate::wire_error::transport;
use crate::wire_error::{WireError, WireKind, explanation, is_json, parse_retry_after};

/// Response body kept owned until shared by `EtagCache` or a single-flight follower. Uses
/// `Arc<Vec<u8>>` so promoting a large buffer moves the header without copying its payload.
#[derive(Clone, Debug)]
pub(crate) enum AnswerBody {
    Owned(Vec<u8>),
    #[cfg(not(target_arch = "wasm32"))]
    Shared(Arc<Vec<u8>>),
}
impl Default for AnswerBody { fn default() -> Self { Self::Owned(Vec::new()) } }
impl From<Vec<u8>> for AnswerBody { fn from(b: Vec<u8>) -> Self { Self::Owned(b) } }
#[cfg(not(target_arch = "wasm32"))]
impl From<Arc<Vec<u8>>> for AnswerBody { fn from(b: Arc<Vec<u8>>) -> Self { Self::Shared(b) } }
impl AsRef<[u8]> for AnswerBody { fn as_ref(&self) -> &[u8] { self } }
impl std::ops::Deref for AnswerBody {
    type Target = [u8];
    fn deref(&self) -> &[u8] { match self { Self::Owned(b) => b, #[cfg(not(target_arch = "wasm32"))] Self::Shared(b) => b } }
}
impl AnswerBody {
    pub(crate) fn len(&self) -> usize { (**self).len() }
    pub(crate) fn is_empty(&self) -> bool { (**self).is_empty() }
    pub(crate) fn into_vec(self) -> Vec<u8> {
        match self { Self::Owned(b) => b, #[cfg(not(target_arch = "wasm32"))] Self::Shared(b) => Arc::unwrap_or_clone(b) }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn share(&mut self) -> Arc<Vec<u8>> {
        match self {
            Self::Shared(b) => Arc::clone(b),
            Self::Owned(b) => {
                let shared = Arc::new(std::mem::take(b));
                *self = Self::Shared(Arc::clone(&shared));
                shared
            }
        }
    }
}

/// A response as it came, its body read.
#[derive(Clone)]
pub(crate) struct Answer {
    pub status: u16,
    pub content_type: String,
    pub location: Option<String>,
    pub body: AnswerBody,
    /// When its headers were in.
    pub first_byte: Instant,
}

/// Standard inline body budget for multi-message session pages.
pub(crate) const MESSAGE_INLINE_LIMIT: u64 = 32 << 20;

/// Elevated inline body budget for an explicitly opened single-message fallback (`limit=1` or
/// `/message/<id>`) carrying many inline screenshot attachments when media refs aren't used.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const SINGLE_MESSAGE_INLINE_LIMIT: u64 = 256 << 20;
#[cfg(target_arch = "wasm32")]
pub(crate) const SINGLE_MESSAGE_INLINE_LIMIT: u64 = 64 << 20;

fn is_message_route(path: &str) -> bool {
    let route = path.split('?').next().unwrap_or(path);
    route.starts_with("/api/session/") && route.split('/').nth(4) == Some("message")
}

/// Inline reads are bounded *before* JSON decoding, including chunked and decompressed bodies.
fn inline_limit(path: &str) -> u64 {
    let route = path.split('?').next().unwrap_or(path);
    if route.starts_with("/api/fs/read/") { 16 << 20 }
    else if is_message_route(path) { MESSAGE_INLINE_LIMIT }
    else { 64 << 20 }
}

/// How long an idle kept-alive connection is reused: under the server's 60 s keep-alive and
/// typical reverse-proxy timeouts; [`call_idempotent`] retries a single stale-socket drop on
/// `GET`/`HEAD` against older 5 s servers or tight proxies.
pub(crate) const IDLE_REUSE: Duration = Duration::from_secs(30);

/// Idle-connection age cap for non-idempotent writes (`POST`/`PUT`/`PATCH`/`DELETE`), kept
/// strictly under legacy servers' 5 s `keepAliveTimeout` because writes are not retried on EOF.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const WRITE_IDLE_REUSE: Duration = Duration::from_secs(4);

#[cfg(not(target_arch = "wasm32"))]
fn is_stale_socket_error(err: &ureq::Error) -> bool {
    matches!(
        err,
        ureq::Error::Io(io)
            if matches!(
                io.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::BrokenPipe
                    | ErrorKind::ConnectionAborted
            )
    )
}

/// Sends a bodyless, idempotent `GET` or `HEAD` request, retrying at most once on a fresh socket
/// (`max_idle_age(Duration::ZERO)`) when the first attempt fails before response headers arrive
/// with a stale-socket I/O error and `timeout` still has remaining budget.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn call_idempotent(
    timeout: Option<Duration>,
    mut build: impl FnMut() -> ureq::RequestBuilder<ureq::typestate::WithoutBody>,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    call_idempotent_dyn(timeout, &mut build)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn call_idempotent_dyn(
    timeout: Option<Duration>,
    build: &mut dyn FnMut() -> ureq::RequestBuilder<ureq::typestate::WithoutBody>,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let deadline = timeout.map(|t| Instant::now() + t);
    match build().call() {
        Err(err) if is_stale_socket_error(&err) => {
            let remaining = match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(err);
                    }
                    Some(rem)
                }
                None => None,
            };
            let mut cfg = build().config().max_idle_age(Duration::ZERO);
            if let Some(rem) = remaining {
                cfg = cfg.timeout_global(Some(rem));
            }
            cfg.build().call()
        }
        other => other,
    }
}

/// Maximum idle kept-alive connections retained per [`Server`] agent (vs `ureq`'s `10` total /
/// `3` per host defaults). Each server targets a single host and streams events over a separate
/// SSE socket, so 4 idle sockets keep `PickerList::ALL` 4-way concurrent catalog bursts warm
/// without dropping 2 sockets after every burst (`~240 KiB` max idle rustls buffers per server).
#[cfg(not(target_arch = "wasm32"))]
const MAX_IDLE_CONNECTIONS_PER_SERVER: usize = 4;

/// Whether `base` names this machine, where no proxy belongs: a `HTTP_PROXY` set for the web
/// would otherwise send the local server's (and a tunnel's) requests away.
pub(crate) fn loopback(base: &str) -> bool {
    let authority = base.trim().split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map_or(authority, |(h, _)| h)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| if p.parse::<u16>().is_ok() { h } else { authority })
    };
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The agent a server's requests share (connections kept alive between them). A plain `http://`
/// base (the local server) reads no certificate store (`net_trust::agent_config_for`).
pub(crate) fn agent_for(base: &str) -> ureq::Agent {
    let config = net_trust::agent_config_for(base)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_idle_age(IDLE_REUSE);
    #[cfg(not(target_arch = "wasm32"))]
    let config = config
        .max_idle_connections(MAX_IDLE_CONNECTIONS_PER_SERVER)
        .max_idle_connections_per_host(MAX_IDLE_CONNECTIONS_PER_SERVER);
    let config = if loopback(base) { config.proxy(None) } else { config };
    net_trust::build_agent(config.build())
}

impl Server {
    /// The agent every request of this server shares, made on the first one: on a worker's
    /// thread, so an `https` server's first use reads the certificate store there, not where the
    /// server was named.
    pub(crate) fn agent(&self) -> std::borrow::Cow<'_, ureq::Agent> {
        let make = || {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(cfg) = &self.p2p { return super::p2p::p2p_agent(cfg, MAX_IDLE_CONNECTIONS_PER_SERVER); }
            agent_for(&self.base)
        };
        let (cached_base, agent) = self.agent.get_or_init(|| (self.base.clone(), make()));
        if *cached_base == self.base { std::borrow::Cow::Borrowed(agent) } else { std::borrow::Cow::Owned(make()) }
    }

    /// Approximate Rust-heap bytes retained by this server's lazily initialized HTTP agent
    /// metadata (`0` if already visited via `seen`).
    ///
    /// Reports only the live `OnceLock`, cached base-URL string, and `ureq::config::Config`
    /// allocations without charging flat per-connection guesses; live TLS transport buffers are
    /// tracked separately in `net_trust::estimated_pool_bytes()`.
    pub fn estimated_agent_bytes(&self, seen: &mut std::collections::HashSet<usize>) -> usize {
        if !seen.insert(std::sync::Arc::as_ptr(&self.agent) as usize) {
            return 0;
        }
        let base_cell = std::mem::size_of::<std::sync::OnceLock<(String, ureq::Agent)>>();
        #[cfg(not(target_arch = "wasm32"))]
        let base_cell = base_cell
            .saturating_add(self.transport.flight.estimated_bytes())
            .saturating_add(self.transport.etag.estimated_bytes());
        let Some((cached_base, _agent)) = self.agent.get() else {
            return base_cell;
        };
        let base = base_cell.saturating_add(cached_base.capacity());
        #[cfg(not(target_arch = "wasm32"))]
        {
            base.saturating_add(std::mem::size_of::<ureq::config::Config>())
        }
        #[cfg(target_arch = "wasm32")]
        {
            base
        }
    }

    /// Drops all cached conditional-`GET` `ETag` entries held by this connection pool.
    pub fn clear_etag_cache(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.transport.etag.clear();
    }

    /// Advances the native single-flight generation so subsequent `GET`s start fresh instead of
    /// joining requests started before a mutation, invalidation, or reconnect.
    pub fn invalidate_inflight_gets(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.transport.flight.bump_generation();
    }

    /// One request: `body` sent as JSON when there is one, `timeout` for the whole exchange.
    pub(crate) async fn exchange(&self, method: &'static str, path: &str, body: Option<&[u8]>, timeout: Option<Duration>, headers: &[(&str, &str)]) -> Result<Answer, WireError> {
        #[cfg(not(target_arch = "wasm32"))] { self.exchange_with_limit_sync(method, path, body, timeout, headers, inline_limit(path)) }
        #[cfg(target_arch = "wasm32")] { self.exchange_with_limit_boxed(method, path, body, timeout, headers, inline_limit(path)).await }
    }

    pub(crate) async fn exchange_with_limit(&self, method: &'static str, path: &str, body: Option<&[u8]>, timeout: Option<Duration>, headers: &[(&str, &str)], limit: u64) -> Result<Answer, WireError> {
        #[cfg(not(target_arch = "wasm32"))] { self.exchange_with_limit_sync(method, path, body, timeout, headers, limit) }
        #[cfg(target_arch = "wasm32")] { self.exchange_with_limit_boxed(method, path, body, timeout, headers, limit).await }
    }

    /// Outlined `wasm32` exchange collapsing all 7 HTTP-method arms into one `SendFuture` `.await`
    /// so callers embed a single `BoxFuture` and drop `url`, agent, body, and headers before suspension.
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    fn exchange_with_limit_boxed<'a>(&'a self, method: &'static str, path: &'a str, body: Option<&'a [u8]>, timeout: Option<Duration>, headers: &'a [(&'a str, &'a str)], limit: u64) -> BoxFuture<'a, Result<Answer, WireError>> {
        Box::pin(async move {
            let url = self.endpoint_url(path);
            let send = self.start_wasm_exchange(method, &url, body, timeout, headers, limit);
            drop(url);
            self.finish_wasm_exchange(method, path, send.await, limit)
        })
    }

    #[cfg(target_arch = "wasm32")] #[inline(never)]
    fn start_wasm_exchange(&self, method: &'static str, url: &str, body: Option<&[u8]>, timeout: Option<Duration>, headers: &[(&str, &str)], limit: u64) -> ureq::SendFuture {
        let a = self.agent();
        match (method, body) {
            ("GET", _) => self.dress_with_limit(a.get(url), headers, timeout, limit).call_async(),
            ("HEAD", _) => self.dress_with_limit(a.head(url), headers, timeout, limit).call_async(),
            ("DELETE", None) => self.dress_with_limit(a.delete(url), headers, timeout, limit).call_async(),
            ("DELETE", Some(b)) => self.dress_with_limit(a.delete(url).force_send_body(), headers, timeout, limit).header("Content-Type", "application/json").send_async(b),
            ("PATCH", b) => self.dress_with_limit(a.patch(url), headers, timeout, limit).header("Content-Type", "application/json").send_async(b.unwrap_or(&b"{}"[..])),
            ("PUT", b) => self.dress_with_limit(a.put(url), headers, timeout, limit).header("Content-Type", "application/json").send_async(b.unwrap_or(&b"{}"[..])),
            (_, b) => self.dress_with_limit(a.post(url), headers, timeout, limit).header("Content-Type", "application/json").send_async(b.unwrap_or(&b"{}"[..])),
        }
    }

    #[cfg(target_arch = "wasm32")] #[inline(never)]
    fn finish_wasm_exchange(&self, method: &'static str, path: &str, sent: Result<ureq::Response, ureq::Error>, limit: u64) -> Result<Answer, WireError> {
        let fail = |kind| WireError::new(method, path, kind);
        let mut resp = sent.map_err(|e| fail(transport(e)))?;
        let first_byte = Instant::now();
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let (status, content_type, location) = (resp.status().as_u16(), header("content-type").unwrap_or_default(), header("location"));
        let www_authenticate = matches!(status, 401 | 403)
            .then(|| header("www-authenticate"))
            .flatten();
        let retry_after = Answer::parse_retry_after(resp.headers());
        // An error's body is only its explanation: a little of it is enough.
        let length = header("content-length").and_then(|s| s.parse::<u64>().ok());
        let has_content_encoding = header("content-encoding").is_some();
        let body = if method == "HEAD" {
            Vec::new()
        } else if status >= 300 {
            let (mut bytes, _) = resp.into_body().into_parts();
            bytes.truncate(64 << 10);
            bytes
        } else if is_message_route(path) && is_json(&content_type) {
            // An indefinite or large page may be a single enormous tool text string. Probe up to
            // the inline tool text budget first so giant text outputs still refuse early into
            // PartialOutput without buffering the whole page, while inline screenshot payloads
            // proceed cleanly up to `limit`.
            let declared_large = length.is_some_and(|n| n > limit);
            let probe_budget = (2 << 20) + (64 << 10);
            let probe = match length {
                Some(n) if n <= limit && n <= probe_budget && !has_content_encoding => limit,
                Some(n) if n > limit => 8 << 10,
                _ => probe_budget,
            };
            // Move `ureq_web::Body`'s owned `Vec<u8>` directly without wrapping in `Cursor`
            // and copying into a second doubling buffer (`-8-16 MB` Wasm peak on `/message`).
            let (bytes, exceeded) = resp.into_body().into_parts();
            let probe_len = usize::try_from(probe).unwrap_or(usize::MAX).min(bytes.len());
            if (probe_len as u64 == probe || declared_large || exceeded.is_some())
                && let Some(kind) = super::output_head::partial(&bytes[..probe_len])
                && (declared_large || exceeded.is_some() || matches!(kind, WireKind::PartialOutput { at_least, .. } if at_least > 2 << 20))
            {
                return Err(fail(kind));
            }
            if declared_large {
                return Err(fail(WireKind::TooLarge { limit, length }));
            }
            if let Some(exceeded_limit) = exceeded {
                return Err(fail(
                    super::output_head::partial(&bytes)
                        .unwrap_or(WireKind::TooLarge { limit: exceeded_limit.min(limit), length }),
                ));
            }
            if bytes.len() as u64 > limit {
                return Err(fail(
                    super::output_head::partial(&bytes)
                        .unwrap_or(WireKind::TooLarge { limit, length: None }),
                ));
            }
            bytes
        } else {
            if length.is_some_and(|n| n > limit) {
                return Err(fail(WireKind::TooLarge { limit, length }));
            }
            resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| fail(transport(e)))?
        };
        if matches!(status, 401 | 403)
            && super::web::handle_auth_response(
                self,
                super::web::AuthResponse {
                    status,
                    from_info: path == "/api/info",
                    redirected: false,
                    content_type: &content_type,
                    www_authenticate: www_authenticate.as_deref(),
                    body: if method == "HEAD" {
                        super::web::AuthBody::Head
                    } else {
                        super::web::AuthBody::Bytes(&body)
                    },
                },
            )
        {
            return Err(fail(WireKind::Redirected { status, location }));
        }
        if status == 429 && body.is_empty() && let Some(delay) = retry_after {
            let secs = delay.as_secs().max(1);
            return Ok(Answer {
                status,
                content_type: "text/plain".to_owned(),
                location,
                body: AnswerBody::Owned(format!("Rate limited; retry after {secs}s").into_bytes()),
                first_byte,
            });
        }
        Ok(Answer { status, content_type, location, body: AnswerBody::Owned(body), first_byte })
    }

    /// Reads a session message page with optional `media:` ref negotiation (`explicit_open`) and
    /// optional elevated single-message body budget (`single_message`) for messages packed with
    /// inline screenshot results. Speculative background prefetches pass `explicit_open = false`
    /// so unvisited server locations are never initialized as a side effect of a read.
    pub async fn read_message_page(
        &self,
        path: &str,
        explicit_open: bool,
        single_message: bool,
    ) -> Result<(crate::model::WireMessagePage, crate::client::ReadTiming), WireError> {
        let timeout = if single_message { Duration::from_secs(60) } else { Duration::from_secs(30) };
        self.read_message_page_within(path, explicit_open, single_message, timeout).await
    }

    pub async fn read_early_message_page(&self, path: &str) -> Result<crate::model::WireMessagePage, WireError> {
        self.read_message_page_within(path, true, false, Duration::from_secs(15)).await.map(|(page, _)| page)
    }

    async fn read_message_page_within(&self, path: &str, explicit_open: bool, single_message: bool, timeout: Duration) -> MessagePageResult {
        #[cfg(not(target_arch = "wasm32"))] { self.read_message_page_sync(path, explicit_open, single_message, timeout) }
        #[cfg(target_arch = "wasm32")] { self.read_message_page_boxed(path, explicit_open, single_message, timeout).await }
    }
    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    fn read_message_page_sync(&self, path: &str, explicit_open: bool, single_message: bool, timeout: Duration) -> MessagePageResult {
        let caps;
        let headers: &[(&str, &str)] = if self.media_refs || explicit_open { caps = [("X-OpenCode-Capabilities", crate::client::MEDIA_CAPABILITY)]; &caps } else { &[] };
        let limit = if single_message { SINGLE_MESSAGE_INLINE_LIMIT } else { MESSAGE_INLINE_LIMIT };
        decode_message_page(path, self.exchange_with_limit_sync("GET", path, None, Some(timeout), headers, limit)?)
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    fn read_message_page_boxed<'a>(&'a self, path: &'a str, explicit_open: bool, single_message: bool, timeout: Duration) -> BoxFuture<'a, MessagePageResult> {
        Box::pin(async move {
            let caps;
            let headers: &[(&str, &str)] = if self.media_refs || explicit_open { caps = [("X-OpenCode-Capabilities", crate::client::MEDIA_CAPABILITY)]; &caps } else { &[] };
            let limit = if single_message { SINGLE_MESSAGE_INLINE_LIMIT } else { MESSAGE_INLINE_LIMIT };
            decode_message_page(path, self.exchange_with_limit_boxed("GET", path, None, Some(timeout), headers, limit).await?)
        })
    }

    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    pub(crate) fn get_json_sync(&self, path: &str, capabilities: Option<&str>, timeout: Duration) -> Result<(Value, crate::client::ReadTiming), WireError> {
        let caps;
        let headers: &[(&str, &str)] = match capabilities { Some(c) => { caps = [("X-OpenCode-Capabilities", c)]; &caps } None => &[] };
        decode_get_json(path, self.exchange_with_limit_sync("GET", path, None, Some(timeout), headers, inline_limit(path))?)
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    pub(crate) fn get_json_boxed<'a>(&'a self, path: &'a str, capabilities: Option<&'a str>, timeout: Duration) -> BoxFuture<'a, Result<(Value, crate::client::ReadTiming), WireError>> {
        Box::pin(async move {
            let caps;
            let headers: &[(&str, &str)] = match capabilities { Some(c) => { caps = [("X-OpenCode-Capabilities", c)]; &caps } None => &[] };
            decode_get_json(path, self.exchange_with_limit_boxed("GET", path, None, Some(timeout), headers, inline_limit(path)).await?)
        })
    }

    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    pub(crate) fn write_raw_sync(&self, method: &'static str, path: &str, body: Option<&[u8]>, timeout: Option<Duration>) -> Result<Value, WireError> {
        Ok(self.exchange_with_limit_sync(method, path, body, timeout, &[], inline_limit(path))?.json(method, path)?.0)
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    pub(crate) fn write_raw_boxed<'a>(&'a self, method: &'static str, path: &'a str, body: Option<Vec<u8>>, timeout: Option<Duration>) -> BoxFuture<'a, Result<Value, WireError>> {
        Box::pin(async move { Ok(self.exchange_with_limit_boxed(method, path, body.as_deref(), timeout, &[], inline_limit(path)).await?.json(method, path)?.0) })
    }

    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    pub(crate) fn write_json_sync(&self, method: &'static str, path: &str, body: Option<Value>, timeout: Duration) -> Result<Value, WireError> {
        let bytes = body.map(|b| b.to_string().into_bytes());
        self.write_raw_sync(method, path, bytes.as_deref(), Some(timeout))
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    pub(crate) fn write_json_boxed<'a>(&'a self, method: &'static str, path: &'a str, body: Option<Value>, timeout: Duration) -> BoxFuture<'a, Result<Value, WireError>> {
        Box::pin(async move {
            let bytes = body.map(|b| b.to_string().into_bytes());
            Ok(self.exchange_with_limit_boxed(method, path, bytes.as_deref(), Some(timeout), &[], inline_limit(path)).await?.json(method, path)?.0)
        })
    }

    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    pub(crate) fn get_ready_answer_sync(&self, path: &str, timeout: Duration) -> Result<Answer, WireError> {
        let limit = inline_limit(path);
        let attempt = || self.exchange_with_limit_sync("GET", path, None, Some(timeout), &[], limit).and_then(|a| match a.refusal("GET", path) { Some(e) => Err(e), None => Ok(a) });
        let mut wait = Duration::from_millis(250);
        for _ in 0..5 {
            match attempt() { Err(e) if e.status() == Some(503) => rune_core::task::sleep(wait), done => return done }
            wait *= 2;
        }
        attempt()
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    pub(crate) fn get_ready_answer_boxed<'a>(&'a self, path: &'a str, timeout: Duration) -> BoxFuture<'a, Result<Answer, WireError>> {
        Box::pin(async move {
            self.ready(|| async {
                let answer = self.exchange_with_limit_boxed("GET", path, None, Some(timeout), &[], inline_limit(path)).await?;
                match answer.refusal("GET", path) { Some(e) => Err(e), None => Ok(answer) }
            }).await
        })
    }

    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    fn fetch_json_body_sync(&self, path: &str, timeout: Duration) -> Result<PreparedJson, WireError> {
        self.exchange_with_limit_sync("GET", path, None, Some(timeout), &[], inline_limit(path))?.prepare_json_body("GET", path)
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    fn fetch_json_body_boxed<'a>(&'a self, path: &'a str, timeout: Duration) -> BoxFuture<'a, Result<PreparedJson, WireError>> {
        Box::pin(async move { self.exchange_with_limit_boxed("GET", path, None, Some(timeout), &[], inline_limit(path)).await?.prepare_json_body("GET", path) })
    }
    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    fn fetch_ready_json_body_sync(&self, path: &str, timeout: Duration) -> Result<PreparedJson, WireError> {
        self.get_ready_answer_sync(path, timeout)?.prepare_json_body("GET", path)
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    fn fetch_ready_json_body_boxed<'a>(&'a self, path: &'a str, timeout: Duration) -> BoxFuture<'a, Result<PreparedJson, WireError>> {
        Box::pin(async move { self.get_ready_answer_boxed(path, timeout).await?.prepare_json_body("GET", path) })
    }

    /// `GET path` of OpenCode's JSON within `timeout`.
    pub async fn get_within(&self, path: &str, timeout: Duration) -> Result<Value, WireError> {
        self.get_json(path, None, timeout).await.map(|(v, _)| v)
    }

    /// `GET path` of OpenCode's JSON within `timeout`, streaming raw response bytes directly into
    /// `decode` without building an intermediate `serde_json::Value` DOM (preserving `204` / empty
    /// JSON defaults, strict `Content-Type` validation, and HTTP status reporting on error).
    pub async fn get_json_within_with<T: Default>(
        &self,
        path: &str,
        timeout: Duration,
        decode: impl FnOnce(&[u8]) -> Result<T, String>,
    ) -> Result<T, WireError> {
        #[cfg(not(target_arch = "wasm32"))] let prepared = self.fetch_json_body_sync(path, timeout)?;
        #[cfg(target_arch = "wasm32")] let prepared = self.fetch_json_body_boxed(path, timeout).await?;
        finish_json_body(prepared, "GET", path, |body| decode(&body)).map(|(v, _, _)| v)
    }

    /// `GET path` of OpenCode's JSON with the default 15 s timeout, streaming raw response bytes
    /// directly into `decode` without building an intermediate `serde_json::Value` DOM.
    pub async fn get_json_with<T: Default>(
        &self,
        path: &str,
        decode: impl FnOnce(&[u8]) -> Result<T, String>,
    ) -> Result<T, WireError> {
        self.get_json_within_with(path, Duration::from_secs(15), decode).await
    }

    /// `GET path` of OpenCode's JSON, waiting out startup `503` responses with [`Self::get_ready`]'s
    /// backoff (0.25, 0.5, 1, 2, and 4 s; 15 s timeout per attempt) and streaming raw response
    /// bytes directly into `decode` without building an intermediate `serde_json::Value` DOM.
    /// Off the app's thread only.
    pub async fn get_ready_json_with<T: Default>(
        &self,
        path: &str,
        mut decode: impl FnMut(&[u8]) -> Result<T, String>,
    ) -> Result<T, WireError> {
        // Retry on 503 before calling `decode` so the retry closure stays non-lending.
        #[cfg(not(target_arch = "wasm32"))] let prepared = self.fetch_ready_json_body_sync(path, Duration::from_secs(15))?;
        #[cfg(target_arch = "wasm32")] let prepared = self.fetch_ready_json_body_boxed(path, Duration::from_secs(15)).await?;
        finish_json_body(prepared, "GET", path, |body| decode(&body)).map(|(v, _, _)| v)
    }

    /// Non-speculative message/inbox read for an explicitly opened session: always attaches
    /// `X-OpenCode-Capabilities: experimental-media-uri` so the server may return `media:<hash>`
    /// refs instead of multi-megabyte inline payloads (`packages/client/src/solid/data.ts`,
    /// matching `read_message_page(..., explicit_open = true, ...)`).
    pub async fn read_media_refs(&self, path: &str) -> Result<Value, WireError> {
        self.read_media_refs_within(path, Duration::from_secs(15)).await
    }

    /// Like [`Server::read_media_refs`], waiting up to `timeout` for the answer.
    pub async fn read_media_refs_within(&self, path: &str, timeout: Duration) -> Result<Value, WireError> {
        self.get_json(path, Some(crate::client::MEDIA_CAPABILITY), timeout).await.map(|(v, _)| v)
    }

    /// Reads a session message page with inline payloads (no `media:` ref capability header) for
    /// self-contained session exports; raises the body budget to `SINGLE_MESSAGE_INLINE_LIMIT`
    /// when `single_message` is true.
    pub(crate) async fn read_inline_page(&self, path: &str, single_message: bool) -> Result<Value, WireError> {
        let limit = if single_message { SINGLE_MESSAGE_INLINE_LIMIT } else { MESSAGE_INLINE_LIMIT };
        self.exchange_with_limit("GET", path, None, Some(Duration::from_secs(60)), &[], limit).await?
            .json("GET", path)
            .map(|(v, _, _)| v)
    }

    #[cfg(not(target_arch = "wasm32"))] #[inline(never)]
    pub(crate) fn get_bytes_sync(&self, path: &str, timeout: Duration, limit: Option<u64>) -> Result<Vec<u8>, WireError> {
        self.exchange_with_limit_sync("GET", path, None, Some(timeout), &[], limit.unwrap_or_else(|| inline_limit(path)))?.bytes("GET", path)
    }
    #[cfg(target_arch = "wasm32")] #[inline(never)]
    pub(crate) fn get_bytes_boxed<'a>(&'a self, path: &'a str, timeout: Duration, limit: Option<u64>) -> BoxFuture<'a, Result<Vec<u8>, WireError>> {
        Box::pin(async move { self.exchange_with_limit_boxed("GET", path, None, Some(timeout), &[], limit.unwrap_or_else(|| inline_limit(path))).await?.bytes("GET", path) })
    }

    /// Raw bytes from `path` up to `limit` bytes (for explicit binary viewers such as PDF and
    /// Office documents whose payloads exceed the 16 MiB inline `/api/fs/read/` cap).
    pub async fn get_bytes_with_limit(&self, path: &str, limit: u64) -> Result<Vec<u8>, WireError> {
        let timeout = if limit > (64 << 20) { Duration::from_secs(300) } else { Duration::from_secs(60) };
        #[cfg(not(target_arch = "wasm32"))] { self.get_bytes_sync(path, timeout, Some(limit)) }
        #[cfg(target_arch = "wasm32")] { self.get_bytes_boxed(path, timeout, Some(limit)).await }
    }

    pub(crate) fn dress<B>(&self, mut req: ureq::RequestBuilder<B>, headers: &[(&str, &str)], timeout: Option<Duration>) -> ureq::RequestBuilder<B> {
        if let Some(a) = &self.auth {
            req = req.header("Authorization", a);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let (mut has_range, mut has_accept_encoding) = (false, false);
        for (k, v) in headers {
            #[cfg(not(target_arch = "wasm32"))]
            {
                has_range |= k.eq_ignore_ascii_case("range");
                has_accept_encoding |= k.eq_ignore_ascii_case("accept-encoding");
            }
            req = req.header(*k, *v);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !has_accept_encoding {
            if has_range {
                req = req.header("Accept-Encoding", "identity");
            } else if self.remote_files && req.method_ref() != Some(&ureq::http::Method::HEAD) {
                // `net_trust`'s `GzipMiddleware` skips adding `Accept-Encoding: gzip` on loopback
                // hosts, which hides SSH-tunneled servers; it still decompresses gzip replies.
                req = req.header("Accept-Encoding", "gzip");
            }
        }
        // Avoid allocating a request-level config when no timeout override is requested so
        // `RustlsConnector`'s agent-level `OnceLock` cache populates on the first HTTPS call.
        match timeout {
            Some(t) => req.config().timeout_global(Some(t)).build(),
            None => req,
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn dress_with_limit<B>(&self, mut req: ureq::RequestBuilder<B>, headers: &[(&str, &str)], timeout: Option<Duration>, limit: u64) -> ureq::RequestBuilder<B> {
        if let Some(a) = &self.auth {
            req = req.header("Authorization", a);
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let cfg = req.config().max_body_bytes(limit);
        match timeout {
            Some(t) => cfg.timeout_global(Some(t)).build(),
            None => cfg.build(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn dress_with_limit<B>(&self, req: ureq::RequestBuilder<B>, headers: &[(&str, &str)], timeout: Option<Duration>, _limit: u64) -> ureq::RequestBuilder<B> {
        self.dress(req, headers, timeout)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn dress_write<B>(&self, req: ureq::RequestBuilder<B>, headers: &[(&str, &str)], timeout: Option<Duration>) -> ureq::RequestBuilder<B> {
        let mut cfg = self.dress(req, headers, None).config().max_idle_age(WRITE_IDLE_REUSE);
        if let Some(t) = timeout {
            cfg = cfg.timeout_global(Some(t));
        }
        cfg.build()
    }
}

impl Answer {
    /// Parses the RFC 9110 `Retry-After` response header (delta-seconds or HTTP-date), if present.
    pub(crate) fn parse_retry_after(headers: &ureq::http::HeaderMap) -> Option<Duration> {
        headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after)
    }

    /// A redirect or an error status as the error it is; `None` for a 2xx.
    #[inline(never)]
    fn refusal(&self, method: &'static str, path: &str) -> Option<WireError> {
        let mut session_not_found = false;
        let kind = match self.status {
            200..=299 => return None,
            300..=399 => WireKind::Redirected { status: self.status, location: self.location.clone() },
            400.. => {
                let (tag, message, is_snf) = explanation(&self.content_type, &self.body);
                session_not_found = self.status == 404 && is_snf;
                WireKind::Status { status: self.status, tag, message }
            }
            _ => WireKind::NotOpenCode { status: self.status, what: "an informational answer".into() },
        };
        let mut err = WireError::new(method, path, kind);
        err.set_session_not_found(session_not_found);
        Some(err)
    }

    /// Decodes a 2xx JSON body directly with `decode` (or `T::default()` on empty `204` / empty JSON).
    pub(crate) fn decode_json<T: Default>(
        self,
        method: &'static str,
        path: &str,
        decode: impl FnOnce(&[u8]) -> Result<T, serde_json::Error>,
    ) -> Result<(T, usize, Instant), WireError> {
        self.decode_json_with(method, path, |body| decode(body).map_err(|e| e.to_string()))
    }

    /// Decodes a 2xx JSON body directly with `decode` returning a parse-failure detail string (or
    /// `T::default()` on empty `204` / empty JSON), preserving `is_json` validation and exact HTTP
    /// status reporting.
    pub(crate) fn decode_json_with<T: Default>(
        self,
        method: &'static str,
        path: &str,
        decode: impl FnOnce(&[u8]) -> Result<T, String>,
    ) -> Result<(T, usize, Instant), WireError> {
        self.decode_json_body(method, path, |body| decode(&body))
    }

    #[inline(never)]
    fn prepare_json_body(self, method: &'static str, path: &str) -> Result<PreparedJson, WireError> {
        if let Some(e) = self.refusal(method, path) { return Err(e); }
        let parsing = Instant::now();
        let json = is_json(&self.content_type);
        if self.body.is_empty() && (self.status == 204 || json) { return Ok(PreparedJson::Empty(parsing)); }
        if !json {
            return Err(WireError::new(method, path, WireKind::NotOpenCode { status: self.status, what: kind_of(&self.content_type, self.body.is_empty()) }));
        }
        Ok(PreparedJson::Body { status: self.status, body: self.body, parsing })
    }

    fn decode_json_body<T: Default>(self, method: &'static str, path: &str, decode: impl FnOnce(AnswerBody) -> Result<T, String>) -> Result<(T, usize, Instant), WireError> {
        finish_json_body(self.prepare_json_body(method, path)?, method, path, decode)
    }

    /// OpenCode's JSON: a 2xx with a JSON body, or `Value::Null` for its empty answers (`204`).
    #[inline(never)]
    pub fn json(self, method: &'static str, path: &str) -> Result<(Value, usize, Instant), WireError> {
        self.decode_json(method, path, crate::json::from_slice)
    }

    /// A file's bytes as OpenCode serves them (`/api/fs/read`, `/api/experimental/media`). OpenCode
    /// never serves raw bytes as a web page (it sends HTML as `text/plain`), so `text/html` or no
    /// type at all is someone else's page.
    #[inline(never)]
    pub fn bytes(self, method: &'static str, path: &str) -> Result<Vec<u8>, WireError> {
        if let Some(e) = self.refusal(method, path) {
            return Err(e);
        }
        if self.status != 200 {
            return Err(WireError::new(
                method,
                path,
                WireKind::NotOpenCode {
                    status: self.status,
                    what: super::downloads::unexpected_download_status(self.status),
                },
            ));
        }
        let t = self.content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if t.is_empty() || t == "text/html" {
            return Err(WireError::new(method, path, WireKind::NotOpenCode { status: self.status, what: kind_of(&self.content_type, self.body.is_empty()) }));
        }
        Ok(self.body.into_vec())
    }
}

type MessagePageResult = Result<(crate::model::WireMessagePage, crate::client::ReadTiming), WireError>;

enum PreparedJson { Empty(Instant), Body { status: u16, body: AnswerBody, parsing: Instant } }

#[cold] #[inline(never)]
fn json_parse_error(method: &'static str, path: &str, status: u16, err: String) -> WireError {
    WireError::new(method, path, WireKind::NotOpenCode { status, what: format!("JSON that doesn't parse ({err})") })
}

fn finish_json_body<T: Default>(prepared: PreparedJson, method: &'static str, path: &str, decode: impl FnOnce(AnswerBody) -> Result<T, String>) -> Result<(T, usize, Instant), WireError> {
    match prepared {
        PreparedJson::Empty(parsing) => Ok((T::default(), 0, parsing)),
        PreparedJson::Body { status, body, parsing } => {
            let len = body.len();
            let value = decode(body).map_err(|e| json_parse_error(method, path, status, e))?;
            Ok((value, len, parsing))
        }
    }
}

fn decode_get_json(path: &str, answer: Answer) -> Result<(Value, crate::client::ReadTiming), WireError> {
    let first_byte = answer.first_byte;
    let (value, bytes, parsing) = answer.json("GET", path)?;
    Ok((value, crate::client::ReadTiming { first_byte, bytes, parsing }))
}

#[inline(never)]
fn decode_message_page(path: &str, answer: Answer) -> MessagePageResult {
    let first_byte = answer.first_byte;
    let (page, bytes, parsing) = answer.decode_json_body("GET", path, |body| {
        #[cfg(not(target_arch = "wasm32"))]
        if body.len() >= crate::model::WIRE_PAGE_PARALLEL_MIN_BYTES {
            let mut body = body;
            let shared = body.share();
            drop(body);
            return crate::model::parse_wire_page_shared(shared).map_err(|e| e.to_string());
        }
        crate::model::parse_wire_page(&body).map_err(|e| e.to_string())
    })?;
    Ok((page, crate::client::ReadTiming { first_byte, bytes, parsing }))
}

/// What an answer that isn't OpenCode's was, in words.
pub(crate) fn kind_of(content_type: &str, empty: bool) -> String {
    match content_type.split(';').next().map(str::trim).unwrap_or("") {
        "" if empty => "an empty answer".to_owned(),
        "" => "an answer with no content type".to_owned(),
        t if t.eq_ignore_ascii_case("text/html") => "a web page (text/html)".to_owned(),
        t => format!("an answer of type {t}"),
    }
}
