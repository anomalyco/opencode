//! `Http.FetchAsync`: text and binary (`Uint8Array`) requests off the UI thread.

use std::time::Duration;

use opencode_plugin_runtime::bindings::{
    RecordWithRaw, TypedCompleter, records::http_request as http_req_keys, services::http as http_binding,
};
use opencode_plugin_spec as spec;

use opencode_plugin_runtime::js::{Completer, Data, HostCtx, JsError, JsResult, bytes_of, json_to_data, map};

const MAX_HTTP_TEXT_BYTES: u64 = 16 << 20;
const MAX_HTTP_BINARY_BYTES: u64 = 64 << 20;
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(not(target_arch = "wasm32"))]
const POOL_IDLE_AGE: Duration = Duration::from_secs(15);
const MIN_HTTP_TIMEOUT_S: f64 = 0.1;
const MAX_HTTP_TIMEOUT_S: f64 = 3600.0;

pub(super) struct HttpHost;

impl http_binding::Service for HttpHost {
    fn fetch_async(
        &self,
        ctx: &mut HostCtx<'_>,
        request: RecordWithRaw<spec::HttpRequest>,
        done: TypedCompleter<Data>,
    ) -> JsResult<()> {
        let req_bytes = if ctx.is_object(request.raw) {
            match ctx.obj_get(request.raw, http_req_keys::KEY_BYTES) {
                Some(v) if !v.is_nullish() => Some(
                    bytes_of(ctx, v)
                        .ok_or_else(|| JsError::runtime("HttpRequest.bytes must be a Uint8Array or string"))?,
                ),
                _ => None,
            }
        } else {
            None
        };
        let req = request.data;
        let done = done.into_raw();
        opencode_plugin_runtime::tasks::run_async(async move { send(&req, req_bytes, done).await });
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_loopback(url: &str) -> bool {
    let authority = url.trim().split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map_or(authority, |(h, _)| h)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| if p.parse::<u16>().is_ok() { h } else { authority })
    };
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Shared pooled agents matching `net_trust::agent_config_for`'s TLS predicate and loopback
/// proxy bypass so `Http.FetchAsync` reuses connections without leaking loopback Basic auth to
/// `HTTP_PROXY` or reading the OS certificate store for plain `http://` loopback calls.
/// `ureq`'s `cookies` feature is disabled, so no cookie state is shared across calls.
#[cfg(not(target_arch = "wasm32"))]
fn pooled_agent(url: &str) -> &'static ureq::Agent {
    use std::sync::OnceLock;
    static LOOPBACK_HTTP: OnceLock<ureq::Agent> = OnceLock::new();
    static LOOPBACK_HTTPS: OnceLock<ureq::Agent> = OnceLock::new();
    static EXTERNAL: OnceLock<ureq::Agent> = OnceLock::new();
    let plain_http = url.as_bytes().get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"));
    if is_loopback(url) && plain_http {
        LOOPBACK_HTTP.get_or_init(|| {
            net_trust::build_agent(
                net_trust::with_external_buffers(net_trust::agent_config_for("http://127.0.0.1"))
                    .max_idle_connections(1)
                    .max_idle_connections_per_host(1)
                    .max_idle_age(POOL_IDLE_AGE)
                    .timeout_global(Some(DEFAULT_HTTP_TIMEOUT))
                    .proxy(None)
                    .http_status_as_error(false)
                    .build(),
            )
        })
    } else if is_loopback(url) {
        LOOPBACK_HTTPS.get_or_init(|| {
            net_trust::build_agent(
                net_trust::with_external_buffers(net_trust::agent_config())
                    .max_idle_connections(1)
                    .max_idle_connections_per_host(1)
                    .max_idle_age(POOL_IDLE_AGE)
                    .timeout_global(Some(DEFAULT_HTTP_TIMEOUT))
                    .proxy(None)
                    .http_status_as_error(false)
                    .build(),
            )
        })
    } else {
        EXTERNAL.get_or_init(|| {
            net_trust::build_agent(
                net_trust::with_external_buffers(net_trust::agent_config())
                    .max_idle_connections(2)
                    .max_idle_connections_per_host(2)
                    .max_idle_age(POOL_IDLE_AGE)
                    .timeout_global(Some(DEFAULT_HTTP_TIMEOUT))
                    .http_status_as_error(false)
                    .build(),
            )
        })
    }
}

async fn send(r: &spec::HttpRequest, req_bytes: Option<Vec<u8>>, done: Completer) {
    if !done.is_live() {
        return;
    }
    let timeout = r
        .timeout
        .filter(|t| t.is_finite())
        .and_then(|t| {
            Duration::try_from_secs_f64(t.clamp(MIN_HTTP_TIMEOUT_S, MAX_HTTP_TIMEOUT_S)).ok()
        })
        .unwrap_or(DEFAULT_HTTP_TIMEOUT);
    #[cfg(not(target_arch = "wasm32"))]
    let agent = pooled_agent(&r.url);
    #[cfg(target_arch = "wasm32")]
    let agent_owned = net_trust::build_agent(
        net_trust::with_external_buffers(net_trust::agent_config())
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build(),
    );
    #[cfg(target_arch = "wasm32")]
    let agent = &agent_owned;
    let method = r.method.map_or("GET", |m| m.as_str());
    let mut req = ureq::http::Request::builder().method(method).uri(r.url.as_str());
    #[cfg(not(target_arch = "wasm32"))]
    let (mut has_range, mut has_accept_encoding) = (false, false);
    for (k, v) in r.headers.iter().flatten() {
        #[cfg(not(target_arch = "wasm32"))]
        {
            has_range |= k.as_str().eq_ignore_ascii_case("range");
            has_accept_encoding |= k.as_str().eq_ignore_ascii_case("accept-encoding");
        }
        req = req.header(k.as_str(), v.as_str());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if has_range && !has_accept_encoding {
        req = req.header("Accept-Encoding", "identity");
    }
    if let Some(auth) = &r.basic_auth {
        use base64::Engine as _;
        let token = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", auth.user, auth.password));
        req = req.header("authorization", format!("Basic {token}"));
    }
    #[cfg(target_arch = "wasm32")]
    type Resp = ureq::Response;
    #[cfg(not(target_arch = "wasm32"))]
    type Resp = ureq::http::Response<ureq::Body>;
    async fn exec<B: ureq::AsSendBody>(
        agent: &ureq::Agent,
        req: Result<ureq::http::Request<B>, ureq::http::Error>,
        timeout: Duration,
    ) -> Result<Result<Resp, ureq::Error>, ureq::http::Error> {
        let req = req?;
        #[cfg(target_arch = "wasm32")]
        {
            let _ = timeout;
            Ok(agent.run_async(req).await)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let req = if timeout == DEFAULT_HTTP_TIMEOUT {
                req
            } else {
                agent.configure_request(req).timeout_global(Some(timeout)).build()
            };
            Ok(agent.run(req))
        }
    }
    let sent = if let Some(bytes) = req_bytes {
        exec(agent, req.body(bytes), timeout).await
    } else if let Some(json) = &r.json {
        req = req.header("content-type", "application/json");
        exec(agent, req.body(json.to_string()), timeout).await
    } else if let Some(body) = &r.body {
        exec(agent, req.body(body.clone()), timeout).await
    } else {
        exec(agent, req.body(()), timeout).await
    };
    let failed = |e: String| {
        map([
            ("ok", Data::Bool(false)),
            ("status", Data::Integer(0)),
            ("headers", Data::Map(Default::default())),
            ("text", Data::String(String::new())),
            ("error", Data::String(e)),
        ])
    };
    let mut resp = match sent {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => {
            done.complete(failed(e.to_string()));
            return;
        }
        Err(e) => {
            done.complete(failed(e.to_string()));
            return;
        }
    };
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), Data::String(v.to_str().unwrap_or_default().to_owned())))
        .collect();
    if r.response_type == Some(spec::HttpResponseType::Bytes) {
        let declared = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        if declared.is_some_and(|n| n > MAX_HTTP_BINARY_BYTES) {
            done.complete(failed("response exceeds 64 MiB limit".into()));
            return;
        }
        if !done.is_live() {
            return;
        }
        match net_trust::read_body_bytes_limited(resp.body_mut(), MAX_HTTP_BINARY_BYTES) {
            Ok(bytes) => {
                let response = map([
                    ("ok", Data::Bool((200..300).contains(&status))),
                    ("status", Data::Integer(i64::from(status))),
                    ("headers", Data::Map(headers)),
                    ("text", Data::String(String::new())),
                    ("bytes", Data::Bytes(bytes)),
                ]);
                match done.try_complete(response) {
                    Ok(()) | Err(rune_psychoscript::CompleteError::Closed) => {}
                    Err(rune_psychoscript::CompleteError::BudgetExceeded { completer, .. }) => {
                        completer.complete(failed("binary response buffer budget exceeded".into()));
                    }
                }
            }
            Err(e) => done.complete(failed(e.to_string())),
        }
        return;
    }
    if !done.is_live() {
        return;
    }
    done.complete(
        match net_trust::read_body_string_limited(resp.body_mut(), MAX_HTTP_TEXT_BYTES) {
            Ok(text) => {
                let json = serde_json::from_str::<serde_json::Value>(&text).ok();
                map([
                    ("ok", Data::Bool((200..300).contains(&status))),
                    ("status", Data::Integer(i64::from(status))),
                    ("headers", Data::Map(headers)),
                    ("json", json.as_ref().map_or(Data::Nil, json_to_data)),
                    ("text", Data::String(text)),
                ])
            }
            Err(e) => failed(e.to_string()),
        },
    );
}
