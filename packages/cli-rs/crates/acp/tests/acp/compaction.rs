use std::sync::Arc;

use opencode_api::transport::Response;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::wire::{
    Wire, WireOptions, child_created, durable_event, enqueued, ephemeral_event, events, json_response, make_session,
    start_session, step_ended, tokens, turn,
};

const SUMMARY: &str = "Summary of the earlier conversation";
const ESTIMATE: u64 = 2_000;

fn compaction_events(session: &str) -> Vec<Value> {
    vec![
        durable_event("session.compaction.started", json!({ "sessionID": session, "reason": "manual" })),
        durable_event("session.compaction.ended", json!({ "sessionID": session, "reason": "manual", "text": SUMMARY })),
    ]
}

fn context_usage(status: u16) -> Response {
    let cache = json!({ "input": 0, "cacheRead": 0, "cacheWrite": 0 });
    json_response(
        status,
        json!({ "data": {
            "sessionID": "ses_1", "throughSeq": 1, "compacted": true, "compactionCount": 1,
            "estimatedTotal": ESTIMATE,
            "window": { "measured": 0, "limit": 100_000, "lastOutput": 0, "lastReasoning": 0 },
            "cache": { "last": cache, "session": cache, "misses": 0 },
            "media": { "count": 0, "bytes": 0 },
            "prompt": { "source": "estimated", "system": [], "tools": [] },
            "buckets": [], "steps": [],
        } }),
    )
}

fn set_cost(acp: &Wire) {
    let mut session = make_session(&acp.session_id, "/workspace");
    session["cost"] = json!(1.5);
    acp.server.state().sessions.insert(acp.session_id.clone(), session);
}

fn usage_update(acp: &Wire, used: u64) -> Value {
    json!({ "sessionId": acp.session_id, "update": {
        "sessionUpdate": "usage_update", "used": used, "size": 100_000,
        "cost": { "amount": 1.5, "currency": "USD" },
    } })
}

fn usage_updates(acp: &Wire) -> Vec<Value> {
    acp.updates().into_iter().filter(|item| item["update"]["sessionUpdate"] == "usage_update").collect()
}

/// Holds the compact response so the test can publish the turn's events while the request is in
/// flight. Returns the wire, the compaction ID, and the prompt response.
async fn compact_turn(
    capabilities: Value,
    status: u16,
    turn_events: impl FnOnce(&str, &str) -> Vec<Value>,
) -> (Wire, String, Value) {
    let release = Arc::new(Notify::new());
    let held = release.clone();
    let acp = start_session(
        WireOptions {
            fetch: Some(Arc::new(move |_, request| {
                let path = request["path"].as_str()?;
                if path.ends_with("/context/usage") {
                    return Some(Box::pin(async move { context_usage(status) }));
                }
                if !path.ends_with("/compact") {
                    return None;
                }
                let session = path.split('/').nth(3)?.to_owned();
                let id = request["body"]["id"].as_str()?.to_owned();
                let held = held.clone();
                Some(Box::pin(async move {
                    held.notified().await;
                    enqueued(&session, &id, "compaction", json!({}))
                }))
            })),
            ..WireOptions::default()
        },
        capabilities,
    )
    .await;
    set_cost(&acp);
    let response = tokio::spawn(acp.begin_prompt("/compact"));
    let id = acp
        .until("compact request", || {
            acp.server
                .state()
                .recorded
                .iter()
                .find(|request| request["path"].as_str().is_some_and(|path| path.ends_with("/compact")))
                .map(|request| request["body"]["id"].as_str().unwrap().to_owned())
        })
        .await;
    acp.server.send(&turn(&acp.session_id, &id, turn_events(&acp.session_id, &id)));
    release.notify_one();
    let response = response.await.unwrap().unwrap();
    (acp, id, response)
}

fn streamed_compaction(session: &str, id: &str) -> Vec<Value> {
    vec![
        durable_event("session.compaction.started", json!({ "sessionID": session, "reason": "manual", "inputID": id })),
        ephemeral_event("session.compaction.delta", json!({ "sessionID": session, "text": "Summary of " })),
        ephemeral_event(
            "session.compaction.delta",
            json!({ "sessionID": session, "text": "the earlier conversation" }),
        ),
        durable_event("session.compaction.ended", json!({ "sessionID": session, "reason": "manual", "text": SUMMARY })),
    ]
}

#[tokio::test]
async fn streams_a_compact_turns_summary_and_completes_it_with_the_full_summary() {
    let (acp, id, response) = compact_turn(json!({ "session": { "compaction": {} } }), 200, streamed_compaction).await;

    let session = acp.session_id.clone();
    let chunk = |text: &str| json!({ "sessionId": session, "update": { "sessionUpdate": "compaction_summary_chunk", "compactionId": id, "content": { "type": "text", "text": text } } });
    assert_eq!(
        acp.turn_updates(),
        vec![
            json!({ "sessionId": session, "update": { "sessionUpdate": "compaction_update", "compactionId": id, "status": "in_progress" } }),
            chunk("Summary of "),
            chunk("the earlier conversation"),
            json!({ "sessionId": session, "update": {
                "sessionUpdate": "compaction_update", "compactionId": id, "status": "completed",
                "summary": [{ "type": "text", "text": SUMMARY }],
            } }),
        ]
    );
    assert_eq!(response["stopReason"], "end_turn");
}

#[tokio::test]
async fn treats_a_null_compaction_capability_as_unsupported() {
    let (acp, id, _) = compact_turn(json!({ "session": { "compaction": null } }), 200, streamed_compaction).await;

    let marker = |status: &str| {
        json!({ "sessionId": acp.session_id, "update": {
            "sessionUpdate": "session_info_update",
            "_meta": { "opencode/compaction": { "status": status, "messageId": id, "reason": "manual" } },
        } })
    };
    assert_eq!(acp.turn_updates(), vec![marker("started"), marker("completed")]);
}

#[tokio::test]
async fn sends_the_estimate_after_a_compact_turn() {
    let (acp, _, _) = compact_turn(json!({}), 200, |session, _| compaction_events(session)).await;

    assert_eq!(usage_updates(&acp), vec![usage_update(&acp, ESTIMATE)]);
    let query = acp
        .server
        .state()
        .recorded
        .iter()
        .find(|request| request["path"].as_str().is_some_and(|path| path.ends_with("/context/usage")))
        .map(|request| request["query"].clone());
    assert_eq!(query, Some(json!({ "topItems": "1" })));
}

#[tokio::test]
async fn sends_no_usage_after_a_failed_compaction() {
    let (acp, _, response) = compact_turn(json!({}), 200, |session, id| {
        vec![
            durable_event(
                "session.compaction.started",
                json!({ "sessionID": session, "reason": "manual", "inputID": id }),
            ),
            durable_event(
                "session.compaction.failed",
                json!({
                    "sessionID": session, "reason": "manual", "inputID": id,
                    "error": { "type": "compaction.unavailable", "message": "Nothing to compact yet" },
                }),
            ),
        ]
    })
    .await;

    assert_eq!(usage_updates(&acp), Vec::<Value>::new());
    assert_eq!(response["stopReason"], "end_turn");
}

#[tokio::test]
async fn answers_the_prompt_without_usage_when_the_estimate_cannot_be_read() {
    let (acp, _, response) = compact_turn(json!({}), 500, |session, _| compaction_events(session)).await;

    assert!(acp.server.state().requests.iter().any(|(_, path)| path.ends_with("/context/usage")));
    assert_eq!(usage_updates(&acp), Vec::<Value>::new());
    assert_eq!(response["stopReason"], "end_turn");
}

/// Runs a prompt turn with the events, and returns its usage updates next to the one expected for `used`.
async fn prompt_turn(turn_events: fn(&str) -> Vec<Value>, used: u64) -> (Vec<Value>, Vec<Value>) {
    let acp = start_session(
        WireOptions {
            fetch: Some(Arc::new(|_, request| {
                let usage = request["path"].as_str()?.ends_with("/context/usage");
                usage.then(|| Box::pin(async { context_usage(200) }) as _)
            })),
            on_prompt: Some(events(move |call| turn(&call.session_id, &call.id, turn_events(&call.session_id)))),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    set_cost(&acp);
    let response = acp.prompt(&acp.session_id, "hello").await.unwrap();
    assert_eq!(response["usage"]["totalTokens"], 100);
    (usage_updates(&acp), vec![usage_update(&acp, used)])
}

#[tokio::test]
async fn a_step_after_the_compaction_sends_its_measured_value_whatever_a_subagent_compacts() {
    let (actual, expected) = prompt_turn(
        |session| {
            let mut all = compaction_events(session);
            all.push(step_ended(session, "msg_step", "stop", tokens(50)));
            all.push(child_created("ses_child", session, "Child"));
            all.extend(compaction_events("ses_child"));
            all
        },
        100,
    )
    .await;

    assert_eq!(actual, expected);
}

#[tokio::test]
async fn a_compaction_after_the_last_step_replaces_its_value_with_the_estimate() {
    let (actual, expected) = prompt_turn(
        |session| {
            let mut all = vec![step_ended(session, "msg_step", "stop", tokens(50))];
            all.extend(compaction_events(session));
            all
        },
        ESTIMATE,
    )
    .await;

    assert_eq!(actual, expected);
}
