//! Requests off the UI thread: `Server.RequestAsync`, `Server.PairAsync`, `Server.RpcAsync`,
//! `Http.FetchAsync` (text & binary `Uint8Array`), and Workspace's files and downloads. Each
//! returns a native JS `Promise` settled when the worker finishes.

use std::rc::Rc;
use std::time::Duration;

use opencode_plugin_runtime::bindings::{
    EncodeData as _, RecordWithRaw, TypedCompleter,
    records::http_request as http_req_keys,
    services::{http as http_binding, server as server_binding},
};
use opencode_plugin_spec as spec;

use super::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_str, arg_val,
    async_method, bytes_of, json_to_data, map, spec_half,
};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Kind;
use crate::plugin_host::vm::Vmx;

const MAX_HTTP_TEXT_BYTES: u64 = 16 << 20;
const MAX_HTTP_BINARY_BYTES: u64 = 64 << 20;
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_HTTP_TIMEOUT_S: f64 = 0.1;
const MAX_HTTP_TIMEOUT_S: f64 = 3600.0;

struct HttpHost;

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
        crate::plugin_host::tasks::run(move || send(&req, req_bytes, done));
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    http_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(HttpHost))
}

/// The apps that open a path, where the server the window works against shares this
/// machine's files (`session.server.local`); none on another machine's.
pub(super) fn open_in_apps() -> JsResult<Vec<spec::OpenInApp>> {
    super::with_app("Workspace.OpenInApps", |app| {
        Ok(crate::open_in::apps_for_plugin(app)
            .into_iter()
            .map(|(id, name)| spec::OpenInApp { id: id.to_owned(), name: name.to_owned() })
            .collect())
    })
}

/// `Workspace.Relative(path, directory)` with OS-level `verify_within_root` confinement.
pub(super) fn relative_path(path: String, directory: String) -> JsResult<Option<String>> {
    let Some(rel) = crate::tool_open::relative(&path, &directory) else {
        return Ok(None);
    };
    // On local live servers, require OS-level `verify_within_root` as final authority
    // (blocking symlink/junction escapes, non-fixed drives, and path differentials).
    let verified = super::with_app("Workspace.Relative", |app| {
        #[cfg(not(target_arch = "wasm32"))]
        if app.can_reveal_outside() && app.live() {
            let abs = opencode_kit::path::absolute(&directory, &rel);
            return Ok(browser_policy::verify_within_root(&abs, &directory, false).is_some());
        }
        let _ = app;
        Ok(true)
    })?;
    Ok(verified.then_some(rel))
}

/// Attaches handwritten `RequestAsync` onto the `Server` service object (lenient method-case
/// normalization and unknown-method fallback to `POST`).
pub(super) fn attach_server_asyncs(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    obj: Val,
) -> JsResult<()> {
    let app_half = vmx.half.kind == Kind::App;
    let is_builtin_goal = !app_half && vmx.half.is_builtin("goal");
    async_method(ctx, obj, server_binding::KEY_REQUEST_ASYNC.as_str(), move |ctx, args, done| {
        request(ctx, args, done, app_half, is_builtin_goal)
    })
}

struct ServerReqParams {
    directory: Option<String>,
    headers: Vec<(String, String)>,
    timeout: Option<Duration>,
}

fn server_opts_from_spec(
    opts: Option<spec::ServerRequestOptions>,
) -> (Option<String>, ServerReqParams) {
    let opts = opts.unwrap_or_default();
    let explicit_server = opts.server.filter(|s| !s.is_empty());
    let directory = opts.directory.filter(|s| !s.is_empty());
    let headers: Vec<(String, String)> = opts.headers.unwrap_or_default().into_iter().collect();
    let timeout = opts
        .timeout
        .filter(|t| t.is_finite() && *t > 0.0)
        .and_then(|t| Duration::try_from_secs_f64(t.clamp(1.0, 300.0)).ok());
    (explicit_server, ServerReqParams { directory, headers, timeout })
}

fn decode_server_opts(
    ctx: &HostCtx<'_>,
    options: Val,
) -> JsResult<(Option<String>, ServerReqParams)> {
    let opts: Option<spec::ServerRequestOptions> = if options.is_nullish() {
        None
    } else {
        Some(
            Data::from_val(ctx, options)
                .decode()
                .map_err(|e| JsError::runtime(format!("ServerRequestOptions: {e}")))?,
        )
    };
    Ok(server_opts_from_spec(opts))
}

fn dispatch_server(
    app_half: bool,
    explicit_server: Option<String>,
    path: String,
    work: impl FnOnce(&opencode_kit::client::Server, String) + Send + 'static,
    on_unavailable: impl FnOnce(String),
) -> JsResult<()> {
    let path = if explicit_server.is_none() && app_half && !path.starts_with("local:") {
        format!("local:{path}")
    } else {
        path
    };
    let mut work = Some(work);
    let mut on_unavailable = Some(on_unavailable);
    cx::with_app(|app| {
        let (Some(work), Some(on_unavailable)) = (work.take(), on_unavailable.take()) else {
            return;
        };
        if let Some(target) = explicit_server {
            let key = super::session::resolve_server_key(&target);
            let stripped = path.strip_prefix("local:").map(str::to_owned);
            let clean = stripped.unwrap_or(path);
            match super::session::live_server(app, &key) {
                Some(srv) => crate::plugin_host::tasks::run(move || work(&srv, clean)),
                None => on_unavailable(format!("Server {target:?} is not connected")),
            }
            return;
        }
        let local = path.starts_with("local:");
        if !app.live() && (!local || crate::servers::runtime::own_server().is_none()) {
            let error = if local { "This app has no local server" } else { "This window has no server" };
            on_unavailable(error.into());
            return;
        }
        let own = crate::servers::runtime::own_server();
        let stripped = path.strip_prefix("local:").map(str::to_owned);
        match (stripped, own) {
            (Some(local), Some(own)) => {
                crate::plugin_host::tasks::run(move || work(&own, local));
            }
            (local, _) => {
                let path = local.unwrap_or(path);
                app.job(move |srv| {
                    work(srv, path);
                    Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
                });
            }
        }
    })
    .ok_or_else(|| JsError::runtime("Server request needs a window"))?;
    Ok(())
}

/// `Server.RequestAsync(method, path, body?, options?)`.
fn request(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
    app_half: bool,
    is_builtin_goal: bool,
) -> JsResult<()> {
    let method = arg_str(ctx, args, 0)?;
    let path = arg_str(ctx, args, 1)?;
    let body_val = arg_val(args, 2);
    let options = arg_val(args, 3);
    let (explicit_server, params) = decode_server_opts(ctx, options)?;
    let body = if body_val.is_nullish() {
        None
    } else {
        Some(Data::from_val(ctx, body_val).to_json())
    };
    dispatch_server_response(app_half, is_builtin_goal, explicit_server, method, path, body, params, done)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_server_response(
    app_half: bool,
    is_builtin_goal: bool,
    explicit_server: Option<String>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
    params: ServerReqParams,
    done: Completer,
) -> JsResult<()> {
    let path = if explicit_server.is_none() && app_half && !path.starts_with("local:") {
        format!("local:{path}")
    } else {
        path
    };
    let mut done = Some(done);
    cx::with_app(|app| {
        let Some(done) = done.take() else { return };
        if let Some(target) = explicit_server {
            let key = super::session::resolve_server_key(&target);
            let stripped = path.strip_prefix("local:").map(str::to_owned);
            let clean = stripped.unwrap_or(path);
            match super::session::live_server(app, &key) {
                Some(srv) => {
                    crate::plugin_host::tasks::run(move || {
                        let _ = finish_server_request(&srv, &method, &clean, body, &params, done, false);
                    });
                }
                None => done.complete(server_err(format!("Server {target:?} is not connected"))),
            }
            return;
        }
        let local = path.starts_with("local:");
        if !app.live() && (!local || crate::servers::runtime::own_server().is_none()) {
            let error = if local { "This app has no local server" } else { "This window has no server" };
            done.complete(server_err(error.into()));
            return;
        }
        let own = crate::servers::runtime::own_server();
        let stripped = path.strip_prefix("local:").map(str::to_owned);
        match (stripped, own) {
            (Some(local), Some(own)) => {
                crate::plugin_host::tasks::run(move || {
                    let _ = finish_server_request(&own, &method, &local, body, &params, done, false);
                });
            }
            (local, _) => {
                let path = local.unwrap_or(path);
                let goal_probe = (is_builtin_goal
                    && normalize_method(&method) == "POST"
                    && (path == "/api/rpc/opencode.goal/get"
                        || path.starts_with("/api/rpc/opencode.goal/get?")))
                .then(|| {
                    let sid = body
                        .as_ref()?
                        .get("input")?
                        .get("sessionID")?
                        .as_str()
                        .filter(|s| !s.is_empty())?
                        .to_owned();
                    let srv_id = super::session::server_id(crate::servers::runtime::active(app));
                    let epoch = crate::plugin_host::dormant::goal_epoch(app);
                    Some((srv_id, sid, epoch))
                })
                .flatten();
                app.job(move |srv| {
                    let settled = finish_server_request(srv, &method, &path, body, &params, done, goal_probe.is_some());
                    if let (Some((srv_id, sid, epoch)), Some(is_empty)) = (goal_probe, settled) {
                        Box::new(move |app: &mut App, _: &mut rune::Tx| {
                            crate::plugin_host::dormant::note_goal_settled(app, &srv_id, &sid, epoch, is_empty);
                        }) as crate::jobs::Apply
                    } else {
                        Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
                    }
                });
            }
        }
    })
    .ok_or_else(|| JsError::runtime("Server.RequestAsync needs a window"))?;
    Ok(())
}

fn server_err(error: String) -> Data {
    spec::ServerResponse {
        ok: false,
        status: 0,
        json: None,
        text: String::new(),
        error: Some(error),
    }
    .encode_data()
}

fn normalize_method(method: &str) -> &'static str {
    match method.to_ascii_uppercase().as_str() {
        "GET" => "GET",
        "HEAD" => "HEAD",
        "PATCH" => "PATCH",
        "PUT" => "PUT",
        "DELETE" => "DELETE",
        _ => "POST",
    }
}

fn goal_response_is_empty(json: Option<&serde_json::Value>) -> Option<bool> {
    let obj = json?.as_object()?;
    let output = match obj.get("output") {
        Some(v) => v,
        None => obj.get("data")?.as_object()?.get("output")?,
    };
    if output.is_null() {
        return Some(true);
    }
    let has_goal = output
        .as_object()
        .and_then(|g| g.get("status"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| matches!(s, "active" | "paused" | "complete"));
    has_goal.then_some(false)
}

fn finish_server_request(
    srv: &opencode_kit::client::Server,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    params: &ServerReqParams,
    done: Completer,
    check_goal: bool,
) -> Option<bool> {
    let m = normalize_method(method);
    let custom =
        params.directory.is_some() || !params.headers.is_empty() || params.timeout.is_some();
    if m == "GET" && !custom {
        let answer = srv
            .get_text_ready(path)
            .map(|text| (opencode_kit::json::from_str::<serde_json::Value>(&text).ok(), text))
            .map_err(|e| e.to_string());
        done.complete(match answer {
            Ok((json, text)) => map([
                ("ok", Data::Bool(true)),
                ("status", Data::Integer(200)),
                ("json", json.as_ref().map_or(Data::Nil, json_to_data)),
                ("text", Data::String(text)),
            ]),
            Err(e) => server_err(e),
        });
        return None;
    }
    match srv.plugin_request(
        m,
        path,
        body,
        params.directory.as_deref(),
        &params.headers,
        params.timeout,
    ) {
        Ok((status, json, text)) => {
            let ok = (200..300).contains(&status);
            let goal_empty = (check_goal && ok).then(|| goal_response_is_empty(json.as_ref())).flatten();
            let err = (!ok).then(|| {
                json.as_ref()
                    .and_then(|v| v["message"].as_str().or_else(|| v["error"].as_str()))
                    .map_or_else(|| format!("HTTP {status}"), str::to_owned)
            });
            done.complete(map([
                ("ok", Data::Bool(ok)),
                ("status", Data::Integer(i64::from(status))),
                ("json", json.as_ref().map_or(Data::Nil, json_to_data)),
                ("text", Data::String(text)),
                ("error", err.map_or(Data::Nil, Data::String)),
            ]));
            goal_empty
        }
        Err(e) => {
            done.complete(server_err(e));
            None
        }
    }
}

/// `Server.PairAsync(options?)`: calls `POST /api/pair` on the target server.
pub(super) fn pair_spec(
    options: Option<spec::ServerRequestOptions>,
    done: TypedCompleter<Option<spec::PairingCode>>,
    app_half: bool,
) -> JsResult<()> {
    let (explicit_server, params) = server_opts_from_spec(options);
    let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let done_err = done.clone();
    dispatch_server(
        app_half,
        explicit_server,
        "/api/pair".to_owned(),
        move |srv, clean| {
            let res = srv
                .plugin_request(
                    "POST",
                    &clean,
                    None,
                    params.directory.as_deref(),
                    &params.headers,
                    params.timeout,
                )
                .ok()
                .filter(|(status, _, _)| (200..300).contains(status))
                .and_then(|(_, json, _)| json)
                .and_then(|v| {
                    let obj = if v["data"].is_object() { &v["data"] } else { &v };
                    let code = obj["code"].as_str().filter(|s| !s.is_empty())?.to_owned();
                    let expires_in = obj["expires_in"]
                        .as_i64()
                        .or_else(|| obj["expiresIn"].as_i64())
                        .or_else(|| obj["expires_in"].as_f64().map(|f| f as i64))
                        .or_else(|| obj["expiresIn"].as_f64().map(|f| f as i64))
                        .unwrap_or(300);
                    Some(spec::PairingCode { code, expires_in })
                });
            if let Some(d) = done.lock().ok().and_then(|mut g| g.take()) {
                d.resolve(res);
            }
        },
        move |_| {
            if let Some(d) = done_err.lock().ok().and_then(|mut g| g.take()) {
                d.resolve(None);
            }
        },
    )
}

fn valid_rpc_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#' | '%'))
}

/// `Server.RpcAsync(rpcId, method, input?, options?)`: `POST /api/rpc/<rpcId>/<method>`.
pub(super) fn rpc_spec(
    ctx: &mut HostCtx<'_>,
    rpc_id: String,
    method: String,
    input: Option<Val>,
    options: Option<spec::ServerRequestOptions>,
    done: TypedCompleter<spec::ServerResponse>,
    app_half: bool,
) -> JsResult<()> {
    let (rpc_id, method) = (rpc_id.trim(), method.trim());
    if !valid_rpc_segment(rpc_id) || !valid_rpc_segment(method) {
        done.resolve(spec::ServerResponse {
            ok: false,
            status: 0,
            json: None,
            text: String::new(),
            error: Some("invalid rpcId or method segment".into()),
        });
        return Ok(());
    }
    let (explicit_server, params) = server_opts_from_spec(options);
    // `packages/protocol/src/groups/rpc.ts:7-18`, `packages/server/src/handlers/rpc.ts:8-12`:
    // RPC POST bodies wrap the argument under `{ "input": ... }` (or `{}` when omitted).
    let body = Some(match input {
        None => serde_json::json!({}),
        Some(v) => serde_json::json!({ "input": Data::from_val(ctx, v).to_json() }),
    });
    let path = format!(
        "/api/rpc/{}/{}",
        super::session::encode_uri(rpc_id),
        super::session::encode_uri(method),
    );
    dispatch_server_response(
        app_half,
        false,
        explicit_server,
        "POST".to_owned(),
        path,
        body,
        params,
        done.into_raw(),
    )
}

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

fn send(r: &spec::HttpRequest, req_bytes: Option<Vec<u8>>, done: Completer) {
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
    // Bypass HTTP_PROXY for loopback targets (127.0.0.1, localhost, [::1]) so SSH/WSL
    // /api/info probes never leak Basic auth credentials to an outbound proxy; keep OS TLS
    // roots configured on non-loopback requests so `http://` -> `https://` redirects verify.
    let config = net_trust::with_external_buffers(if is_loopback(&r.url) {
        net_trust::agent_config_for(&r.url).proxy(None)
    } else {
        net_trust::agent_config()
    })
    .timeout_global(Some(timeout))
    .http_status_as_error(false);
    let agent = net_trust::build_agent(config.build());
    let method = r.method.map_or("GET", |m| m.as_str());
    let mut req = ureq::http::Request::builder().method(method).uri(r.url.as_str());
    for (k, v) in r.headers.iter().flatten() {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(auth) = &r.basic_auth {
        use base64::Engine as _;
        let token = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", auth.user, auth.password));
        req = req.header("authorization", format!("Basic {token}"));
    }
    let sent = if let Some(bytes) = req_bytes {
        req.body(bytes).map(|req| agent.run(req))
    } else if let Some(json) = &r.json {
        req = req.header("content-type", "application/json");
        req.body(json.to_string()).map(|req| agent.run(req))
    } else if let Some(body) = &r.body {
        req.body(body.clone()).map(|req| agent.run(req))
    } else {
        req.body(()).map(|req| agent.run(req))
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
        match resp.body_mut().with_config().limit(MAX_HTTP_BINARY_BYTES).read_to_vec() {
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
        match resp.body_mut().with_config().limit(MAX_HTTP_TEXT_BYTES).read_to_string() {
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

pub(super) fn save_download_spec(
    name: String,
    content: String,
    done: TypedCompleter<spec::SaveResult>,
) {
    let persists = cx::with_app(App::persists).unwrap_or(false);
    let saved = if persists {
        opencode_kit::client::save_download(&name, &content)
    } else {
        Err("This window doesn't save files".to_owned())
    };
    done.resolve(match saved {
        Ok(path) => spec::SaveResult { path: Some(path), error: None },
        Err(e) => spec::SaveResult { path: None, error: Some(e) },
    });
}
