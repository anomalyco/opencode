use std::sync::Arc;

use serde_json::{Value, json};

use crate::wire::{
    Reply, Server, Wire, WireOptions, assert_matches, background_shell, background_subagent, child_created, delivered,
    durable_event, ephemeral_event, events, interrupted, lock, permission_asked, reasoning_delta, shell_notice,
    start_session, step_ended, succeeded, text_delta, tokens, tool_called, tool_progress, tool_started, tool_succeeded,
    turn,
};

fn child_work() -> WireOptions {
    WireOptions {
        on_prompt: Some(events(|call| {
            let session = call.session_id.as_str();
            if call.count > 1 {
                return turn(session, &call.id, Vec::new());
            }
            turn(
                session,
                &call.id,
                vec![
                    child_created("ses_child", session, "Explore code"),
                    durable_event("session.execution.started", json!({ "sessionID": "ses_child" })),
                    child_created("ses_grandchild", "ses_child", "Deeper"),
                    tool_started("ses_grandchild", "call_read", "read"),
                    tool_called("ses_grandchild", "call_read", json!({ "path": "/workspace/src/index.ts" })),
                    permission_asked(
                        "ses_grandchild",
                        "perm_child",
                        json!({ "action": "read", "source": { "type": "tool", "messageID": "msg_child", "id": "call_read" } }),
                    ),
                    tool_succeeded("ses_grandchild", "call_read", json!({}), "source"),
                    succeeded("ses_grandchild"),
                    child_created("ses_background", session, "Research"),
                    succeeded("ses_child"),
                ],
            )
        })),
        permission: Some(Arc::new(|_| {
            Reply::Result(json!({ "outcome": { "outcome": "selected", "optionId": "once" } }))
        })),
        ..WireOptions::default()
    }
}

async fn child_sessions(child_session_updates: bool, parent: Value, child: Value) {
    let acp =
        start_session(child_work(), json!({ "_meta": { "opencode/child-session-updates": child_session_updates } }))
            .await;

    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");
    let responded = acp.turn_updates().len();
    acp.server.send(&[
        durable_event("session.execution.started", json!({ "sessionID": "ses_background" })),
        permission_asked(
            "ses_background",
            "perm_background",
            json!({ "action": "read", "metadata": { "path": "/workspace/notes.md" } }),
        ),
        text_delta("ses_background", "msg_background", "late", 0),
        succeeded("ses_background"),
        permission_asked("ses_background", "perm_after_end", json!({ "action": "read" })),
    ]);
    acp.until("child permission replies", || (acp.server.state().replies.len() == 2).then_some(())).await;
    assert_eq!(acp.turn_updates().len(), responded);
    assert_eq!(acp.prompt(&acp.session_id, "again").await.unwrap()["stopReason"], "end_turn");

    let parents: Vec<Value> = acp.turn_updates().into_iter().map(|item| item["update"].clone()).collect();
    assert_matches(&json!(parents), &parent);
    assert_matches(&json!(lock(&acp.child_updates).clone()), &child);
    let grandchild = json!({ "opencode/child-session": { "id": "ses_grandchild", "parentID": "ses_child", "depth": 2, "title": "Deeper" } });
    assert_matches(
        &json!(lock(&acp.permissions).clone()),
        &json!([
            { "sessionId": acp.session_id, "toolCall": { "toolCallId": "ses_grandchild:call_read", "title": "Deeper: /workspace/src/index.ts", "_meta": grandchild } },
            {
                "sessionId": acp.session_id,
                "toolCall": {
                    "toolCallId": "ses_background:perm_background",
                    "title": "Research: /workspace/notes.md",
                    "_meta": { "opencode/child-session": { "id": "ses_background", "parentID": acp.session_id, "depth": 1, "title": "Research" } },
                },
            },
        ]),
    );
    assert_eq!(
        acp.server.state().replies,
        vec![
            json!({ "sessionID": "ses_grandchild", "requestID": "perm_child", "decision": "once" }),
            json!({ "sessionID": "ses_background", "requestID": "perm_background", "decision": "once" }),
        ]
    );
}

#[tokio::test]
async fn shows_nested_and_background_child_work_on_the_parent_without_the_child_capability() {
    let grandchild = json!({ "opencode/child-session": { "id": "ses_grandchild", "parentID": "ses_child", "depth": 2, "title": "Deeper" } });
    child_sessions(
        false,
        json!([
            { "sessionUpdate": "tool_call", "toolCallId": "ses_grandchild:call_read", "title": "Deeper: read", "_meta": grandchild },
            { "sessionUpdate": "tool_call_update", "toolCallId": "ses_grandchild:call_read", "status": "in_progress" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "ses_grandchild:call_read", "status": "completed" },
        ]),
        json!([]),
    )
    .await;
}

#[tokio::test]
async fn sends_nested_and_background_child_work_through_the_extension() {
    child_sessions(
        true,
        json!([]),
        json!([
            { "childSessionId": "ses_child", "depth": 1, "type": "status", "status": "created" },
            { "childSessionId": "ses_child", "type": "status", "status": "running" },
            { "childSessionId": "ses_grandchild", "parentSessionId": "ses_child", "depth": 2, "title": "Deeper", "status": "created" },
            { "childSessionId": "ses_grandchild", "update": { "sessionUpdate": "tool_call", "toolCallId": "ses_grandchild:call_read" } },
            { "childSessionId": "ses_grandchild", "update": { "sessionUpdate": "tool_call_update", "status": "in_progress" } },
            { "childSessionId": "ses_grandchild", "update": { "sessionUpdate": "tool_call_update", "status": "completed" } },
            { "childSessionId": "ses_grandchild", "type": "status", "status": "completed" },
            { "childSessionId": "ses_background", "type": "status", "status": "created" },
            { "childSessionId": "ses_child", "type": "status", "status": "completed" },
            { "childSessionId": "ses_background", "type": "status", "status": "running" },
            { "childSessionId": "ses_background", "type": "update", "update": { "sessionUpdate": "agent_message_chunk" } },
            { "childSessionId": "ses_background", "type": "status", "status": "completed" },
        ]),
    )
    .await;
}

/// The `subagent_update` notifications the client received, each with the session it was announced on.
fn subagent_updates(acp: &Wire) -> Vec<Value> {
    acp.turn_updates().into_iter().filter(|item| item["update"]["sessionUpdate"] == "subagent_update").collect()
}

/// The statuses of one tool call's updates on one session, in the order they arrived.
fn call_statuses(acp: &Wire, session: &str, call: &str) -> Vec<String> {
    acp.turn_updates()
        .into_iter()
        .filter(|item| item["sessionId"] == session && item["update"]["toolCallId"] == call)
        .map(|item| item["update"]["status"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The child lifecycle of `child_work` as `subagent_update` notifications: every child announced on its immediate
/// parent with its title, running while it works, idle with its stop reason when it ends, and the background
/// child's states after the parent's turn has already ended.
fn child_subagent_sequence(root: &str) -> Value {
    json!([
        {
            "sessionId": root,
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore code",
                "state": { "state": "running" },
            },
        },
        {
            "sessionId": root,
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore code",
                "state": { "state": "running" },
            },
        },
        {
            "sessionId": "ses_child",
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_grandchild", "title": "Deeper",
                "state": { "state": "running" },
            },
        },
        {
            "sessionId": "ses_child",
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_grandchild", "title": "Deeper",
                "state": { "state": "idle", "stopReason": "end_turn" },
            },
        },
        {
            "sessionId": root,
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_background", "title": "Research",
                "state": { "state": "running" },
            },
        },
        {
            "sessionId": root,
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore code",
                "state": { "state": "idle", "stopReason": "end_turn" },
            },
        },
        {
            "sessionId": root,
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_background", "title": "Research",
                "state": { "state": "running" },
            },
        },
        {
            "sessionId": root,
            "update": {
                "sessionUpdate": "subagent_update", "sessionId": "ses_background", "title": "Research",
                "state": { "state": "idle", "stopReason": "end_turn" },
            },
        },
    ])
}

/// The `child_work` turn, its background batch and the settling second prompt.
async fn run_child_work(acp: &Wire) {
    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");
    acp.server.send(&[
        durable_event("session.execution.started", json!({ "sessionID": "ses_background" })),
        permission_asked(
            "ses_background",
            "perm_background",
            json!({ "action": "read", "metadata": { "path": "/workspace/notes.md" } }),
        ),
        text_delta("ses_background", "msg_background", "late", 0),
        succeeded("ses_background"),
        permission_asked("ses_background", "perm_after_end", json!({ "action": "read" })),
    ]);
    acp.until("child permission replies", || (acp.server.state().replies.len() == 2).then_some(())).await;
    assert_eq!(acp.prompt(&acp.session_id, "again").await.unwrap()["stopReason"], "end_turn");
}

// A background delegation's tool call stays in progress while the child runs and completes when the
// child settles, so the client's card spins for the child's whole lifetime instead of reading done.
#[tokio::test]
async fn a_background_delegation_spins_until_the_child_settles() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.count > 1 {
                    return turn(session, &call.id, Vec::new());
                }
                let mut events = vec![child_created("ses_bg", session, "Research")];
                events.extend(background_subagent(session, "ses_bg"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");

    let delegation: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| item["update"]["toolCallId"] == "call_ses_bg")
        .map(|item| item["update"].clone())
        .collect();
    assert_matches(
        &json!(delegation),
        &json!([
            { "sessionUpdate": "tool_call", "status": "pending" },
            { "sessionUpdate": "tool_call_update", "status": "in_progress" },
            { "sessionUpdate": "tool_call_update", "status": "in_progress",
              "_meta": { "subagent_session_info": { "session_id": "ses_bg", "message_start_index": 0 } } },
        ]),
    );

    acp.server.send(&[durable_event("session.execution.succeeded", json!({ "sessionID": "ses_bg" }))]);
    acp.until("child idle", || (subagent_updates(&acp).len() == 2).then_some(())).await;
    let delegation: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| item["update"]["toolCallId"] == "call_ses_bg")
        .map(|item| item["update"].clone())
        .collect();
    assert_matches(
        &json!(delegation.last().unwrap()),
        &json!({ "sessionUpdate": "tool_call_update", "status": "completed" }),
    );
}

// A subagent that goes idle with open background work of its own only sleeps between rounds: the
// delegation card keeps spinning until the last wake source closes and the child settles for good.
#[tokio::test]
async fn a_delegation_spins_through_the_rounds_a_wake_source_keeps_open() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.count > 1 {
                    return turn(session, &call.id, Vec::new());
                }
                let mut events = vec![
                    child_created("ses_bg", session, "Review"),
                    durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
                ];
                events.extend(background_subagent(session, "ses_bg"));
                // The child's own background child: still open when the child first goes idle.
                events.push(child_created("ses_deep", "ses_bg", "Deeper"));
                events.push(durable_event("session.execution.started", json!({ "sessionID": "ses_deep" })));
                events.push(succeeded("ses_bg"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");

    let statuses = || -> Vec<String> {
        acp.turn_updates()
            .into_iter()
            .filter(|item| item["update"]["toolCallId"] == "call_ses_bg")
            .map(|item| item["update"]["status"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    let idles = || {
        subagent_updates(&acp)
            .into_iter()
            .filter(|item| item["update"]["sessionId"] == "ses_bg" && item["update"]["state"]["state"] == "idle")
            .count()
    };
    acp.until("child idle", || (idles() == 1).then_some(())).await;
    assert_eq!(statuses().last(), Some(&"in_progress".to_owned()));

    acp.server.send(&[
        durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
        succeeded("ses_deep"),
        succeeded("ses_bg"),
    ]);
    acp.until("child idle for good", || (idles() == 2).then_some(())).await;
    assert_eq!(statuses().last(), Some(&"completed".to_owned()));
}

// A delegation held over from the previous prompt still completes when the child settles during this one:
// the next prompt inherits the held calls, not just the children.
#[tokio::test]
async fn a_child_settling_during_the_next_prompt_completes_the_delegation() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.count > 1 {
                    return turn(session, &call.id, vec![succeeded("ses_bg")]);
                }
                let mut events = vec![child_created("ses_bg", session, "Research")];
                events.extend(background_subagent(session, "ses_bg"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.prompt(&acp.session_id, "again").await.unwrap();
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// A nested delegation completes on the session that made the call, not the root: the held call records its
// owning session, so the child's card stops spinning on ses_bg while the root sees nothing of it.
#[tokio::test]
async fn a_nested_delegation_completes_on_the_session_that_made_the_call() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = vec![child_created("ses_bg", session, "Research")];
                events.extend(background_subagent(session, "ses_bg"));
                events.push(child_created("ses_deep", "ses_bg", "Deeper"));
                events.extend(background_subagent("ses_bg", "ses_deep"));
                events.push(succeeded("ses_deep"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.until("nested delegation completed", || {
        (call_statuses(&acp, "ses_bg", "call_ses_deep").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
    assert!(call_statuses(&acp, &acp.session_id, "call_ses_deep").is_empty());
}

// A delegation to a child this connection does not know (resumed after a restart, so its events never reach
// this fold) completes at once instead of spinning forever.
#[tokio::test]
async fn a_delegation_to_a_child_unknown_to_this_connection_completes_at_once() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = background_subagent(session, "ses_old");
                events.push(durable_event("session.execution.started", json!({ "sessionID": "ses_old" })));
                events.push(succeeded("ses_old"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_old").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// A child that already ended for good when the delegation returns completes the call at once, with the
// child's own outcome, instead of waiting for an end that already happened.
#[tokio::test]
async fn a_delegation_to_a_child_that_already_ended_completes_at_once() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = vec![child_created("ses_bg", session, "Research"), succeeded("ses_bg")];
                events.extend(background_subagent(session, "ses_bg"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// A child that ended in an earlier prompt may be resumed, so a new delegation to it is held for that
// resume instead of completing at once with the outcome the earlier prompt recorded.
#[tokio::test]
async fn a_delegation_to_a_child_that_ended_in_an_earlier_prompt_is_held_for_a_resume() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.count > 1 {
                    return turn(session, &call.id, background_subagent(session, "ses_bg"));
                }
                turn(
                    session,
                    &call.id,
                    vec![
                        child_created("ses_bg", session, "Research"),
                        durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
                        succeeded("ses_bg"),
                    ],
                )
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.prompt(&acp.session_id, "again").await.unwrap();
    assert_eq!(call_statuses(&acp, &acp.session_id, "call_ses_bg").last().map(String::as_str), Some("in_progress"));
    acp.server
        .send(&[durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })), succeeded("ses_bg")]);
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// A follow-up delegation (input.sessionID set) re-prompts the child, so a tool success that arrives after
// the child ended earlier in the same prompt but before its restart must not complete the call with that
// stale outcome: the restart's own end settles it.
#[tokio::test]
async fn a_follow_up_delegation_is_held_for_the_restart_it_prompts() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                turn(
                    session,
                    &call.id,
                    vec![
                        child_created("ses_bg", session, "Research"),
                        durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
                        succeeded("ses_bg"),
                        // The follow-up's success arrives before the restart's execution.started.
                        tool_started(session, "call_ses_bg", "subagent"),
                        tool_called(
                            session,
                            "call_ses_bg",
                            json!({
                                "agent": "general", "description": "Research", "prompt": "again",
                                "sessionID": "ses_bg",
                            }),
                        ),
                        tool_succeeded(
                            session,
                            "call_ses_bg",
                            json!({ "sessionID": "ses_bg", "status": "running" }),
                            "backgrounded",
                        ),
                    ],
                )
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    assert_eq!(call_statuses(&acp, &acp.session_id, "call_ses_bg").last().map(String::as_str), Some("in_progress"));
    acp.server
        .send(&[durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })), succeeded("ses_bg")]);
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// A delegation whose tool success arrives while the child sleeps on open background work of its own is
// held: the outcome it recorded is deferred, so completing at once would read done while the child can
// still be woken.
#[tokio::test]
async fn a_delegation_returning_while_the_child_sleeps_on_open_work_is_held() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = vec![
                    child_created("ses_bg", session, "Research"),
                    durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
                    child_created("ses_deep", "ses_bg", "Deeper"),
                    durable_event("session.execution.started", json!({ "sessionID": "ses_deep" })),
                    succeeded("ses_bg"),
                ];
                events.extend(background_subagent(session, "ses_bg"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    assert_eq!(call_statuses(&acp, &acp.session_id, "call_ses_bg").last().map(String::as_str), Some("in_progress"));
    acp.server.send(&[
        durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
        succeeded("ses_deep"),
        succeeded("ses_bg"),
    ]);
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// An interrupted grandchild sends no report, so the ancestors waiting on it get no further event: the walk
// up from the interruption completes their held calls with each ancestor's own last outcome.
#[tokio::test]
async fn an_interrupted_grandchild_settles_the_ancestors_waiting_on_it() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = vec![child_created("ses_bg", session, "Research")];
                events.extend(background_subagent(session, "ses_bg"));
                events.push(child_created("ses_deep", "ses_bg", "Deeper"));
                events.push(interrupted("ses_bg"));
                events.push(interrupted("ses_deep"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.until("delegation failed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "failed"))
            .then_some(())
    })
    .await;
}

// A child that succeeded first keeps its own outcome when its grandchild is interrupted afterwards: the
// card completes as completed, not failed.
#[tokio::test]
async fn a_succeeded_child_whose_grandchild_is_interrupted_completes_with_its_own_outcome() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = vec![
                    child_created("ses_bg", session, "Research"),
                    durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
                ];
                events.extend(background_subagent(session, "ses_bg"));
                events.push(child_created("ses_deep", "ses_bg", "Deeper"));
                events.push(durable_event("session.execution.started", json!({ "sessionID": "ses_deep" })));
                events.push(succeeded("ses_bg"));
                events.push(interrupted("ses_deep"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// A cancelled shell notice never wakes its session, so the ancestors waiting on that shell are re-evaluated
// instead of spinning until the next prompt.
#[tokio::test]
async fn a_cancelled_shell_notice_settles_the_ancestors_waiting_on_it() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = vec![
                    child_created("ses_bg", session, "Research"),
                    durable_event("session.execution.started", json!({ "sessionID": "ses_bg" })),
                ];
                events.extend(background_subagent(session, "ses_bg"));
                events.extend(background_shell("ses_bg", "sh_bg"));
                events.push(shell_notice("ses_bg", "inbox_sh", "sh_bg", true));
                events.push(succeeded("ses_bg"));
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({ "subagents": {} }),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();

    let idles = || {
        subagent_updates(&acp)
            .into_iter()
            .filter(|item| item["update"]["sessionId"] == "ses_bg" && item["update"]["state"]["state"] == "idle")
            .count()
    };
    acp.until("child idle", || (idles() == 1).then_some(())).await;
    assert_eq!(call_statuses(&acp, &acp.session_id, "call_ses_bg").last().map(String::as_str), Some("in_progress"));

    acp.server
        .send(&[durable_event("session.inbox.cancelled", json!({ "sessionID": "ses_bg", "inboxID": "inbox_sh" }))]);
    acp.until("delegation completed", || {
        (call_statuses(&acp, &acp.session_id, "call_ses_bg").last().is_some_and(|status| status == "completed"))
            .then_some(())
    })
    .await;
}

// #67598: a client advertising the standard `subagents` capability sees each child session as `subagent_update`
// notifications on its immediate parent, while the child's own content goes to the child session, not the parent.
#[tokio::test]
async fn sends_child_sessions_as_standard_subagent_updates() {
    let acp = start_session(child_work(), json!({ "subagents": {} })).await;
    run_child_work(&acp).await;

    assert_matches(&json!(subagent_updates(&acp)), &child_subagent_sequence(&acp.session_id));
    assert_matches(&json!(lock(&acp.child_updates).clone()), &json!([]));
    // Child content goes to the child session unprefixed (RFD), not projected onto the parent.
    let parent_child_content: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| {
            item["sessionId"] == acp.session_id
                && item["update"]["sessionUpdate"] != "subagent_update"
                && item["update"]["sessionUpdate"] != "agent_message_chunk"
        })
        .map(|item| item["update"].clone())
        .collect();
    assert!(
        parent_child_content.is_empty(),
        "child tool calls must not be duplicated onto the parent: {parent_child_content:?}"
    );

    let child_session: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| item["sessionId"] == "ses_grandchild")
        .map(|item| item["update"].clone())
        .collect();
    assert_matches(
        &json!(child_session),
        &json!([
            { "sessionUpdate": "tool_call", "toolCallId": "call_read", "title": "read" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_read", "status": "in_progress" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_read", "status": "completed" },
        ]),
    );
}

#[tokio::test]
async fn sends_no_subagent_updates_without_the_subagents_capability() {
    let acp = start_session(child_work(), json!({})).await;
    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");

    assert!(subagent_updates(&acp).is_empty());
    assert_matches(&json!(lock(&acp.child_updates).clone()), &json!([]));
    // The child's tool calls still reach the parent through the projection.
    assert_eq!(acp.turn_updates().len(), 3);
}

// The RFD forbids `subagent_update` unless the client advertised `subagents`, so `_meta` clients keep the extension.
#[tokio::test]
async fn keeps_the_extension_for_meta_opt_in_clients() {
    let acp = start_session(child_work(), json!({ "_meta": { "opencode/child-session-updates": true } })).await;
    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");

    assert!(subagent_updates(&acp).is_empty());
    let children = lock(&acp.child_updates).clone();
    assert!(!children.is_empty());
    assert_matches(
        &children[0],
        &json!({ "childSessionId": "ses_child", "depth": 1, "type": "status", "status": "created" }),
    );
}

#[tokio::test]
async fn sends_both_forms_to_clients_advertising_both_capabilities() {
    let acp =
        start_session(child_work(), json!({ "subagents": {}, "_meta": { "opencode/child-session-updates": true } }))
            .await;
    run_child_work(&acp).await;

    assert_matches(&json!(subagent_updates(&acp)), &child_subagent_sequence(&acp.session_id));
    let children = lock(&acp.child_updates).clone();
    assert!(!children.is_empty());
    assert_matches(
        &children[0],
        &json!({ "childSessionId": "ses_child", "depth": 1, "type": "status", "status": "created" }),
    );
}

// Zed anchors its subagent card on `_meta.subagent_session_info` carried by the parent's `subagent` tool call,
// so the running and completed updates link the child as soon as the tool's metadata names it.
async fn subagent_link_updates(client: Value) -> Vec<Value> {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.count > 1 {
                    return turn(session, &call.id, Vec::new());
                }
                turn(
                    session,
                    &call.id,
                    vec![
                        tool_started(session, "call_subagent", "subagent"),
                        tool_called(session, "call_subagent", json!({ "description": "Map the auth flow" })),
                        tool_progress(session, "call_subagent", json!({ "sessionID": "ses_child" })),
                        child_created("ses_child", session, "Explore code"),
                        tool_succeeded(
                            session,
                            "call_subagent",
                            json!({ "sessionID": "ses_child", "status": "running" }),
                            "background",
                        ),
                        succeeded(session),
                    ],
                )
            })),
            ..WireOptions::default()
        },
        client,
    )
    .await;
    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");
    acp.turn_updates()
        .into_iter()
        .map(|item| item["update"].clone())
        .filter(|update| update["toolCallId"] == "call_subagent")
        .collect()
}

#[tokio::test]
async fn links_the_subagent_tool_call_with_the_child_session() {
    let updates = subagent_link_updates(json!({ "subagents": {} })).await;
    assert_eq!(updates.len(), 4);
    // The pending and first running updates precede the metadata, so they carry no link yet.
    assert!(updates[0].get("_meta").is_none());
    assert!(updates[1].get("_meta").is_none());
    for update in &updates[2..] {
        assert_matches(
            update,
            &json!({ "_meta": { "subagent_session_info": { "session_id": "ses_child", "message_start_index": 0 } } }),
        );
    }
}

#[tokio::test]
async fn sends_no_subagent_link_without_the_subagents_capability() {
    for client in [json!({}), json!({ "_meta": { "opencode/child-session-updates": true } })] {
        let updates = subagent_link_updates(client).await;
        assert_eq!(updates.len(), 4);
        assert!(updates.iter().all(|update| update.get("_meta").is_none()));
    }
}

#[tokio::test]
async fn does_not_duplicate_background_child_text_or_reasoning_across_prompts() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.text == "launch" {
                    return turn(session, &call.id, vec![child_created("ses_background", session, "Research")]);
                }
                turn(
                    session,
                    &call.id,
                    vec![
                        durable_event(
                            "session.text.ended",
                            json!({ "sessionID": "ses_background", "assistantMessageID": "msg_bg", "ordinal": 0, "text": "hello" }),
                        ),
                        durable_event(
                            "session.reasoning.ended",
                            json!({ "sessionID": "ses_background", "assistantMessageID": "msg_bg", "ordinal": 0, "text": "thi" }),
                        ),
                        succeeded("ses_background"),
                    ],
                )
            })),
            ..WireOptions::default()
        },
        json!({ "_meta": { "opencode/child-session-updates": true } }),
    )
    .await;

    assert_eq!(acp.prompt(&acp.session_id, "launch").await.unwrap()["stopReason"], "end_turn");
    acp.server.send(&[
        durable_event("session.execution.started", json!({ "sessionID": "ses_background" })),
        text_delta("ses_background", "msg_bg", "hel", 0),
        reasoning_delta("ses_background", "msg_bg", "thi", 0),
    ]);
    acp.until("background child deltas", || (lock(&acp.child_updates).len() == 4).then_some(())).await;

    assert_eq!(acp.prompt(&acp.session_id, "chat").await.unwrap()["stopReason"], "end_turn");
    let chunks: Vec<Value> = lock(&acp.child_updates).iter().filter(|item| item["type"] == "update").cloned().collect();
    assert_matches(
        &json!(chunks),
        &json!([
            { "childSessionId": "ses_background", "update": { "sessionUpdate": "agent_message_chunk", "content": { "text": "hel" } } },
            { "childSessionId": "ses_background", "update": { "sessionUpdate": "agent_thought_chunk", "content": { "text": "thi" } } },
            { "childSessionId": "ses_background", "update": { "sessionUpdate": "agent_message_chunk", "content": { "text": "lo" } } },
        ]),
    );
}

#[tokio::test]
async fn streams_resumed_parent_turns_after_background_children_report_across_prompts() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                match call.text.as_str() {
                    "launch" => turn(
                        session,
                        &call.id,
                        vec![
                            child_created("ses_first", session, "First"),
                            child_created("ses_second", session, "Second"),
                        ],
                    ),
                    "followup" => turn(
                        session,
                        &call.id,
                        vec![durable_event("session.execution.started", json!({ "sessionID": "ses_first" }))],
                    ),
                    _ => turn(
                        session,
                        &call.id,
                        vec![
                            text_delta("ses_second", "msg_child_2", "older child during chat", 0),
                            text_delta(session, "msg_chat", "chat reply", 0),
                        ],
                    ),
                }
            })),
            permission: Some(Arc::new(|_| {
                Reply::Result(json!({ "outcome": { "outcome": "selected", "optionId": "once" } }))
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    let session = acp.session_id.clone();
    let reaction = |text: &'static str| move |item: &Value| item.to_string().contains(text);

    assert_eq!(acp.prompt(&session, "launch").await.unwrap()["stopReason"], "end_turn");
    let mut report = vec![text_delta("ses_first", "msg_child", "child only", 0), succeeded("ses_first")];
    report.extend(turn(&session, "msg_report_1", vec![text_delta(&session, "msg_reaction_1", "first reaction", 0)]));
    report.push(text_delta(&session, "msg_stale", "stale", 0));
    acp.server.send(&report);
    acp.wait_for_update("first reaction", reaction("first reaction")).await;

    assert_eq!(acp.prompt(&session, "chat").await.unwrap()["stopReason"], "end_turn");
    let mut report =
        vec![permission_asked("ses_second", "perm_second", json!({ "action": "read" })), succeeded("ses_second")];
    report.extend(turn(&session, "msg_report_2", vec![text_delta(&session, "msg_reaction_2", "second reaction", 0)]));
    acp.server.send(&report);
    acp.wait_for_update("second reaction", reaction("second reaction")).await;
    acp.until("second child permission reply", || (acp.server.state().replies.len() == 1).then_some(())).await;

    assert_eq!(acp.prompt(&session, "followup").await.unwrap()["stopReason"], "end_turn");
    let mut report = vec![succeeded("ses_first")];
    report.extend(turn(&session, "msg_report_3", vec![text_delta(&session, "msg_reaction_3", "followup reaction", 0)]));
    acp.server.send(&report);
    acp.wait_for_update("followup reaction", reaction("followup reaction")).await;

    assert_eq!(
        acp.server.state().replies,
        vec![json!({ "sessionID": "ses_second", "requestID": "perm_second", "decision": "once" })]
    );
    let updates: Vec<Value> = acp.turn_updates().into_iter().map(|item| item["update"].clone()).collect();
    assert_matches(
        &json!(updates),
        &json!([
            { "messageId": "msg_reaction_1", "content": { "text": "first reaction" } },
            { "messageId": "msg_chat", "content": { "text": "chat reply" } },
            { "messageId": "msg_reaction_2", "content": { "text": "second reaction" } },
            { "messageId": "msg_reaction_3", "content": { "text": "followup reaction" } },
        ]),
    );
}

// #64262: a background shell's notice wakes the session after the prompt responded, and that turn streams. The
// second shell finishes as its turn ends: the notice is queued in it but wakes the session afterwards.
#[tokio::test]
async fn streams_resumed_turns_after_background_shells_finish() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let shell = format!("sh_{}", call.text);
                let mut events = background_shell(session, &shell);
                if call.text == "second" {
                    events.push(shell_notice(session, "msg_notice_second", &shell, true));
                }
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    let session = acp.session_id.clone();
    let reaction = |text: &'static str| move |item: &Value| item.to_string().contains(text);

    assert_eq!(acp.prompt(&session, "first").await.unwrap()["stopReason"], "end_turn");
    let mut wake = vec![shell_notice(&session, "msg_notice_first", "sh_first", true)];
    wake.extend(turn(&session, "msg_notice_first", vec![text_delta(&session, "msg_reaction_1", "first reaction", 0)]));
    acp.server.send(&wake);
    acp.wait_for_update("first reaction", reaction("first reaction")).await;

    assert_eq!(acp.prompt(&session, "second").await.unwrap()["stopReason"], "end_turn");
    acp.server.send(&turn(
        &session,
        "msg_notice_second",
        vec![text_delta(&session, "msg_reaction_2", "second reaction", 0)],
    ));
    acp.wait_for_update("second reaction", reaction("second reaction")).await;

    let chunks: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .map(|item| item["update"].clone())
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .collect();
    assert_matches(
        &json!(chunks),
        &json!([
            { "messageId": "msg_reaction_1", "content": { "text": "first reaction" } },
            { "messageId": "msg_reaction_2", "content": { "text": "second reaction" } },
        ]),
    );
}

// The other schedule of a shell that exits at once (`background-turn`'s fast shell): its notice is queued while the
// turn still runs, so the server delivers it within that execution. The reaction belongs to the prompt's turn and
// streams before its response, whose usage counts the reaction's step.
#[tokio::test]
async fn streams_a_shell_reaction_delivered_within_its_turn_before_the_response() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                let mut events = background_shell(session, "sh_fast");
                events.extend([
                    text_delta(session, "msg_launched", "launched", 0),
                    step_ended(session, "msg_launched", "stop", tokens(10)),
                    shell_notice(session, "msg_notice_fast", "sh_fast", true),
                    delivered(session, "msg_notice_fast"),
                    text_delta(session, "msg_reaction", "fast shell reaction", 0),
                    step_ended(session, "msg_reaction", "stop", tokens(10)),
                ]);
                turn(session, &call.id, events)
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let response = acp.prompt(&acp.session_id, "run the fast shell").await.unwrap();
    assert_matches(&response, &json!({ "stopReason": "end_turn", "usage": { "inputTokens": 20 } }));
    let chunks: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .map(|item| item["update"].clone())
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .collect();
    assert_matches(
        &json!(chunks),
        &json!([
            { "messageId": "msg_launched", "content": { "text": "launched" } },
            { "messageId": "msg_reaction", "content": { "text": "fast shell reaction" } },
        ]),
    );
}

#[tokio::test]
async fn cancels_unsupported_session_forms_so_execution_can_continue() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                vec![
                    delivered(session, &call.id),
                    ephemeral_event(
                        "form.created",
                        json!({ "form": {
                            "id": "frm_question", "sessionID": session, "title": "Questions",
                            "metadata": { "kind": "question" },
                            "fields": [{ "key": "q0", "title": "Choice", "type": "string" }],
                        } }),
                    ),
                ]
            })),
            on_form_cancel: Some(Arc::new(|(session, form): (String, String)| {
                Box::pin(async move {
                    vec![
                        ephemeral_event("form.cancelled", json!({ "sessionID": session, "id": form })),
                        succeeded(&session),
                    ]
                })
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");
    assert_eq!(
        acp.server.state().cancelled_forms,
        vec![json!({
            "sessionID": acp.session_id,
            "formID": "frm_question",
            "message": opencode_acp::elicitation::UNSHOWN_QUESTION_MESSAGE,
        })]
    );
    assert!(lock(&acp.elicitations).is_empty());
}

#[tokio::test]
async fn steers_a_running_session_and_leaves_an_idle_one_alone() {
    let acp = start_session(WireOptions::default(), json!({})).await;
    let steer = || {
        acp.request(
            "_session/steering",
            json!({ "sessionId": acp.session_id, "prompt": [{ "type": "text", "text": "redirect" }] }),
        )
    };

    assert_eq!(steer().await.unwrap(), json!({ "outcome": "promptRequired", "reason": "noRunningTurn" }));
    assert_eq!(acp.server.state().submissions, Vec::<Value>::new());

    acp.server.state().active.push(acp.session_id.clone());
    assert_eq!(steer().await.unwrap(), json!({ "outcome": "injected" }));
    let prompts = acp.server.state().prompts();
    assert_eq!(prompts.len(), 1);
    assert_matches(&prompts[0], &json!({ "text": "redirect", "delivery": "steer", "resume": false }));
}

async fn wire(f: fn(&str, &str, &str) -> Vec<Value>) -> Wire {
    let on_prompt = Some(events(move |c| f(&c.session_id, &c.id, &c.text)));
    start_session(WireOptions { on_prompt, ..Default::default() }, json!({})).await
}
fn texts(acp: &Wire) -> Vec<String> {
    acp.turn_updates().into_iter().filter_map(|u| u["update"]["content"]["text"].as_str().map(str::to_owned)).collect()
}

#[tokio::test]
async fn streams_wakes_slash_commands_and_hands_off_across_prompts() {
    let f = |s: &str, id: &str, t: &str| {
        let mut v = if t == "next" { vec![step_ended(s, "m3", "length", tokens(0))] } else { vec![] };
        v.extend(turn(s, id, vec![text_delta(s, id, t, 0)]));
        v
    };
    let acp = wire(f).await;
    let s = &acp.session_id;
    assert_eq!(acp.prompt(s, "launch").await.unwrap()["stopReason"], "end_turn");
    let before = acp.server.state().requests.iter().filter(|(_, p)| p == "/api/event").count();
    acp.server.send(&[delivered(s, "mw1"), text_delta(s, "m1", "w1", 0), succeeded(s)]);
    acp.server.send(&[delivered(s, "mw3"), text_delta(s, "m3", "w3a", 0)]);
    acp.wait_for_update("w3a", |u| u["update"]["content"]["text"] == "w3a").await;
    assert_eq!(acp.prompt(s, "/review").await.unwrap()["stopReason"], "end_turn");
    acp.server.send(&[text_delta(s, "m3", "w3b", 1)]);
    assert_eq!(acp.prompt(s, "next").await.unwrap(), json!({ "stopReason": "end_turn", "_meta": {} }));
    assert_eq!(acp.server.state().requests.iter().filter(|(_, p)| p == "/api/event").count(), before);
    assert_eq!(texts(&acp), ["launch", "w1", "w3a", "w3b", "next"]);
}

#[tokio::test]
async fn reopens_subscription_after_background_stream_eof_or_error() {
    let f = |s: &str, id: &str, t: &str| match t {
        "hold" => vec![delivered(s, "mw"), text_delta(s, "m0", "mid", 0)],
        _ => turn(s, id, vec![text_delta(s, id, t, 0)]),
    };
    for lose in [Server::close_events, Server::drop_events] {
        let acp = wire(f).await;
        acp.prompt(&acp.session_id, "first").await.unwrap();
        let hold = tokio::spawn(acp.begin_prompt("hold"));
        acp.wait_for_update("mid", |u| u["update"]["content"]["text"] == "mid").await;
        lose(&acp.server);
        assert_eq!(hold.await.unwrap().unwrap_err().json()["data"]["errorName"], "ServerUnavailable");
        assert_eq!(acp.prompt(&acp.session_id, "third").await.unwrap()["stopReason"], "end_turn");
        assert_eq!(texts(&acp), ["first", "mid", "third"]);
    }
}
