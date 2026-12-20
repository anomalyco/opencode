//! Every request a [`Server`] makes, and what counts as OpenCode's answer to it. A redirect is
//! never followed (OpenCode's API never sends one, so it's a captive portal or a proxy talking),
//! an error status is read rather than thrown (OpenCode's explanation is in its body), and an
//! answer only counts when it has the type OpenCode gives it: JSON for its API, a download for a
//! file's bytes. Anything else is a [`WireError`] that says what answered instead.

#[cfg(not(target_arch = "wasm32"))]
use std::io::{ErrorKind, Read};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::time::Duration;

use rune_core::time::Instant;
use serde_json::Value;

use super::Server;
use crate::wire_error::{WireError, WireKind, explanation, is_json, parse_retry_after, transport};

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
        let (cached_base, agent) = self.agent.get_or_init(|| (self.base.clone(), agent_for(&self.base)));
        if *cached_base == self.base {
            std::borrow::Cow::Borrowed(agent)
        } else {
            // Defensive fallback if an external embedder mutated `pub base` after construction.
            std::borrow::Cow::Owned(agent_for(&self.base))
        }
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
        self.exchange_with_limit(method, path, body, timeout, headers, inline_limit(path)).await
    }

    pub(crate) async fn exchange_with_limit(&self, method: &'static str, path: &str, body: Option<&[u8]>, timeout: Option<Duration>, headers: &[(&str, &str)], limit: u64) -> Result<Answer, WireError> {
        let url = self.endpoint_url(path);
        #[cfg(not(target_arch = "wasm32"))]
        {
            if method == "GET" && body.is_none() && let Some(req_key) = super::flight::RequestKey::build(&url, headers, self.auth.as_deref()) {
                return self.exchange_get_singleflight(path, &url, timeout, headers, limit, req_key).await;
            }
            let is_write = !matches!(method, "GET" | "HEAD");
            if is_write {
                self.transport.flight.bump_generation();
            }
            let result = self.exchange_once(method, path, &url, body, timeout, headers, limit, None).await;
            if is_write {
                self.transport.flight.bump_generation();
            }
            return result;
        }
        #[cfg(target_arch = "wasm32")]
        self.exchange_once(method, path, &url, body, timeout, headers, limit).await
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn exchange_get_singleflight(&self, path: &str, url: &str, timeout: Option<Duration>, headers: &[(&str, &str)], limit: u64, req_key: super::flight::RequestKey) -> Result<Answer, WireError> {
        let started = Instant::now();
        let cache_key = super::etag_cache::is_cacheable_path(path).then(|| req_key.clone());
        let key = super::flight::FlightKey::from_request(req_key, limit);
        match self.transport.flight.enter(key) {
            super::flight::Enter::Lead(guard) => {
                let mut result = self.exchange_get_cached(path, url, timeout, headers, limit, cache_key.as_ref()).await;
                guard.finish(result.as_mut().ok().filter(|a| (200..300).contains(&a.status)));
                result
            }
            super::flight::Enter::Wait(slot) => match slot.wait(timeout) {
                super::flight::WaitOutcome::Answer(answer) => Ok(answer),
                super::flight::WaitOutcome::TimedOut => Err(WireError::new("GET", path, WireKind::TimedOut)),
                super::flight::WaitOutcome::Retry => {
                    let remaining = timeout.map(|t| t.saturating_sub(started.elapsed()));
                    if remaining == Some(Duration::ZERO) {
                        return Err(WireError::new("GET", path, WireKind::TimedOut));
                    }
                    self.exchange_get_cached(path, url, remaining, headers, limit, cache_key.as_ref()).await
                }
            },
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn exchange_get_cached(&self, path: &str, url: &str, timeout: Option<Duration>, headers: &[(&str, &str)], limit: u64, cache_key: Option<&super::flight::RequestKey>) -> Result<Answer, WireError> {
        let started = Instant::now();
        let cached_etag = cache_key.and_then(|k| self.transport.etag.etag_for(k, limit));
        let answer = if let Some(ref etag) = cached_etag {
            let mut extra = Vec::with_capacity(headers.len() + 1);
            extra.extend_from_slice(headers);
            extra.push(("If-None-Match", etag.as_str()));
            self.exchange_once("GET", path, url, None, timeout, &extra, limit, cache_key.map(|k| (k, Some(etag.as_str())))).await?
        } else {
            self.exchange_once("GET", path, url, None, timeout, headers, limit, cache_key.map(|k| (k, None))).await?
        };
        if answer.status == 304 && cached_etag.is_some() {
            let remaining = timeout.map(|t| t.saturating_sub(started.elapsed()));
            if remaining == Some(Duration::ZERO) {
                return Err(WireError::new("GET", path, WireKind::TimedOut));
            }
            return self.exchange_once("GET", path, url, None, remaining, headers, limit, cache_key.map(|k| (k, None))).await;
        }
        Ok(answer)
    }

    #[allow(clippy::too_many_arguments)]
    async fn exchange_once(&self, method: &'static str, path: &str, url: &str, body: Option<&[u8]>, timeout: Option<Duration>, headers: &[(&str, &str)], limit: u64, #[cfg(not(target_arch = "wasm32"))] cache: Option<(&super::flight::RequestKey, Option<&str>)>) -> Result<Answer, WireError> {
        let fail = |kind| WireError::new(method, path, kind);
        let a = self.agent();
        #[cfg(not(target_arch = "wasm32"))]
        let sent = match (method, body) {
            ("GET", _) => call_idempotent(timeout, || {
                self.dress_with_limit(a.get(url), headers, timeout, limit)
            }),
            ("HEAD", _) => call_idempotent(timeout, || {
                self.dress_with_limit(a.head(url), headers, timeout, limit)
            }),
            ("DELETE", None) => self.dress_write(a.delete(url), headers, timeout).call(),
            ("DELETE", Some(b)) => self.dress_write(a.delete(url).force_send_body(), headers, timeout).header("Content-Type", "application/json").send(b),
            ("PATCH", b) => self.dress_write(a.patch(url), headers, timeout).header("Content-Type", "application/json").send(b.unwrap_or(&b"{}"[..])),
            ("PUT", b) => self.dress_write(a.put(url), headers, timeout).header("Content-Type", "application/json").send(b.unwrap_or(&b"{}"[..])),
            (_, b) => self.dress_write(a.post(url), headers, timeout).header("Content-Type", "application/json").send(b.unwrap_or(&b"{}"[..])),
        };
        #[cfg(target_arch = "wasm32")]
        let sent = match (method, body) {
            ("GET", _) => self.dress_with_limit(a.get(url), headers, timeout, limit).call_async().await,
            ("HEAD", _) => self.dress_with_limit(a.head(url), headers, timeout, limit).call_async().await,
            ("DELETE", None) => self.dress_with_limit(a.delete(url), headers, timeout, limit).call_async().await,
            ("DELETE", Some(b)) => self.dress_with_limit(a.delete(url).force_send_body(), headers, timeout, limit).header("Content-Type", "application/json").send_async(b).await,
            ("PATCH", b) => self.dress_with_limit(a.patch(url), headers, timeout, limit).header("Content-Type", "application/json").send_async(b.unwrap_or(&b"{}"[..])).await,
            ("PUT", b) => self.dress_with_limit(a.put(url), headers, timeout, limit).header("Content-Type", "application/json").send_async(b.unwrap_or(&b"{}"[..])).await,
            (_, b) => self.dress_with_limit(a.post(url), headers, timeout, limit).header("Content-Type", "application/json").send_async(b.unwrap_or(&b"{}"[..])).await,
        };
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut resp = sent.map_err(|e| fail(transport(e)))?;
        let first_byte = Instant::now();
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let (status, content_type, location) = (resp.status().as_u16(), header("content-type").unwrap_or_default(), header("location"));
        #[cfg(target_arch = "wasm32")]
        let www_authenticate = matches!(status, 401 | 403)
            .then(|| header("www-authenticate"))
            .flatten();
        let retry_after = Answer::parse_retry_after(resp.headers());
        #[cfg(not(target_arch = "wasm32"))]
        let resp_etag = (cache.is_some() && matches!(status, 200 | 304)).then(|| header("etag")).flatten();
        #[cfg(not(target_arch = "wasm32"))]
        let no_store = cache.is_some()
            && resp.headers().get_all("cache-control").iter().filter_map(|v| v.to_str().ok()).any(super::etag_cache::has_no_store);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((key, sent_etag)) = cache {
            if no_store {
                self.transport.etag.remove(key);
                if status == 304 && sent_etag.is_some() {
                    return Ok(Answer { status: 304, content_type, location, body: AnswerBody::default(), first_byte });
                }
            } else if status == 304 && let Some(sent_etag) = sent_etag {
                if let Some((cached_ct, cached_body)) = self.transport.etag.hydrate_if_matching(key, sent_etag, limit, resp_etag.as_deref()) {
                    return Ok(Answer { status: 200, content_type: cached_ct, location: None, body: cached_body.into(), first_byte });
                }
                return Ok(Answer { status: 304, content_type, location, body: AnswerBody::default(), first_byte });
            }
        }
        // An error's body is only its explanation: a little of it is enough.
        let length = header("content-length").and_then(|s| s.parse::<u64>().ok());
        let has_content_encoding = header("content-encoding").is_some();
        let body = if method == "HEAD" {
            Vec::new()
        } else if status >= 300 {
            #[cfg(target_arch = "wasm32")]
            {
                let (mut bytes, _) = resp.into_body().into_parts();
                bytes.truncate(64 << 10);
                bytes
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let mut bytes = Vec::new();
                // The status remains authoritative even if its explanation is oversized or cut short.
                resp.body_mut().as_reader().take(64 << 10).read_to_end(&mut bytes).ok();
                bytes
            }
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
            #[cfg(target_arch = "wasm32")]
            {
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
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let mut reader = resp.body_mut().as_reader();
                let reserve = if declared_large {
                    8 << 10
                } else {
                    length.map_or(0, |n| usize::try_from(n.min(limit)).unwrap_or(0))
                };
                let mut bytes = Vec::with_capacity(reserve);
                let read = |e| fail(crate::wire_error::read_failure(e));
                (&mut reader).take(probe).read_to_end(&mut bytes).map_err(read)?;
                if bytes.len() as u64 == probe && let Some(kind) = super::output_head::partial(&bytes)
                    && (declared_large || matches!(kind, WireKind::PartialOutput { at_least, .. } if at_least > 2 << 20))
                {
                    return Err(fail(kind));
                }
                if declared_large {
                    return Err(fail(WireKind::TooLarge { limit, length }));
                }
                if bytes.len() as u64 == probe {
                    reader.take(limit + 1 - probe).read_to_end(&mut bytes).map_err(read)?;
                    if bytes.len() as u64 > limit {
                        return Err(fail(super::output_head::partial(&bytes).unwrap_or(WireKind::TooLarge { limit, length: None })));
                    }
                }
                bytes
            }
        } else {
            if length.is_some_and(|n| n > limit) {
                return Err(fail(WireKind::TooLarge { limit, length }));
            }
            // ureq 3.5's `with_config().limit` caps compressed wire bytes before decompression;
            // bound the decoded reader on native so gzip responses cannot exceed `limit`.
            #[cfg(not(target_arch = "wasm32"))]
            {
                net_trust::read_body_bytes_limited(resp.body_mut(), limit).map_err(|e| match e {
                    net_trust::BodyReadError::TooLarge(limit) => fail(WireKind::TooLarge { limit, length: None }),
                    net_trust::BodyReadError::Io(err) => fail(crate::wire_error::read_failure(err)),
                })?
            }
            #[cfg(target_arch = "wasm32")]
            {
                resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| fail(transport(e)))?
            }
        };
        #[cfg(target_arch = "wasm32")]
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
        #[cfg(not(target_arch = "wasm32"))]
        let body = if status == 200 && !no_store && let Some((key, _)) = cache {
            if is_json(&content_type) && let Some(ref tag) = resp_etag {
                self.transport.etag.insert(key.clone(), tag, &content_type, body)
            } else {
                self.transport.etag.remove(key);
                AnswerBody::Owned(body)
            }
        } else { AnswerBody::Owned(body) };
        #[cfg(target_arch = "wasm32")]
        let body = AnswerBody::Owned(body);
        Ok(Answer { status, content_type, location, body, first_byte })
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

    async fn read_message_page_within(
        &self,
        path: &str,
        explicit_open: bool,
        single_message: bool,
        timeout: Duration,
    ) -> Result<(crate::model::WireMessagePage, crate::client::ReadTiming), WireError> {
        let caps;
        let headers: &[(&str, &str)] = if self.media_refs || explicit_open {
            caps = [("X-OpenCode-Capabilities", crate::client::MEDIA_CAPABILITY)];
            &caps
        } else {
            &[]
        };
        let limit = if single_message { SINGLE_MESSAGE_INLINE_LIMIT } else { MESSAGE_INLINE_LIMIT };
        let answer = self.exchange_with_limit("GET", path, None, Some(timeout), headers, limit).await?;
        let first_byte = answer.first_byte;
        let (page, bytes, parsing) = answer.decode_json("GET", path, crate::model::parse_wire_page)?;
        Ok((page, crate::client::ReadTiming { first_byte, bytes, parsing }))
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
        let answer = self.exchange("GET", path, None, Some(timeout), &[]).await?;
        answer.decode_json_with("GET", path, decode).map(|(v, _, _)| v)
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
        let answer = self
            .ready(|| async {
                let answer = self.exchange("GET", path, None, Some(Duration::from_secs(15)), &[]).await?;
                if let Some(err) = answer.refusal("GET", path) {
                    return Err(err);
                }
                Ok(answer)
            })
            .await?;
        answer.decode_json_with("GET", path, &mut decode).map(|(v, _, _)| v)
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

    /// Raw bytes from `path` up to `limit` bytes (for explicit binary viewers such as PDF and
    /// Office documents whose payloads exceed the 16 MiB inline `/api/fs/read/` cap).
    pub async fn get_bytes_with_limit(&self, path: &str, limit: u64) -> Result<Vec<u8>, WireError> {
        let timeout = if limit > (64 << 20) {
            Duration::from_secs(300)
        } else {
            Duration::from_secs(60)
        };
        self.exchange_with_limit("GET", path, None, Some(timeout), &[], limit).await?.bytes("GET", path)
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
        if has_range && !has_accept_encoding {
            req = req.header("Accept-Encoding", "identity");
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
        if let Some(e) = self.refusal(method, path) {
            return Err(e);
        }
        let parsing = Instant::now();
        let json = is_json(&self.content_type);
        if self.body.is_empty() && (self.status == 204 || json) {
            return Ok((T::default(), 0, parsing));
        }
        if !json {
            return Err(WireError::new(method, path, WireKind::NotOpenCode { status: self.status, what: kind_of(&self.content_type, self.body.is_empty()) }));
        }
        let value = decode(&self.body)
            .map_err(|e| WireError::new(method, path, WireKind::NotOpenCode { status: self.status, what: format!("JSON that doesn't parse ({e})") }))?;
        Ok((value, self.body.len(), parsing))
    }

    /// OpenCode's JSON: a 2xx with a JSON body, or `Value::Null` for its empty answers (`204`).
    pub fn json(self, method: &'static str, path: &str) -> Result<(Value, usize, Instant), WireError> {
        self.decode_json(method, path, crate::json::from_slice)
    }

    /// A file's bytes as OpenCode serves them (`/api/fs/read`, `/api/experimental/media`). OpenCode
    /// never serves raw bytes as a web page (it sends HTML as `text/plain`), so `text/html` or no
    /// type at all is someone else's page.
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

/// What an answer that isn't OpenCode's was, in words.
pub(crate) fn kind_of(content_type: &str, empty: bool) -> String {
    match content_type.split(';').next().map(str::trim).unwrap_or("") {
        "" if empty => "an empty answer".to_owned(),
        "" => "an answer with no content type".to_owned(),
        t if t.eq_ignore_ascii_case("text/html") => "a web page (text/html)".to_owned(),
        t => format!("an answer of type {t}"),
    }
}
