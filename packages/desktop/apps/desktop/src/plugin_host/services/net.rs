//! Requests off the UI thread: `Server.RequestAsync`, `Server.PairAsync`, `Server.RpcAsync`,
//! `Http.FetchAsync` (text & binary `Uint8Array`), and Workspace's files and downloads. Each
//! returns a native JS `Promise` settled when the worker finishes.

use std::rc::Rc;
use std::time::Duration;

use opencode_plugin_spec as spec;

use super::{
    Completer, Data, HostCtx, JsError, JsResult, Val, arg_opt_i64, arg_str, arg_val, async_method,
    bytes_of, data_to_val, json_to_data, lazy_signals, make_bytes, map, method,
};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Kind;
use crate::plugin_host::vm::Vmx;

const MAX_HTTP_TEXT_BYTES: u64 = 16 << 20;
const MAX_HTTP_BINARY_BYTES: u64 = 64 << 20;

const FETCH_BYTES_JS: &str = r#"
return (function(rawFetch, take) {
  return function(req) {
    return rawFetch(req).then(function(res) {
      if (res != null && typeof res === "object" && res._bytesToken != null) {
        res.bytes = take(res._bytesToken);
        delete res._bytesToken;
      }
      return res;
    });
  };
});
"#;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    match name {
        "Http" => {
            let holder = ctx.new_object(1);
            let stash = vmx.half.bytes_stash.clone();
            let v_vm = vmx.clone();
            async_method(ctx, holder, "raw", move |ctx, args, done| {
                fetch(ctx, args, done, &stash, v_vm.vm.get())
            })?;
            let k_raw = ctx.key("raw");
            let raw_fetch = ctx.obj_get(holder, k_raw).unwrap_or(Val::UNDEFINED);

            let stash = vmx.half.bytes_stash.clone();
            let take = ctx.new_local_fn("take_http_bytes", move |ctx, args| {
                let token = arg_opt_i64(args, 0).map_err(|e| e.to_val(ctx))?;
                let Some(tok) = token.filter(|&t| t > 0) else {
                    return Ok(Val::NULL);
                };
                match stash.take(tok as u64) {
                    Some(bytes) => Ok(make_bytes(ctx, &bytes)),
                    None => Ok(Val::NULL),
                }
            });
            let wrap = opencode_plugin_runtime::chunk::eval_call(
                ctx,
                "=Http.FetchAsync",
                FETCH_BYTES_JS,
                &[raw_fetch, take],
            )?;
            let k_fetch = ctx.key("FetchAsync");
            ctx.obj_set(obj, k_fetch, wrap);
            Ok(())
        }
        _ => {
            async_method(ctx, obj, "ReadFileAsync", read_file)?;
            async_method(ctx, obj, "SaveDownloadAsync", save_download)?;
            // The apps that open a path, where the server the window works against shares this
            // machine's files (`session.server.local`); none on another machine's.
            method(ctx, obj, "OpenInApps", |ctx, _| {
                super::with_app("Workspace.OpenInApps", |app| {
                    let apps: Vec<Data> = crate::open_in::apps_for_plugin(app)
                        .into_iter()
                        .map(|(id, name)| {
                            map([
                                ("id", Data::String(id.to_owned())),
                                ("name", Data::String(name.to_owned())),
                            ])
                        })
                        .collect();
                    Ok(data_to_val(ctx, &Data::List(apps)))
                })
            });
            let q = vmx.half.id.clone();
            method(ctx, obj, "OpenIn", move |ctx, args| {
                let app = arg_str(ctx, args, 0)?;
                let path = arg_str(ctx, args, 1)?;
                cx::ask(&q, cx::Request::OpenIn { app, path });
                Ok(Val::UNDEFINED)
            });
            method(ctx, obj, "Relative", |ctx, args| {
                let path = arg_str(ctx, args, 0)?;
                let directory = arg_str(ctx, args, 1)?;
                let Some(rel) = crate::tool_open::relative(&path, &directory) else {
                    return Ok(Val::NULL);
                };
                // On local live servers, require OS-level `verify_within_root` as final authority
                // (blocking symlink/junction escapes, non-fixed drives, and path differentials).
                let verified = super::with_app("Workspace.Relative", |app| {
                    #[cfg(not(target_arch = "wasm32"))]
                    if app.can_reveal_outside() && app.live() {
                        let abs = opencode_kit::path::absolute(&directory, &rel);
                        return Ok(browser_policy::verify_within_root(&abs, &directory, false)
                            .is_some());
                    }
                    let _ = app;
                    Ok(true)
                })?;
                Ok(if verified { ctx.new_str(&rel) } else { Val::NULL })
            });
            lazy_signals(ctx, vmx, obj, "Workspace", &["FileChanged", "Removed"])
        }
    }
}

/// Attaches `RequestAsync`, `PairAsync`, and `RpcAsync` onto the `Server` service object.
pub(super) fn attach_server_asyncs(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    obj: Val,
) -> JsResult<()> {
    let app_half = vmx.half.kind == Kind::App;
    async_method(ctx, obj, "RequestAsync", move |ctx, args, done| {
        request(ctx, args, done, app_half)
    })?;
    async_method(ctx, obj, "PairAsync", move |ctx, args, done| {
        pair(ctx, args, done, app_half)
    })?;
    async_method(ctx, obj, "RpcAsync", move |ctx, args, done| {
        rpc(ctx, args, done, app_half)
    })
}

struct ServerReqParams {
    directory: Option<String>,
    headers: Vec<(String, String)>,
    timeout: Option<Duration>,
}

fn decode_server_opts(
    ctx: &HostCtx<'_>,
    options: Val,
) -> JsResult<(Option<String>, ServerReqParams)> {
    let opts: spec::ServerRequestOptions = if options.is_nullish() {
        Default::default()
    } else {
        Data::from_val(ctx, options)
            .decode()
            .map_err(|e| JsError::runtime(format!("ServerRequestOptions: {e}")))?
    };
    let explicit_server = opts.server.filter(|s| !s.is_empty());
    let directory = opts.directory.filter(|s| !s.is_empty());
    let headers: Vec<(String, String)> = opts.headers.unwrap_or_default().into_iter().collect();
    let timeout = opts
        .timeout
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| Duration::from_secs_f64(t.clamp(1.0, 300.0)));
    Ok((explicit_server, ServerReqParams { directory, headers, timeout }))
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
            let clean = path.strip_prefix("local:").map_or_else(|| path.clone(), str::to_owned);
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
        match (path.strip_prefix("local:"), crate::servers::runtime::own_server()) {
            (Some(local), Some(own)) => {
                let local = local.to_owned();
                crate::plugin_host::tasks::run(move || work(&own, local));
            }
            (local, _) => {
                let path = local.map_or(path.clone(), str::to_owned);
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
fn request(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer, app_half: bool) -> JsResult<()> {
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
    dispatch_server_response(app_half, explicit_server, method, path, body, params, done)
}

fn dispatch_server_response(
    app_half: bool,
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
            let clean = path.strip_prefix("local:").map_or_else(|| path.clone(), str::to_owned);
            match super::session::live_server(app, &key) {
                Some(srv) => {
                    crate::plugin_host::tasks::run(move || {
                        finish_server_request(&srv, &method, &clean, body, &params, done);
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
        match (path.strip_prefix("local:"), crate::servers::runtime::own_server()) {
            (Some(local), Some(own)) => {
                let local = local.to_owned();
                crate::plugin_host::tasks::run(move || {
                    finish_server_request(&own, &method, &local, body, &params, done);
                });
            }
            (local, _) => {
                let path = local.map_or(path.clone(), str::to_owned);
                app.job(move |srv| {
                    finish_server_request(srv, &method, &path, body, &params, done);
                    Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
                });
            }
        }
    })
    .ok_or_else(|| JsError::runtime("Server.RequestAsync needs a window"))?;
    Ok(())
}

fn server_err(error: String) -> Data {
    map([
        ("ok", Data::Bool(false)),
        ("status", Data::Integer(0)),
        ("text", Data::String(String::new())),
        ("error", Data::String(error)),
    ])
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

fn finish_server_request(
    srv: &opencode_kit::client::Server,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    params: &ServerReqParams,
    done: Completer,
) {
    let m = normalize_method(method);
    let custom =
        params.directory.is_some() || !params.headers.is_empty() || params.timeout.is_some();
    if m == "GET" && !custom {
        let answer = srv
            .get_text_ready(path)
            .map(|text| (serde_json::from_str::<serde_json::Value>(&text).ok(), text))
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
        return;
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
        }
        Err(e) => done.complete(server_err(e)),
    }
}

/// `Server.PairAsync(options?)`: calls `POST /api/pair` on the target server.
fn pair(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer, app_half: bool) -> JsResult<()> {
    let (explicit_server, params) = decode_server_opts(ctx, arg_val(args, 0))?;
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
                    let expires = obj["expires_in"]
                        .as_i64()
                        .or_else(|| obj["expiresIn"].as_i64())
                        .or_else(|| obj["expires_in"].as_f64().map(|f| f as i64))
                        .or_else(|| obj["expiresIn"].as_f64().map(|f| f as i64))
                        .unwrap_or(300);
                    Some(map([("code", Data::String(code)), ("expiresIn", Data::Integer(expires))]))
                });
            if let Some(d) = done.lock().ok().and_then(|mut g| g.take()) {
                d.complete(res.unwrap_or(Data::Nil));
            }
        },
        move |_| {
            if let Some(d) = done_err.lock().ok().and_then(|mut g| g.take()) {
                d.complete(Data::Nil);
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
fn rpc(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer, app_half: bool) -> JsResult<()> {
    let rpc_id = arg_str(ctx, args, 0)?;
    let method = arg_str(ctx, args, 1)?;
    let input = arg_val(args, 2);
    let options = arg_val(args, 3);
    let (rpc_id, method) = (rpc_id.trim(), method.trim());
    if !valid_rpc_segment(rpc_id) || !valid_rpc_segment(method) {
        done.complete(server_err("invalid rpcId or method segment".into()));
        return Ok(());
    }
    let (explicit_server, params) = decode_server_opts(ctx, options)?;
    // `packages/protocol/src/groups/rpc.ts:7-18`, `packages/server/src/handlers/rpc.ts:8-12`:
    // RPC POST bodies wrap the argument under `{ "input": ... }` (or `{}` when omitted).
    let body = if input.is_nullish() {
        Some(serde_json::json!({}))
    } else {
        Some(serde_json::json!({ "input": Data::from_val(ctx, input).to_json() }))
    };
    let path = format!(
        "/api/rpc/{}/{}",
        super::session::encode_uri(rpc_id),
        super::session::encode_uri(method),
    );
    dispatch_server_response(app_half, explicit_server, "POST".to_owned(), path, body, params, done)
}

/// `Http.FetchAsync(request)`: any URL, off the UI thread; supports text and binary `Uint8Array` bodies.
fn fetch(
    ctx: &mut HostCtx<'_>,
    args: &[Val],
    done: Completer,
    stash: &opencode_plugin_runtime::bytes::ByteStash,
    vm: u64,
) -> JsResult<()> {
    let req_val = arg_val(args, 0);
    let req_bytes = if ctx.is_object(req_val) {
        let k_bytes = ctx.key("bytes");
        match ctx.obj_get(req_val, k_bytes) {
            Some(v) if !v.is_nullish() => Some(
                bytes_of(ctx, v)
                    .ok_or_else(|| JsError::runtime("HttpRequest.bytes must be a Uint8Array or string"))?,
            ),
            _ => None,
        }
    } else {
        None
    };
    let req: spec::HttpRequest = Data::from_val(ctx, req_val)
        .decode()
        .map_err(|e| JsError::runtime(format!("HttpRequest: {e}")))?;
    let stash = stash.clone();
    crate::plugin_host::tasks::run(move || done.complete(send(&req, req_bytes, &stash, vm)));
    Ok(())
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

fn send(
    r: &spec::HttpRequest,
    req_bytes: Option<Vec<u8>>,
    stash: &opencode_plugin_runtime::bytes::ByteStash,
    vm: u64,
) -> Data {
    let timeout = Duration::from_secs_f64(r.timeout.unwrap_or(30.0).max(0.1));
    // Bypass HTTP_PROXY for loopback targets (127.0.0.1, localhost, [::1]) so SSH/WSL
    // /api/info probes never leak Basic auth credentials to an outbound proxy; keep OS TLS
    // roots configured on non-loopback requests so `http://` -> `https://` redirects verify.
    let config = if is_loopback(&r.url) {
        net_trust::agent_config_for(&r.url).proxy(None)
    } else {
        net_trust::agent_config()
    }
    .timeout_global(Some(timeout))
    .http_status_as_error(false);
    let agent: ureq::Agent = config.build().into();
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
        Ok(Err(e)) => return failed(e.to_string()),
        Err(e) => return failed(e.to_string()),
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
            return failed("response exceeds 64 MiB limit".into());
        }
        return match resp.body_mut().with_config().limit(MAX_HTTP_BINARY_BYTES).read_to_vec() {
            Ok(bytes) => {
                let Some(token) = stash.insert(vm, bytes) else {
                    return failed("binary response buffer budget exceeded".into());
                };
                map([
                    ("ok", Data::Bool((200..300).contains(&status))),
                    ("status", Data::Integer(i64::from(status))),
                    ("headers", Data::Map(headers)),
                    ("text", Data::String(String::new())),
                    ("_bytesToken", Data::Integer(token as i64)),
                ])
            }
            Err(e) => failed(e.to_string()),
        };
    }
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
    }
}

fn read_file(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    crate::plugin_host::tasks::run(move || {
        done.complete(match std::fs::read_to_string(&path) {
            Ok(text) => map([("text", Data::String(text))]),
            Err(e) => map([("error", Data::String(format!("{path}: {e}")))]),
        });
    });
    Ok(())
}

fn save_download(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer) -> JsResult<()> {
    let name = arg_str(ctx, args, 0)?;
    let content = arg_str(ctx, args, 1)?;
    let persists = cx::with_app(App::persists).unwrap_or(false);
    let saved = if persists {
        opencode_kit::client::save_download(&name, &content)
    } else {
        Err("This window doesn't save files".to_owned())
    };
    done.complete(match saved {
        Ok(path) => map([("path", Data::String(path))]),
        Err(e) => map([("error", Data::String(e))]),
    });
    Ok(())
}
