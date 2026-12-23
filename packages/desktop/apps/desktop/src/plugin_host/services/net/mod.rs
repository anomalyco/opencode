//! Requests off the UI thread: `Server.RequestAsync`, `Server.PairAsync`, `Server.RpcAsync`,
//! `Http.FetchAsync` (text & binary `Uint8Array`), and Workspace's files and downloads. Each
//! returns a native JS `Promise` settled when the worker finishes.

mod http;
mod response;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use opencode_plugin_runtime::bindings::{TypedCompleter, services::{http as http_binding, server as server_binding}};
use opencode_plugin_spec as spec;

use opencode_plugin_runtime::js::{Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_str, arg_val, async_method, encode_uri};

pub use super::fs_net_adapter::build_http as build;
pub(super) use super::fs_net_adapter::{attach_server_asyncs, pair_spec, rpc_spec};
use super::fs_net_adapter::{fs_net_env, with_host, with_host_opt};
use super::fs_net_host::{Caller, RequireCap};
use response::dispatch_server_response;

pub(super) fn build_http_host(ctx: &mut HostCtx<'_>, half: spec::Half, obj: Val) -> JsResult<()> {
    http_binding::register(ctx, obj, half, Rc::new(http::HttpHost))
}

/// The apps that open a path, where the server the window works against shares this
/// machine's files (`session.server.local`); none on another machine's.
pub(super) fn open_in_apps() -> JsResult<Vec<spec::OpenInApp>> {
    with_host("Workspace.OpenInApps", |host| {
        Ok(host
            .open_in_apps()
            .into_iter()
            .map(|(id, name)| spec::OpenInApp { id: id.to_owned(), name: name.to_owned() })
            .collect())
    })
}

/// `Workspace.Relative(path, directory)` with OS-level `verify_within_root` confinement.
pub(super) fn relative_path(path: String, directory: String) -> JsResult<Option<String>> {
    let Some(rel) = (fs_net_env().relative_path)(&path, &directory) else {
        return Ok(None);
    };
    // On local live servers, require OS-level `verify_within_root` as final authority
    // (blocking symlink/junction escapes, non-fixed drives, and path differentials).
    let verified = with_host("Workspace.Relative", |host| {
        #[cfg(not(target_arch = "wasm32"))]
        if host.can_reveal_outside() && host.live() {
            let abs = opencode_kit::path::absolute(&directory, &rel);
            return Ok(browser_policy::verify_within_root(&abs, &directory, false).is_some());
        }
        let _ = host;
        Ok(true)
    })?;
    Ok(verified.then_some(rel))
}

/// Constrains server/RPC requests from a remote package plugin to its originating server so
/// neither an explicit `options.server` nor the `local:` prefix (or `app_half`'s default) can
/// reach the local sidecar or a different remote server.
pub(super) fn validate_server_path(path: &str) -> Result<(), String> {
    let clean = path.strip_prefix("local:").unwrap_or(path);
    if !clean.starts_with('/')
        || clean.starts_with("//")
        || clean.contains('\\')
        || clean.bytes().any(|b| b.is_ascii_control())
    {
        return Err(format!("Server request path must start with '/': {path:?}"));
    }
    Ok(())
}

pub(super) fn enforce_server_scope(
    origin_server: Option<&str>,
    explicit_server: Option<String>,
    path: &str,
) -> Result<Option<String>, String> {
    validate_server_path(path)?;
    let Some(origin) = origin_server else {
        return Ok(explicit_server);
    };
    let norm = origin.trim_end_matches('/');
    let is_own = (fs_net_env().own_server)().is_some_and(|s| s.base.trim_end_matches('/') == norm);
    if path.starts_with("local:") && !is_own {
        return Err("Remote plugin cannot target the local server".to_owned());
    }
    if let Some(ref target) = explicit_server {
        let local_alias = is_own && is_local_alias(target);
        if !local_alias && target.trim_end_matches('/') != norm {
            return Err(format!("Remote plugin cannot target server {target:?}"));
        }
    }
    Ok(Some(norm.to_owned()))
}

/// Attaches handwritten `RequestAsync` onto the `Server` service object (lenient method-case
/// normalization and unknown-method fallback to `POST`).
pub(super) fn attach_server_asyncs_host(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    app_half: bool,
    is_builtin_goal: bool,
    origin_server: Option<Arc<str>>,
    require_cap: RequireCap,
) -> JsResult<()> {
    async_method(ctx, obj, server_binding::KEY_REQUEST_ASYNC.as_str(), move |ctx, args, done| {
        request(ctx, args, done, &require_cap, app_half, is_builtin_goal, origin_server.as_deref())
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
            opencode_plugin_runtime::js::decode_data(&Data::from_val(ctx, options))
                .map_err(|e| JsError::runtime(format!("ServerRequestOptions: {e}")))?,
        )
    };
    Ok(server_opts_from_spec(opts))
}

pub(super) fn is_local_alias(target: &str) -> bool {
    matches!(
        target,
        opencode_kit::servers::ServerScope::LOCAL | opencode_kit::servers::ServerKey::SIDECAR
    )
}

fn dispatch_server(
    app_half: bool,
    origin_server: Option<&str>,
    explicit_server: Option<String>,
    path: String,
    work: impl FnOnce(opencode_kit::client::Server, String) -> opencode_kit::async_task::BoxFuture<'static, ()> + Send + 'static,
    on_unavailable: impl FnOnce(String) + Send + 'static,
) -> JsResult<()> {
    let explicit_server = match enforce_server_scope(origin_server, explicit_server, &path) {
        Ok(target) => target,
        Err(msg) => {
            on_unavailable(msg);
            return Ok(());
        }
    };
    let path = if explicit_server.is_none() && app_half && !path.starts_with("local:") {
        format!("local:{path}")
    } else {
        path
    };
    let mut work = Some(work);
    let mut on_unavailable = Some(on_unavailable);
    with_host_opt(|host| {
        let (Some(work), Some(on_unavailable)) = (work.take(), on_unavailable.take()) else {
            return;
        };
        let (srv, clean, resolve_local) = if let Some(target) = explicit_server {
            let stripped = path.strip_prefix("local:").map(str::to_owned);
            let clean = stripped.unwrap_or(path);
            let Some(srv) = host.live_server_for_target(&target) else {
                on_unavailable(format!("Server {target:?} is not connected"));
                return;
            };
            (srv, clean, is_local_alias(&target))
        } else {
            let local = path.starts_with("local:");
            let own_server = fs_net_env().own_server;
            if !host.live() && (!local || own_server().is_none()) {
                let error = if local { "This app has no local server" } else { "This window has no server" };
                on_unavailable(error.into());
                return;
            }
            let own = own_server();
            let stripped = path.strip_prefix("local:").map(str::to_owned);
            match (stripped, own) {
                (Some(local), Some(own)) => (own, local, true),
                (local, _) => {
                    let is_local = local.is_some();
                    let path = local.unwrap_or(path);
                    let Some(srv) = host.live_server_cloned() else {
                        let error = if is_local {
                            "This app has no local server"
                        } else {
                            "This window has no server"
                        };
                        on_unavailable(error.into());
                        return;
                    };
                    (srv, path, is_local || host.active_is_own_server())
                }
            }
        };
        let resolve_own = resolve_local.then_some(fs_net_env().resolve_own_server);
        opencode_plugin_runtime::tasks::run_async(async move {
            let srv = match resolve_own {
                Some(resolve) => match resolve(Some(srv)) {
                    Ok(srv) => srv,
                    Err(err) => {
                        on_unavailable(err);
                        return;
                    }
                },
                None => srv,
            };
            work(srv, clean).await;
        });
    })
    .ok_or_else(|| JsError::runtime("Server request needs a window"))?;
    Ok(())
}

/// `Server.RequestAsync(method, path, body?, options?)`.
fn request(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
    require_cap: &RequireCap,
    app_half: bool,
    is_builtin_goal: bool,
    origin_server: Option<&str>,
) -> JsResult<()> {
    let method = arg_str(ctx, args, 0)?;
    if !matches!(method.trim().to_ascii_uppercase().as_str(), "GET" | "HEAD") {
        require_cap(spec::Capability::ServerWrite, "Server.RequestAsync")?;
    }
    let path = arg_str(ctx, args, 1)?;
    let body_val = arg_val(args, 2);
    let options = arg_val(args, 3);
    let (explicit_server, params) = decode_server_opts(ctx, options)?;
    let body = if body_val.is_nullish() {
        None
    } else {
        Some(Data::from_val(ctx, body_val).to_json())
    };
    dispatch_server_response(app_half, is_builtin_goal, origin_server, explicit_server, method, path, body, params, done)
}

/// `Server.PairAsync(options?)`: calls `POST /api/pair` on the target server.
pub(super) fn pair_spec_host(
    caller: Caller<'_>,
    options: Option<spec::ServerRequestOptions>,
    done: TypedCompleter<Option<spec::PairingCode>>,
    app_half: bool,
) -> JsResult<()> {
    caller.require(spec::Capability::ServerWrite, "Server.PairAsync")?;
    let (explicit_server, params) = server_opts_from_spec(options);
    let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let done_err = done.clone();
    dispatch_server(
        app_half,
        caller.server,
        explicit_server,
        "/api/pair".to_owned(),
        move |srv, clean| Box::pin(async move {
            let res = srv
                .plugin_request(
                    "POST",
                    &clean,
                    None,
                    params.directory.as_deref(),
                    &params.headers,
                    params.timeout,
                )
                .await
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
        }),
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
#[allow(clippy::too_many_arguments)]
pub(super) fn rpc_spec_host(
    ctx: &mut HostCtx<'_>,
    caller: Caller<'_>,
    rpc_id: String,
    method: String,
    input: Option<Val>,
    options: Option<spec::ServerRequestOptions>,
    done: TypedCompleter<spec::ServerResponse>,
    app_half: bool,
) -> JsResult<()> {
    if !caller.allows(spec::Capability::ServerRpc) && !caller.allows(spec::Capability::ServerWrite) {
        caller.require(spec::Capability::ServerRpc, "Server.RpcAsync")?;
    }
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
    let path = format!("/api/rpc/{}/{}", encode_uri(rpc_id), encode_uri(method));
    dispatch_server_response(
        app_half,
        false,
        caller.server,
        explicit_server,
        "POST".to_owned(),
        path,
        body,
        params,
        done.into_raw(),
    )
}

pub(super) fn save_download_spec(
    name: String,
    content: String,
    done: TypedCompleter<spec::SaveResult>,
) {
    let persists = with_host_opt(|host| host.persists()).unwrap_or(false);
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
