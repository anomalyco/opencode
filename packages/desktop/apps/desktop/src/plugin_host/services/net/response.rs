//! `Server.RequestAsync` dispatch: routes a request to the target server and settles the
//! promise with the normalized response.

use opencode_kit::client::Server;
use opencode_kit::model::ModelRef;
use opencode_plugin_runtime::bindings::EncodeData as _;
use opencode_plugin_runtime::js::{Completer, Data, JsError, JsResult, encode_uri, json_into_data, map};
use opencode_plugin_spec as spec;

use super::ServerReqParams;
use super::super::fs_net_adapter::{fs_net_env, with_host_opt};
use super::super::fs_net_host::{GoalSettlementSink, PluginFsNetHost, SwitchFailHook};

type GoalProbe = (String, String, u64, GoalSettlementSink);

struct GoalResumeChoice {
    session: String,
    agent: Option<String>,
    model: Option<ModelRef>,
    on_switch_fail: Option<SwitchFailHook>,
}

enum DispatchPlan {
    ProceedNoSwitch,
    SwitchAndProceed(GoalResumeChoice),
    Abort(&'static str),
}

struct PendingServerRequest {
    srv: Server,
    resolve_local: bool,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
    params: ServerReqParams,
    done: Completer,
    goal_probe: Option<GoalProbe>,
    resume_choice: Option<GoalResumeChoice>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_server_response(
    app_half: bool,
    is_builtin_goal: bool,
    origin_server: Option<&str>,
    explicit_server: Option<String>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
    params: ServerReqParams,
    done: Completer,
) -> JsResult<()> {
    let explicit_server = match super::enforce_server_scope(origin_server, explicit_server, &path) {
        Ok(target) => target,
        Err(msg) => {
            done.complete(server_err(msg));
            return Ok(());
        }
    };
    let path = if explicit_server.is_none() && app_half && !path.starts_with("local:") {
        format!("local:{path}")
    } else {
        path
    };
    let mut done = Some(done);
    with_host_opt(|host| {
        let Some(done) = done.take() else { return };
        if let Some(target) = explicit_server {
            let stripped = path.strip_prefix("local:").map(str::to_owned);
            let clean = stripped.unwrap_or(path);
            match host.live_server_for_target(&target) {
                Some(srv) => {
                    opencode_plugin_runtime::tasks::run_async(finish_server_request(
                        PendingServerRequest {
                            srv, resolve_local: super::is_local_alias(&target), method, path: clean,
                            body, params, done, goal_probe: None, resume_choice: None,
                        },
                    ));
                }
                None => done.complete(server_err(format!("Server {target:?} is not connected"))),
            }
            return;
        }
        let local = path.starts_with("local:");
        let own_server = fs_net_env().own_server;
        if !host.live() && (!local || own_server().is_none()) {
            let error = if local { "This app has no local server" } else { "This window has no server" };
            done.complete(server_err(error.into()));
            return;
        }
        let own = own_server();
        let stripped = path.strip_prefix("local:").map(str::to_owned);
        match (stripped, own) {
            (Some(local), Some(own)) => {
                opencode_plugin_runtime::tasks::run_async(finish_server_request(
                    PendingServerRequest {
                        srv: own, resolve_local: true, method, path: local, body, params, done,
                        goal_probe: None, resume_choice: None,
                    },
                ));
            }
            (local, _) => {
                let is_local = local.is_some();
                let path = local.unwrap_or(path);
                let Some(srv) = host.live_server_cloned() else {
                    let error = if is_local {
                        "This app has no local server"
                    } else {
                        "This window has no server"
                    };
                    done.complete(server_err(error.into()));
                    return;
                };
                let resolve_local = is_local || host.active_is_own_server();
                if let Some((session, server_id)) =
                    goal_resume_target(host, is_builtin_goal, &method, &path, body.as_ref())
                {
                    // Re-read and track the commit synchronously on the UI thread right before
                    // spawning the switch requests so a selection change or SSE update before
                    // `app.later` runs cannot dispatch a stale switch (nor let an agent-only echo
                    // wipe a staged model override). Track via `track_pick_commit` rather than
                    // `note_pick`, because plugin requests bypass `App::unsent` and `settle_picks`
                    // would cancel a `SENT_PICKS` entry before switch echoes land; record
                    // `note_switched` at dispatch time alongside it (matching `App::note_pick`) so
                    // an in-flight A -> B -> A pick is kept, leaving `last_switched` alone on
                    // failure and cancelling only the tracked commit.
                    host.defer(Box::new(move |s: &mut dyn PluginFsNetHost| {
                        let choice = match prepare_goal_resume(s, &session, &server_id) {
                            DispatchPlan::ProceedNoSwitch => None,
                            DispatchPlan::SwitchAndProceed(choice) => Some(choice),
                            DispatchPlan::Abort(error) => {
                                done.complete(server_err(error.into()));
                                return;
                            }
                        };
                        opencode_plugin_runtime::tasks::run_async(finish_server_request(
                            PendingServerRequest {
                                srv, resolve_local, method, path, body, params, done,
                                goal_probe: None, resume_choice: choice,
                            },
                        ));
                    }));
                    return;
                }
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
                    let srv_id = host.active_server_id();
                    let epoch = host.goal_epoch();
                    let queue = host.goal_settlement_sink();
                    Some((srv_id, sid, epoch, queue))
                })
                .flatten();
                opencode_plugin_runtime::tasks::run_async(finish_server_request(
                    PendingServerRequest {
                        srv, resolve_local, method, path, body, params, done,
                        goal_probe, resume_choice: None,
                    },
                ));
            }
        }
    })
    .ok_or_else(|| JsError::runtime("Server.RequestAsync needs a window"))?;
    Ok(())
}

fn goal_resume_target(
    host: &dyn PluginFsNetHost,
    is_builtin_goal: bool,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Option<(String, String)> {
    if !is_builtin_goal || normalize_method(method) != "POST" {
        return None;
    }
    let body = body?;
    if body["name"].as_str() != Some("goal") || body["text"].as_str() != Some("resume") {
        return None;
    }
    let sid = host.active_session_id().filter(|s| !s.is_empty())?;
    let expected = format!("/api/session/{}/command", encode_uri(sid));
    if path.split('?').next() != Some(expected.as_str()) {
        return None;
    }
    let (agent, model) = host.picked_choice();
    if agent.is_none() && model.is_none() {
        return None;
    }
    let srv_id = host.active_server_id();
    Some((sid.to_owned(), srv_id))
}

fn prepare_goal_resume(host: &mut dyn PluginFsNetHost, sid: &str, srv_id: &str) -> DispatchPlan {
    if !host.live() {
        return DispatchPlan::Abort("This window has no server");
    }
    if host.active_session_id() != Some(sid) || host.active_server_id() != srv_id {
        return DispatchPlan::Abort("Active session or server changed before goal resume");
    }
    let (agent, model) = host.picked_choice();
    if agent.is_none() && model.is_none() {
        return DispatchPlan::ProceedNoSwitch;
    }
    let on_switch_fail = host.commit_goal_resume_pick(sid, agent.as_deref(), model.as_ref());
    DispatchPlan::SwitchAndProceed(GoalResumeChoice {
        session: sid.to_owned(),
        agent,
        model,
        on_switch_fail,
    })
}

async fn apply_goal_resume_choice(
    srv: &Server,
    session: &str,
    agent: Option<&str>,
    model: Option<&ModelRef>,
) -> Result<(), String> {
    if let Some(agent) = agent {
        srv.switch_agent(session, agent).await.map_err(|e| e.to_string())?;
    }
    if let Some(model) = model {
        srv.switch_model(session, model).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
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

type PluginResponse = (u16, Option<serde_json::Value>, String);

#[cold]
#[inline(never)]
fn fail_resume_choice(on_switch_fail: Option<SwitchFailHook>, error: String, done: Completer) {
    if let Some(on_fail) = on_switch_fail {
        on_fail();
    }
    done.complete(server_err(error));
}

#[inline(never)]
fn complete_get_response(
    answer: Result<String, opencode_kit::wire_error::WireError>,
    done: Completer,
) {
    done.complete(match answer {
        Ok(text) => {
            let json = opencode_kit::json::from_str::<serde_json::Value>(&text).ok();
            map([
                ("ok", Data::Bool(true)),
                ("status", Data::Integer(200)),
                ("json", json.map_or(Data::Nil, json_into_data)),
                ("text", Data::String(text)),
            ])
        }
        Err(e) => server_err(e.to_string()),
    });
}

#[inline(never)]
fn complete_plugin_response(
    result: Result<PluginResponse, String>,
    goal_probe: Option<GoalProbe>,
    done: Completer,
) {
    match result {
        Ok((status, json, text)) => {
            let ok = (200..300).contains(&status);
            if ok
                && let Some((srv_id, sid, epoch, queue)) = goal_probe
                && let Some(is_empty) = goal_response_is_empty(json.as_ref())
            {
                queue.push(srv_id, sid, epoch, is_empty);
            }
            let err = (!ok).then(|| {
                json.as_ref()
                    .and_then(|v| v["message"].as_str().or_else(|| v["error"].as_str()))
                    .map_or_else(|| format!("HTTP {status}"), str::to_owned)
            });
            done.complete(map([
                ("ok", Data::Bool(ok)),
                ("status", Data::Integer(i64::from(status))),
                ("json", json.map_or(Data::Nil, json_into_data)),
                ("text", Data::String(text)),
                ("error", err.map_or(Data::Nil, Data::String)),
            ]));
        }
        Err(e) => done.complete(server_err(e)),
    }
}

async fn finish_server_request(req: PendingServerRequest) {
    let PendingServerRequest {
        srv, resolve_local, method, path, body, params, done, goal_probe, resume_choice,
    } = req;
    let srv = if resolve_local {
        match (fs_net_env().resolve_own_server)(Some(srv)) {
            Ok(srv) => srv,
            Err(e) => {
                fail_resume_choice(resume_choice.and_then(|c| c.on_switch_fail), e, done);
                return;
            }
        }
    } else {
        srv
    };
    let m = normalize_method(&method);
    let custom =
        params.directory.is_some() || !params.headers.is_empty() || params.timeout.is_some();
    if m == "GET" && !custom {
        complete_get_response(srv.get_text_ready(&path).await, done);
        return;
    }
    if let Some(choice) = resume_choice
        && let Err(e) = apply_goal_resume_choice(
            &srv,
            &choice.session,
            choice.agent.as_deref(),
            choice.model.as_ref(),
        )
        .await
    {
        fail_resume_choice(choice.on_switch_fail, e, done);
        return;
    }
    let result = srv
        .plugin_request(
            m,
            &path,
            body,
            params.directory.as_deref(),
            &params.headers,
            params.timeout,
        )
        .await;
    complete_plugin_response(result, goal_probe, done);
}
