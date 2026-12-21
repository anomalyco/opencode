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
        opencode_plugin_runtime::tasks::run_async(send(req, req_bytes, done));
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

#[cfg(target_arch = "wasm32")]
type HttpResp = ureq::Response;
#[cfg(not(target_arch = "wasm32"))]
type HttpResp = ureq::http::Response<ureq::Body>;

fn parse_timeout(r: &spec::HttpRequest) -> Duration {
    r.timeout
        .filter(|t| t.is_finite())
        .and_then(|t| {
            Duration::try_from_secs_f64(t.clamp(MIN_HTTP_TIMEOUT_S, MAX_HTTP_TIMEOUT_S)).ok()
        })
        .unwrap_or(DEFAULT_HTTP_TIMEOUT)
}

#[inline(never)]
fn build_request_builder(r: &spec::HttpRequest) -> ureq::http::request::Builder {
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
    req
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
fn start_web_request(r: &spec::HttpRequest, req_bytes: Option<Vec<u8>>) -> Result<ureq::SendFuture, String> {
    let agent = net_trust::build_agent(
        net_trust::with_external_buffers(net_trust::agent_config())
            .timeout_global(Some(parse_timeout(r)))
            .http_status_as_error(false)
            .build(),
    );
    let mut req = build_request_builder(r);
    let body = if let Some(bytes) = req_bytes {
        bytes
    } else if let Some(json) = &r.json {
        req = req.header("content-type", "application/json");
        json.to_string().into_bytes()
    } else if let Some(body) = &r.body {
        body.as_bytes().to_vec()
    } else {
        Vec::new()
    };
    let req = req.body(body).map_err(|e| e.to_string())?;
    Ok(agent.run_async(req))
}

#[cfg(not(target_arch = "wasm32"))]
fn exec_native<B: ureq::AsSendBody>(
    agent: &ureq::Agent,
    req: Result<ureq::http::Request<B>, ureq::http::Error>,
    timeout: Duration,
) -> Result<HttpResp, String> {
    let req = req.map_err(|e| e.to_string())?;
    let req = if timeout == DEFAULT_HTTP_TIMEOUT {
        req
    } else {
        agent.configure_request(req).timeout_global(Some(timeout)).build()
    };
    agent.run(req).map_err(|e| e.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn run_native_request(r: &spec::HttpRequest, req_bytes: Option<Vec<u8>>) -> Result<HttpResp, String> {
    let timeout = parse_timeout(r);
    let agent = pooled_agent(&r.url);
    let req = build_request_builder(r);
    if let Some(bytes) = req_bytes {
        exec_native(agent, req.body(bytes), timeout)
    } else if let Some(json) = &r.json {
        exec_native(agent, req.header("content-type", "application/json").body(json.to_string()), timeout)
    } else if let Some(body) = &r.body {
        exec_native(agent, req.body(body.clone()), timeout)
    } else {
        exec_native(agent, req.body(()), timeout)
    }
}

#[cold]
#[inline(never)]
fn failed_response(error: String) -> Data {
    map([
        ("ok", Data::Bool(false)),
        ("status", Data::Integer(0)),
        ("headers", Data::Map(Default::default())),
        ("text", Data::String(String::new())),
        ("error", Data::String(error)),
    ])
}

#[inline(never)]
fn complete_http_response(sent: Result<HttpResp, String>, is_bytes: bool, done: Completer) {
    let mut resp = match sent {
        Ok(resp) => resp,
        Err(e) => {
            done.complete(failed_response(e));
            return;
        }
    };
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), Data::String(v.to_str().unwrap_or_default().to_owned())))
        .collect();
    if is_bytes {
        let declared = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        if declared.is_some_and(|n| n > MAX_HTTP_BINARY_BYTES) {
            done.complete(failed_response("response exceeds 64 MiB limit".into()));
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
                        completer.complete(failed_response("binary response buffer budget exceeded".into()));
                    }
                }
            }
            Err(e) => done.complete(failed_response(e.to_string())),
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
            Err(e) => failed_response(e.to_string()),
        },
    );
}

async fn send(r: spec::HttpRequest, req_bytes: Option<Vec<u8>>, done: Completer) {
    if !done.is_live() {
        return;
    }
    let is_bytes = r.response_type == Some(spec::HttpResponseType::Bytes);
    #[cfg(target_arch = "wasm32")]
    let sent = {
        let prepared = start_web_request(&r, req_bytes);
        drop(r);
        match prepared {
            Ok(fut) => fut.await.map_err(|e| e.to_string()),
            Err(e) => Err(e),
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    let sent = run_native_request(&r, req_bytes);
    complete_http_response(sent, is_bytes, done);
}
