//! `rune_update::transport::Transport` backed by `crates/net-trust` so the updater shares the
//! process-wide `Arc<rustls::ClientConfig>` with zero duplicate TLS root stores.

use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use rune::time::Instant;
use rune_update::feed::{allowed_update_url, requires_https};
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};

#[cfg(debug_assertions)]
use rune_update::feed::is_loopback_http;

const MAX_HTTPS_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// HTTP GET transport delegating TLS to `net_trust::build_agent` with WebPKI-only fallback on
/// certificate refusal and an isolated debug-only loopback agent.
pub(crate) struct NetTrustTransport {
    https_agent: OnceLock<ureq::Agent>,
    builtin_agent: OnceLock<ureq::Agent>,
    #[cfg(debug_assertions)]
    loopback_agent: OnceLock<ureq::Agent>,
}

impl NetTrustTransport {
    pub(crate) fn new() -> Self {
        Self {
            https_agent: OnceLock::new(),
            builtin_agent: OnceLock::new(),
            #[cfg(debug_assertions)]
            loopback_agent: OnceLock::new(),
        }
    }

    fn build_https() -> ureq::Agent {
        let cfg = net_trust::with_external_buffers(net_trust::agent_config())
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .max_redirects(0)
            .http_status_as_error(false)
            .https_only(true)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .build();
        net_trust::build_agent(cfg)
    }

    fn build_builtin() -> ureq::Agent {
        let cfg = net_trust::builtin_agent_config()
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .max_redirects(0)
            .http_status_as_error(false)
            .https_only(true)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .build();
        net_trust::build_agent(cfg)
    }

    #[cfg(debug_assertions)]
    fn build_loopback() -> ureq::Agent {
        let cfg = net_trust::with_external_buffers(net_trust::agent_config_for("http://127.0.0.1"))
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .max_redirects(0)
            .proxy(None)
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .build();
        net_trust::build_agent(cfg)
    }

    fn remaining(deadline: Instant) -> Result<Duration, TransportError> {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            Err(TransportError::Network("request timed out".to_owned()))
        } else {
            Ok(rem)
        }
    }

    fn send_once(
        agent: &ureq::Agent,
        url: &str,
        headers: &[(String, String)],
        deadline: Instant,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        let connect_timeout = rem.min(CONNECT_TIMEOUT);
        let header_timeout = rem.min(HEADER_TIMEOUT);
        let mut builder = agent
            .get(url)
            .config()
            .timeout_connect(Some(connect_timeout))
            .timeout_recv_response(Some(header_timeout))
            .timeout_global(Some(rem))
            .build();
        for (k, v) in headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        builder.call()
    }

    fn execute_https(
        &self,
        url: &str,
        headers: &[(String, String)],
        deadline: Instant,
    ) -> Result<ureq::http::Response<ureq::Body>, TransportError> {
        Self::remaining(deadline)?;
        let primary = self.https_agent.get_or_init(Self::build_https);
        match Self::send_once(primary, url, headers, deadline) {
            Ok(resp) => Ok(resp),
            Err(err) if net_trust::is_certificate_refusal(&err) => {
                eprintln!(
                    "updater: system TLS store refused {url} ({err}); retrying with built-in roots"
                );
                Self::remaining(deadline)?;
                let fallback = self.builtin_agent.get_or_init(Self::build_builtin);
                Self::send_once(fallback, url, headers, deadline).map_err(map_ureq_err)
            }
            Err(err) => Err(map_ureq_err(err)),
        }
    }

    fn into_http_response(resp: ureq::http::Response<ureq::Body>) -> HttpResponse {
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|val| (k.as_str().to_owned(), val.to_owned()))
            })
            .collect();
        let body: Box<dyn Read + Send> = Box::new(resp.into_body().into_reader());
        HttpResponse {
            status,
            headers,
            body,
        }
    }
}

fn map_ureq_err(err: ureq::Error) -> TransportError {
    if net_trust::is_certificate_refusal(&err) {
        TransportError::Tls(err.to_string())
    } else {
        TransportError::Network(err.to_string())
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Resolves an HTTP `Location` redirect target (absolute `https://`, origin-relative `/...`, or
/// dot-segment relative `../...`) against `current_url` per RFC 3986, strictly enforcing
/// `https://` and rejecting control bytes, protocol-relative URLs, and scheme downgrades.
fn resolve_https_redirect(current_url: &str, location: &str) -> Result<String, TransportError> {
    let trimmed = location.trim();
    if trimmed.is_empty()
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
        || trimmed.starts_with("//")
    {
        return Err(TransportError::RedirectRefused(format!(
            "refusing malformed redirect Location: {trimmed}"
        )));
    }
    let resolved = if trimmed.contains("://") {
        if !trimmed.starts_with("https://") {
            return Err(TransportError::RedirectRefused(format!(
                "refusing redirect from HTTPS to non-HTTPS target: {trimmed}"
            )));
        }
        trimmed.to_owned()
    } else {
        let Some(scheme_end) = current_url.find("://") else {
            return Err(TransportError::RedirectRefused(
                "current URL missing scheme".to_owned(),
            ));
        };
        let after_scheme = &current_url[scheme_end + 3..];
        let auth_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        let origin = &current_url[..scheme_end + 3 + auth_end];
        let base_path = after_scheme[auth_end..]
            .split(['?', '#'])
            .next()
            .unwrap_or("/");
        let (rel_path, suffix) = match trimmed.find(['?', '#']) {
            Some(i) => (&trimmed[..i], &trimmed[i..]),
            None => (trimmed, ""),
        };
        let combined = if rel_path.is_empty() {
            base_path.to_owned()
        } else if rel_path.starts_with('/') {
            rel_path.to_owned()
        } else {
            let dir = match base_path.rfind('/') {
                Some(i) => &base_path[..=i],
                None => "/",
            };
            format!("{dir}{rel_path}")
        };
        let normalized = normalize_rfc3986_path(&combined);
        format!("{origin}{normalized}{suffix}")
    };
    if !resolved.starts_with("https://") || !allowed_update_url(&resolved) {
        return Err(TransportError::RedirectRefused(format!(
            "refusing redirect from HTTPS to non-HTTPS target: {resolved}"
        )));
    }
    Ok(resolved)
}

fn normalize_rfc3986_path(path: &str) -> String {
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    let mut out = String::from("/");
    out.push_str(&stack.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

impl Transport for NetTrustTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if !allowed_update_url(&req.url) {
            return Err(TransportError::Policy(format!(
                "refusing disallowed update URL: {}",
                req.url
            )));
        }
        let deadline = Instant::now() + req.timeout.unwrap_or(DEFAULT_TIMEOUT);

        #[cfg(debug_assertions)]
        if is_loopback_http(&req.url) {
            Self::remaining(deadline)?;
            let agent = self.loopback_agent.get_or_init(Self::build_loopback);
            let resp =
                Self::send_once(agent, &req.url, &req.headers, deadline).map_err(map_ureq_err)?;
            let status = resp.status().as_u16();
            if is_redirect_status(status) {
                return Err(TransportError::RedirectRefused(format!(
                    "refusing redirect ({status}) on loopback transport"
                )));
            }
            return Ok(Self::into_http_response(resp));
        }

        let mut current_url = req.url.clone();
        for _ in 0..=MAX_HTTPS_REDIRECTS {
            if requires_https(&current_url) && !current_url.starts_with("https://") {
                return Err(TransportError::RedirectRefused(format!(
                    "refusing HTTPS downgrade to {current_url}"
                )));
            }
            let resp = self.execute_https(&current_url, &req.headers, deadline)?;
            let status = resp.status().as_u16();
            if !is_redirect_status(status) {
                return Ok(Self::into_http_response(resp));
            }
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(TransportError::RedirectRefused(format!(
                    "redirect {status} missing Location header"
                )));
            };
            current_url = resolve_https_redirect(&current_url, loc)?;
        }
        Err(TransportError::RedirectRefused(
            "too many HTTPS redirects".to_owned(),
        ))
    }
}
