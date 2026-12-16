//! `Server.RequestAsync` dispatch: routes a request to the target server and settles the
//! promise with the normalized response.

use opencode_kit::model::ModelRef;
use opencode_plugin_runtime::bindings::EncodeData as _;
use opencode_plugin_spec as spec;

use std::sync::Arc;

use super::super::{Completer, Data, JsError, JsResult, json_to_data, map};
use super::ServerReqParams;
use crate::App;
use crate::pickers::{CommitTarget, PickerHost, Selection, normalized_variant};
use crate::plugin_host::cx;
use crate::plugin_host::runtime::event_wakes::GoalSettlementQueue;

type GoalProbe = (String, String, u64, Arc<GoalSettlementQueue>);

struct GoalResumeChoice {
    session: String,
    agent: Option<String>,
    model: Option<ModelRef>,
    on_switch_failed: Option<Box<dyn FnOnce() + Send>>,
}

struct PendingGoalResume {
    session: String,
    agent: Option<String>,
    model: Option<ModelRef>,
    commit: Option<(Arc<Selection>, CommitTarget)>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_server_response(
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
            let key = super::super::session::resolve_server_key(&target);
            let stripped = path.strip_prefix("local:").map(str::to_owned);
            let clean = stripped.unwrap_or(path);
            match super::super::session::live_server(app, &key) {
                Some(srv) => {
                    crate::plugin_host::tasks::run(move || {
                        finish_server_request(
                            &srv, &method, &clean, body, &params, done, None, None,
                        );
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
                    finish_server_request(
                        &own, &method, &local, body, &params, done, None, None,
                    );
                });
            }
            (local, _) => {
                let is_local = local.is_some();
                let path = local.unwrap_or(path);
                let Some(srv) = app.live_server_cloned() else {
                    let error = if is_local {
                        "This app has no local server"
                    } else {
                        "This window has no server"
                    };
                    done.complete(server_err(error.into()));
                    return;
                };
                if let Some(pending) =
                    pending_goal_resume(app, is_builtin_goal, &method, &path, body.as_ref())
                {
                    // Track the commit and `last_switched` on the UI thread before spawning
                    // the switch requests so an intermediate agent-only SSE echo cannot wipe
                    // a staged model override. Track directly rather than via `note_pick`,
                    // because plugin requests bypass `App::unsent` and `settle_picks` would
                    // cancel a `SENT_PICKS` entry before the switch echoes arrive.
                    app.later(Box::new(move |s: &mut App, _| {
                        let on_switch_failed = pending.commit.and_then(|(edit, target)| {
                            let still_held = s
                                .composer_ext
                                .pickers
                                .selections
                                .submitted(
                                    &pending.session,
                                    pending.agent.as_deref(),
                                    pending.model.as_ref(),
                                )
                                .is_some_and(|cur| Arc::ptr_eq(&cur, &edit));
                            if !still_held {
                                return None;
                            }
                            s.composer_ext
                                .pickers
                                .selections
                                .track_commit(&pending.session, target);
                            let deliver = s.deliverer();
                            let scope = pending.session.clone();
                            let cancel: Box<dyn FnOnce() + Send> = Box::new(move || {
                                deliver(Box::new(move |s: &mut App, _| {
                                    s.composer_ext
                                        .pickers
                                        .selections
                                        .cancel_commit(&scope, &edit);
                                }));
                            });
                            Some(cancel)
                        });
                        if let Some(model) = pending.model.clone() {
                            s.composer_ext.pickers.note_switched(&pending.session, model);
                        }
                        let choice = GoalResumeChoice {
                            session: pending.session,
                            agent: pending.agent,
                            model: pending.model,
                            on_switch_failed,
                        };
                        crate::plugin_host::tasks::run(move || {
                            finish_server_request(
                                &srv,
                                &method,
                                &path,
                                body,
                                &params,
                                done,
                                None,
                                Some(choice),
                            );
                        });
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
                    let srv_id = super::super::session::server_id(crate::servers::runtime::active(app));
                    let epoch = crate::plugin_host::dormant::goal_epoch(app);
                    let queue = crate::plugin_host::runtime::event_wakes::goal_settlement_queue(app);
                    Some((srv_id, sid, epoch, queue))
                })
                .flatten();
                crate::plugin_host::tasks::run(move || {
                    finish_server_request(
                        &srv, &method, &path, body, &params, done, goal_probe, None,
                    );
                });
            }
        }
    })
    .ok_or_else(|| JsError::runtime("Server.RequestAsync needs a window"))?;
    Ok(())
}

fn pending_goal_resume(
    app: &App,
    is_builtin_goal: bool,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Option<PendingGoalResume> {
    if !is_builtin_goal || normalize_method(method) != "POST" {
        return None;
    }
    let body = body?;
    if body["name"].as_str() != Some("goal") || body["text"].as_str() != Some("resume") {
        return None;
    }
    let sid = app.active_session_id().filter(|s| !s.is_empty())?;
    let expected = format!("/api/session/{}/command", super::super::session::encode_uri(sid));
    if path.split('?').next() != Some(expected.as_str()) {
        return None;
    }
    let (agent, model) = PickerHost::picked_choice(app);
    if agent.is_none() && model.is_none() {
        return None;
    }
    let pickers = &app.composer_ext.pickers;
    let commit = pickers.selections.submitted(sid, agent.as_deref(), model.as_ref()).map(|held| {
        let resolved = pickers.resolve_selection((*held).clone());
        let agent_enabled = PickerHost::picker_agent_enabled(app) || app.subagent_page().is_some();
        let target_agent = match agent.as_deref().filter(|a| !a.is_empty()) {
            Some(a) => a.to_owned(),
            None => pickers.effective_agent(&resolved.agent, agent_enabled).to_owned(),
        };
        let mut target_model =
            model.as_ref().filter(|m| !m.id.is_empty()).cloned().unwrap_or(resolved.model);
        target_model.variant = normalized_variant(&target_model.variant).to_owned();
        (held, CommitTarget { agent: target_agent, model: target_model })
    });
    Some(PendingGoalResume { session: sid.to_owned(), agent, model, commit })
}

fn apply_goal_resume_choice(
    srv: &opencode_kit::client::Server,
    choice: &GoalResumeChoice,
) -> Result<(), String> {
    if let Some(agent) = &choice.agent {
        srv.switch_agent(&choice.session, agent).map_err(|e| e.to_string())?;
    }
    if let Some(model) = &choice.model {
        srv.switch_model(&choice.session, model).map_err(|e| e.to_string())?;
    }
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

#[allow(clippy::too_many_arguments)]
fn finish_server_request(
    srv: &opencode_kit::client::Server,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    params: &ServerReqParams,
    done: Completer,
    goal_probe: Option<GoalProbe>,
    resume_choice: Option<GoalResumeChoice>,
) {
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
        return;
    }
    if let Some(choice) = resume_choice
        && let Err(e) = apply_goal_resume_choice(srv, &choice)
    {
        if let Some(on_failed) = choice.on_switch_failed {
            on_failed();
        }
        done.complete(server_err(e));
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
                ("json", json.as_ref().map_or(Data::Nil, json_to_data)),
                ("text", Data::String(text)),
                ("error", err.map_or(Data::Nil, Data::String)),
            ]));
        }
        Err(e) => {
            done.complete(server_err(e));
        }
    }
}
