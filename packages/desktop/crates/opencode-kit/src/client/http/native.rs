//! Native synchronous HTTP exchange path for `Server`.
//!
//! On non-`wasm32` targets `ureq` performs blocking I/O with zero suspension points. Keeping the
//! exchange, single-flight, and `ETag` revalidation helpers as `#[inline(never)]` synchronous
//! methods prevents LLVM from duplicating their state machines into every calling `async fn`.

use std::io::Read;
use std::time::Duration;

use rune_core::time::Instant;

use super::super::Server;
use super::super::etag_cache::{has_no_store, is_cacheable_path};
use super::super::flight::{Enter, FlightKey, RequestKey, WaitOutcome};
use super::super::output_head;
use super::{Answer, AnswerBody, call_idempotent, is_message_route};
use crate::wire_error::{WireError, WireKind, is_json, read_failure, transport};

impl Server {
    #[inline(never)]
    pub(super) fn exchange_with_limit_sync(
        &self,
        method: &'static str,
        path: &str,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
        headers: &[(&str, &str)],
        limit: u64,
    ) -> Result<Answer, WireError> {
        let url = self.endpoint_url(path);
        if method == "GET" && body.is_none() && let Some(req_key) = RequestKey::build(&url, headers, self.auth.as_deref()) {
            return self.exchange_get_singleflight_sync(path, &url, timeout, headers, limit, req_key);
        }
        let is_write = !matches!(method, "GET" | "HEAD");
        if is_write {
            self.transport.flight.bump_generation();
        }
        let result = self.exchange_once_sync(method, path, &url, body, timeout, headers, limit, None);
        if is_write {
            self.transport.flight.bump_generation();
        }
        result
    }

    #[inline(never)]
    fn exchange_get_singleflight_sync(
        &self,
        path: &str,
        url: &str,
        timeout: Option<Duration>,
        headers: &[(&str, &str)],
        limit: u64,
        req_key: RequestKey,
    ) -> Result<Answer, WireError> {
        let started = Instant::now();
        let cache_key = is_cacheable_path(path).then(|| req_key.clone());
        let key = FlightKey::from_request(req_key, limit);
        match self.transport.flight.enter(key) {
            Enter::Lead(guard) => {
                let mut result = self.exchange_get_cached_sync(path, url, timeout, headers, limit, cache_key.as_ref());
                guard.finish(result.as_mut().ok().filter(|a| (200..300).contains(&a.status)));
                result
            }
            Enter::Wait(slot) => match slot.wait(timeout) {
                WaitOutcome::Answer(answer) => Ok(answer),
                WaitOutcome::TimedOut => Err(WireError::new("GET", path, WireKind::TimedOut)),
                WaitOutcome::Retry => {
                    let remaining = timeout.map(|t| t.saturating_sub(started.elapsed()));
                    if remaining == Some(Duration::ZERO) {
                        return Err(WireError::new("GET", path, WireKind::TimedOut));
                    }
                    self.exchange_get_cached_sync(path, url, remaining, headers, limit, cache_key.as_ref())
                }
            },
        }
    }

    #[inline(never)]
    fn exchange_get_cached_sync(
        &self,
        path: &str,
        url: &str,
        timeout: Option<Duration>,
        headers: &[(&str, &str)],
        limit: u64,
        cache_key: Option<&RequestKey>,
    ) -> Result<Answer, WireError> {
        let started = Instant::now();
        let cached_etag = cache_key.and_then(|k| self.transport.etag.etag_for(k, limit));
        let answer = if let Some(ref etag) = cached_etag {
            let mut extra = Vec::with_capacity(headers.len() + 1);
            extra.extend_from_slice(headers);
            extra.push(("If-None-Match", etag.as_str()));
            self.exchange_once_sync("GET", path, url, None, timeout, &extra, limit, cache_key.map(|k| (k, Some(etag.as_str()))))?
        } else {
            self.exchange_once_sync("GET", path, url, None, timeout, headers, limit, cache_key.map(|k| (k, None)))?
        };
        if answer.status == 304 && cached_etag.is_some() {
            let remaining = timeout.map(|t| t.saturating_sub(started.elapsed()));
            if remaining == Some(Duration::ZERO) {
                return Err(WireError::new("GET", path, WireKind::TimedOut));
            }
            return self.exchange_once_sync("GET", path, url, None, remaining, headers, limit, cache_key.map(|k| (k, None)));
        }
        Ok(answer)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn exchange_once_sync(
        &self,
        method: &'static str,
        path: &str,
        url: &str,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
        headers: &[(&str, &str)],
        limit: u64,
        cache: Option<(&RequestKey, Option<&str>)>,
    ) -> Result<Answer, WireError> {
        let fail = |kind| WireError::new(method, path, kind);
        let a = self.agent();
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
        let mut resp = sent.map_err(|e| fail(transport(e)))?;
        let first_byte = Instant::now();
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let (status, content_type, location) = (resp.status().as_u16(), header("content-type").unwrap_or_default(), header("location"));
        let retry_after = Answer::parse_retry_after(resp.headers());
        let resp_etag = (cache.is_some() && matches!(status, 200 | 304)).then(|| header("etag")).flatten();
        let no_store = cache.is_some()
            && resp.headers().get_all("cache-control").iter().filter_map(|v| v.to_str().ok()).any(has_no_store);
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
            let mut bytes = Vec::new();
            // The status remains authoritative even if its explanation is oversized or cut short.
            resp.body_mut().as_reader().take(64 << 10).read_to_end(&mut bytes).ok();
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
            let mut reader = resp.body_mut().as_reader();
            let reserve = if declared_large {
                8 << 10
            } else {
                length.map_or(0, |n| usize::try_from(n.min(limit)).unwrap_or(0))
            };
            let mut bytes = Vec::with_capacity(reserve);
            let read = |e| fail(read_failure(e));
            (&mut reader).take(probe).read_to_end(&mut bytes).map_err(read)?;
            if bytes.len() as u64 == probe && let Some(kind) = output_head::partial(&bytes)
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
                    return Err(fail(output_head::partial(&bytes).unwrap_or(WireKind::TooLarge { limit, length: None })));
                }
            }
            bytes
        } else {
            if length.is_some_and(|n| n > limit) {
                return Err(fail(WireKind::TooLarge { limit, length }));
            }
            // ureq 3.5's `with_config().limit` caps compressed wire bytes before decompression;
            // bound the decoded reader on native so gzip responses cannot exceed `limit`.
            net_trust::read_body_bytes_limited(resp.body_mut(), limit).map_err(|e| match e {
                net_trust::BodyReadError::TooLarge(limit) => fail(WireKind::TooLarge { limit, length: None }),
                net_trust::BodyReadError::Io(err) => fail(read_failure(err)),
            })?
        };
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
        let body = if status == 200 && !no_store && let Some((key, _)) = cache {
            let is_tar = content_type.split(';').next().is_some_and(|m| m.trim().eq_ignore_ascii_case("application/x-tar"));
            if (is_json(&content_type) || is_tar) && let Some(ref tag) = resp_etag {
                self.transport.etag.insert(key.clone(), tag, &content_type, body)
            } else {
                self.transport.etag.remove(key);
                AnswerBody::Owned(body)
            }
        } else { AnswerBody::Owned(body) };
        Ok(Answer { status, content_type, location, body, first_byte })
    }
}
