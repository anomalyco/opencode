use std::sync::Arc;

use opencode_api::transport::Response;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::wire::{Wire, WireOptions, durable_event, enqueued, ephemeral_event, json_response, start_session, turn};

const SUMMARY: &str = "Summary of the earlier conversation";

fn context_usage(estimated_total: u64) -> Response {
    let cache = json!({ "input": 0, "cacheRead": 0, "cacheWrite": 0 });
    json_response(
        200,
        json!({ "data": {
            "sessionID": "ses_1",
            "throughSeq": 1,
            "compacted": true,
            "compactionCount": 1,
            "estimatedTotal": estimated_total,
            "window": { "measured": 0, "limit": 100_000, "lastOutput": 0, "lastReasoning": 0 },
            "cache": { "last": cache, "session": cache, "misses": 0 },
            "media": { "count": 0, "bytes": 0 },
            "prompt": { "source": "live", "system": [], "tools": [] },
            "buckets": [],
            "steps": [],
        } }),
    )
}

/// Holds the compact response so the test can publish the turn's events while the request is in
/// flight. Returns the wire, the compaction ID, and the prompt response.
async fn compact_turn(capabilities: Value) -> (Wire, String, Value) {
    let release = Arc::new(Notify::new());
    let held = release.clone();
    let acp = start_session(
        WireOptions {
            fetch: Some(Arc::new(move |_, request| {
                let path = request["path"].as_str()?;
                if path.ends_with("/context/usage") {
                    return Some(Box::pin(async { context_usage(5_061) }));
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
    let session = &acp.session_id;
    acp.server.send(&turn(
        session,
        &id,
        vec![
            durable_event(
                "session.compaction.started",
                json!({ "sessionID": session, "reason": "manual", "inputID": id }),
            ),
            ephemeral_event("session.compaction.delta", json!({ "sessionID": session, "text": "Summary of " })),
            ephemeral_event(
                "session.compaction.delta",
                json!({ "sessionID": session, "text": "the earlier conversation" }),
            ),
            durable_event(
                "session.compaction.ended",
                json!({ "sessionID": session, "reason": "manual", "text": SUMMARY }),
            ),
        ],
    ));
    release.notify_one();
    let response = response.await.unwrap().unwrap();
    (acp, id, response)
}

#[tokio::test]
async fn streams_a_compact_turns_summary_and_completes_it_with_the_full_summary() {
    let (acp, id, response) = compact_turn(json!({ "session": { "compaction": {} } })).await;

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
    let (acp, id, _) = compact_turn(json!({ "session": { "compaction": null } })).await;

    let marker = |status: &str| {
        json!({ "sessionId": acp.session_id, "update": {
            "sessionUpdate": "session_info_update",
            "_meta": { "opencode/compaction": { "status": status, "messageId": id, "reason": "manual" } },
        } })
    };
    assert_eq!(acp.turn_updates(), vec![marker("started"), marker("completed")]);
}

#[tokio::test]
async fn reports_the_servers_context_estimate_after_compact() {
    let (acp, _, _) = compact_turn(json!({})).await;

    let usage: Vec<Value> =
        acp.updates().into_iter().filter(|item| item["update"]["sessionUpdate"] == "usage_update").collect();
    assert_eq!(
        usage,
        vec![json!({ "sessionId": acp.session_id, "update": {
            "sessionUpdate": "usage_update", "used": 5_061, "size": 100_000, "cost": { "amount": 0, "currency": "USD" },
        } })]
    );
}
