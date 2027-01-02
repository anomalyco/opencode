use std::sync::Arc;
use std::time::Duration;

use opencode_acp::paths::resolve_from;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::wire::{
    Hook, PromptCall, Wire, WireOptions, assert_matches, child_created, command_events, delivered, durable_event,
    enqueued_event, ephemeral_event, events, failed, file_diff, goal_item, interrupted, json_response, lock,
    make_session, reasoning_delta, report_item, review_command, shell_notice, start_session, start_wire, step_ended,
    succeeded, text_delta, tokens, tool_called, tool_failed, tool_progress, tool_started, tool_succeeded, trimmed,
    turn, usage, user_item,
};

fn lost() -> Value {
    json!({ "type": "provider.transport", "message": "stream connection lost" })
}

// A "hold" prompt is admitted, streams, and fails a step, then waits on its retry until interrupted.
fn held() -> WireOptions {
    WireOptions {
        on_prompt: Some(events(|call| {
            if call.text != "hold" {
                return turn(&call.session_id, &call.id, Vec::new());
            }
            let session = call.session_id.as_str();
            vec![
                delivered(session, &call.id),
                text_delta(session, "msg_held", "working", 0),
                durable_event(
                    "session.step.failed",
                    json!({ "sessionID": session, "assistantMessageID": "msg_held", "error": lost() }),
                ),
                durable_event(
                    "session.retry.scheduled",
                    json!({ "sessionID": session, "assistantMessageID": "msg_held", "attempt": 1, "at": 0, "error": lost() }),
                ),
            ]
        })),
        on_interrupt: Some(Arc::new(|session: String| Box::pin(async move { vec![interrupted(&session)] }))),
        ..WireOptions::default()
    }
}

// The server answered admission before streaming the chunk, and this request round-trips through the
// server after it, so the agent has observed admission before the test cancels.
async fn admitted(acp: &Wire) {
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
    acp.request("session/set_mode", json!({ "sessionId": acp.session_id, "modeId": "build" })).await.unwrap();
}

/// Session updates the client received before the cancelled prompt response.
fn received_before_response(acp: &Wire) -> Vec<Value> {
    let received = lock(&acp.received).clone();
    let response =
        received.iter().position(|message| message["result"]["stopReason"] == "cancelled").expect("cancelled response");
    received[..response]
        .iter()
        .filter(|message| message["method"] == "session/update")
        .map(|message| message["params"]["update"].clone())
        .collect()
}

fn summary(update: &Value) -> Value {
    let update = &update["update"];
    let id = update.get("toolCallId").or_else(|| update.get("messageId")).cloned().unwrap_or(Value::Null);
    json!([update["sessionUpdate"], id, update.get("status").cloned().unwrap_or(Value::Null)])
}

#[tokio::test]
async fn streams_an_admitted_turn_and_resolves_with_usage_after_its_terminal_event() {
    let release = CancellationToken::new();
    let held = release.clone();
    let hook: Hook<PromptCall> = Arc::new(move |_call| {
        let held = held.clone();
        Box::pin(async move {
            held.cancelled().await;
            Vec::new()
        })
    });
    let acp = start_session(WireOptions { on_prompt: Some(hook), ..WireOptions::default() }, json!({})).await;
    acp.request(
        "session/set_config_option",
        json!({ "sessionId": acp.session_id, "configId": "model", "value": "test/second-model" }),
    )
    .await
    .unwrap();
    {
        let mut session = make_session(&acp.session_id, "/workspace");
        session["cost"] = json!(3.5);
        acp.server.state().sessions.insert(acp.session_id.clone(), session);
    }

    let prompt = tokio::spawn(acp.begin_prompt("hi"));
    let submitted = acp.until("prompt submission", || acp.server.state().prompts().first().cloned()).await;
    let session = acp.session_id.as_str();
    acp.server.send(&turn(
        session,
        submitted["id"].as_str().unwrap(),
        vec![
            reasoning_delta(session, "msg_assistant", "think-1", 0),
            reasoning_delta(session, "msg_assistant", " continued", 0),
            text_delta(session, "msg_assistant", "hello", 0),
            reasoning_delta(session, "msg_assistant", "think-2", 1),
            // Core ends the text part before the tool parts; the thought held behind it flushes there.
            durable_event(
                "session.text.ended",
                json!({ "sessionID": session, "assistantMessageID": "msg_assistant", "ordinal": 0, "text": "hello" }),
            ),
            tool_started(session, "call_ok", "shell"),
            tool_called(session, "call_ok", json!({ "command": "printf done", "workdir": "sub" })),
            tool_progress(session, "call_ok", json!({ "phase": 1 })),
            tool_succeeded(session, "call_ok", json!({ "exit": 0 }), "done"),
            tool_started(session, "call_fail", "read"),
            tool_called(session, "call_fail", json!({ "path": "/workspace/missing.ts" })),
            tool_failed(session, "call_fail", json!({ "error": { "type": "tool.error", "message": "not found" } })),
            step_ended(session, "msg_assistant", "stop", usage(100, 40, 7, 11, 13)),
        ],
    ));
    acp.until("streamed updates", || (acp.turn_updates().len() == 11).then_some(())).await;
    assert!(!prompt.is_finished());
    release.cancel();

    assert_eq!(
        prompt.await.unwrap().unwrap(),
        json!({
            "stopReason": "end_turn",
            "usage": {
                "inputTokens": 100, "outputTokens": 40, "thoughtTokens": 7,
                "cachedReadTokens": 11, "cachedWriteTokens": 13, "totalTokens": 171,
            },
            "_meta": {},
        })
    );
    let submissions = acp.server.state().submissions.clone();
    assert_eq!(submissions.len(), 1);
    assert!(submissions[0]["id"].as_str().unwrap().starts_with("msg_"));
    assert_matches(
        &submissions[0],
        &json!({ "kind": "prompt", "sessionID": session, "text": "hi", "files": [], "delivery": "steer" }),
    );
    let updates = acp.turn_updates();
    assert_eq!(
        updates.iter().map(summary).collect::<Vec<_>>(),
        vec![
            json!(["agent_thought_chunk", "msg_assistant:reasoning:0", null]),
            json!(["agent_thought_chunk", "msg_assistant:reasoning:0", null]),
            json!(["agent_message_chunk", "msg_assistant", null]),
            json!(["agent_thought_chunk", "msg_assistant:reasoning:1", null]),
            json!(["tool_call", "call_ok", "pending"]),
            json!(["tool_call_update", "call_ok", "in_progress"]),
            json!(["tool_call_update", "call_ok", "in_progress"]),
            json!(["tool_call_update", "call_ok", "completed"]),
            json!(["tool_call", "call_fail", "pending"]),
            json!(["tool_call_update", "call_fail", "in_progress"]),
            json!(["tool_call_update", "call_fail", "failed"]),
        ]
    );
    for (index, expected) in [(0, "think-1"), (1, " continued"), (3, "think-2")] {
        assert_eq!(updates[index]["update"]["content"]["text"], expected);
    }
    assert_matches(&updates[4]["update"], &json!({"name": "shell", "kind": "execute"}));
    assert_eq!(
        updates[2]["update"],
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": "msg_assistant", "content": { "type": "text", "text": "hello" } })
    );
    assert_matches(
        &updates[5]["update"],
        &json!({
            "title": "printf done", "kind": "execute", "locations": [{ "path": resolve_from("/workspace", "sub") }],
            "rawInput": { "command": "printf done", "workdir": "sub" },
        }),
    );
    assert_matches(
        &updates[7]["update"],
        &json!({ "content": [{ "type": "content", "content": { "type": "text", "text": "done" } }], "rawOutput": { "metadata": { "exit": 0 } } }),
    );
    assert_matches(
        &updates[10]["update"],
        &json!({ "content": [{ "type": "content", "content": { "type": "text", "text": "not found" } }], "rawOutput": { "error": "not found" } }),
    );
    assert_eq!(
        acp.wait_for_update("usage_update", |item| item["update"]["sessionUpdate"] == "usage_update").await,
        json!({
            "sessionId": session,
            "update": { "sessionUpdate": "usage_update", "used": 171, "size": 200_000, "cost": { "amount": 3.5, "currency": "USD" } },
        })
    );
}

#[tokio::test]
async fn routes_slash_commands_and_compact_through_their_session_endpoints() {
    let acp = start_wire(WireOptions {
        // The command's expanded prompt runs through the inbox; supply its delivery and terminal so the
        // prompt can complete, as a real server would.
        on_command: Some(command_events(|call| {
            let session = call.session_id.clone();
            vec![
                enqueued_event(&session, "msg_command_expanded", user_item("now")),
                delivered(&session, "msg_command_expanded"),
                succeeded(&session),
            ]
        })),
        ..WireOptions::default()
    })
    .await;
    acp.server.state().commands = vec![review_command(), json!({ "name": "compact", "description": "Server compact" })];
    acp.initialize(json!({})).await;
    let session = acp.new_session("/workspace", json!([])).await.unwrap();
    let id = session["sessionId"].as_str().unwrap();

    // JavaScript's white space: a byte order mark is some.
    let command = acp.prompt(id, "\u{feff}/review\u{feff}now \u{3000}").await.unwrap();
    let compact = acp.prompt(id, "/compact").await.unwrap();

    assert_eq!(command["stopReason"], "end_turn");
    assert_eq!(compact["stopReason"], "end_turn");
    let submissions = acp.server.state().submissions.clone();
    assert_eq!(
        submissions[0],
        json!({ "kind": "command", "sessionID": id, "name": "review", "text": "now", "files": [], "delivery": "steer" })
    );
    assert_matches(&submissions[1], &json!({ "kind": "compact", "sessionID": id }));
    assert!(submissions[1]["id"].as_str().unwrap().starts_with("msg_"));
    assert_eq!(submissions.len(), 2);
    assert_eq!(
        acp.wait_for_update("available_commands_update", |item| {
            item["update"]["sessionUpdate"] == "available_commands_update"
        })
        .await["update"],
        json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                { "name": "review", "description": "Review changes" },
                { "name": "compact", "description": "Compact the session" },
            ],
        })
    );
}

#[tokio::test]
async fn a_command_prompt_stays_open_until_its_response_turn_completes() {
    let acp = start_session(
        WireOptions {
            on_command: Some(command_events(|call| {
                let session = call.session_id.as_str();
                // A background shell completes first: its notice delivery, wake output, and terminal must not
                // start or finish the command turn. The expanded prompt runs under the server's own inbox id.
                vec![
                    shell_notice(session, "inbox_notice", "shell_wake", true),
                    delivered(session, "inbox_notice"),
                    text_delta(session, "msg_wake", "wake output", 0),
                    succeeded(session),
                    enqueued_event(session, "msg_command_expanded", user_item("the diff")),
                    delivered(session, "msg_command_expanded"),
                    text_delta(session, "msg_review", &format!("{} saw {}", call.name, call.text), 0),
                    step_ended(session, "msg_review", "stop", tokens(1)),
                ]
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
    assert!(!prompt.is_finished());
    acp.server.send(&[succeeded(&acp.session_id)]);

    assert_eq!(
        prompt.await.unwrap().unwrap(),
        json!({
            "stopReason": "end_turn",
            "usage": { "inputTokens": 1, "outputTokens": 1, "totalTokens": 2 },
            "_meta": {},
        })
    );
    assert_matches(
        &acp.server.state().submissions[0],
        &json!({
            "kind": "command", "sessionID": acp.session_id, "name": "review",
            "text": "the diff", "files": [], "delivery": "steer",
        }),
    );
    let chunks: Vec<Value> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| item["update"]["sessionUpdate"] == "agent_message_chunk")
        .collect();
    assert_eq!(chunks.len(), 1);
}

#[tokio::test]
async fn a_command_prompt_interrupt_still_cancels_the_turn() {
    let acp = start_session(
        WireOptions {
            on_command: Some(command_events(|call| {
                let session = call.session_id.as_str();
                // A long command: the response turn started but never completes on its own.
                vec![
                    enqueued_event(session, "msg_command_expanded", user_item("the diff")),
                    delivered(session, "msg_command_expanded"),
                    text_delta(session, "msg_review", "working", 0),
                ]
            })),
            on_interrupt: Some(Arc::new(|session: String| Box::pin(async move { vec![interrupted(&session)] }))),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));

    assert_matches(&prompt.await.unwrap().unwrap(), &json!({ "stopReason": "cancelled" }));
    assert_eq!(acp.server.state().interrupts, vec![acp.session_id.clone()]);
    assert_eq!(acp.prompt(&acp.session_id, "again").await.unwrap()["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_command_after_a_plain_prompt_waits_for_its_response_turn() {
    let acp = start_session(
        WireOptions {
            on_command: Some(command_events(|call| {
                let session = call.session_id.as_str();
                vec![
                    enqueued_event(session, "msg_command_expanded", user_item("the diff")),
                    delivered(session, "msg_command_expanded"),
                    text_delta(session, "msg_review", "working", 0),
                ]
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    // A background follower is parked on the session once the first prompt completed.
    acp.prompt(&acp.session_id, "hello").await.unwrap();

    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["content"]["text"] == "working").await;
    assert!(!prompt.is_finished(), "the command resolved at admission instead of awaiting its response turn");
    acp.server.send(&[succeeded(&acp.session_id)]);
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_command_that_starts_no_work_resolves_at_its_acknowledgement() {
    let acp = start_session(
        WireOptions {
            // A plugin command can acknowledge without enqueuing anything.
            on_command: Some(command_events(|_| Vec::new())),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    let response = tokio::time::timeout(Duration::from_secs(5), prompt)
        .await
        .expect("the command still hangs after its acknowledgement")
        .unwrap()
        .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_command_ignores_inbox_work_that_was_already_pending() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.count > 1 {
                    return turn(session, &call.id, Vec::new());
                }
                // A user shell command's notice waits for the next prompt; it is not the command's work.
                turn(session, &call.id, vec![shell_notice(session, "msg_stale_notice", "sh_stale", false)])
            })),
            // A plugin command can acknowledge without enqueuing anything.
            on_command: Some(command_events(|_| Vec::new())),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    acp.prompt(&acp.session_id, "hello").await.unwrap();
    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    let response = tokio::time::timeout(Duration::from_secs(5), prompt)
        .await
        .expect("a stale pending item still hangs the command after its acknowledgement")
        .unwrap()
        .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_foreign_delivery_neither_starts_nor_finishes_the_command_turn() {
    let acp = start_session(
        WireOptions {
            on_command: Some(command_events(|call| {
                let session = call.session_id.as_str();
                vec![
                    // Another child's report wakes the session; it is not this command's response.
                    enqueued_event(session, "msg_foreign_report", report_item("ses_other")),
                    delivered(session, "msg_foreign_report"),
                    text_delta(session, "msg_wake", "report reaction", 0),
                    succeeded(session),
                    // The command's own expanded prompt, enqueued as a user item under a server-generated id.
                    enqueued_event(session, "msg_command_expanded", user_item("the diff")),
                    delivered(session, "msg_command_expanded"),
                    text_delta(session, "msg_review", "working", 0),
                ]
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["content"]["text"] == "working").await;
    assert!(!prompt.is_finished(), "the foreign report's terminal answered the command");
    // The wake's own output never streams as part of the command turn.
    let chunks: Vec<String> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| item["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|item| item["update"]["content"]["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(chunks, vec!["working"]);
    acp.server.send(&[succeeded(&acp.session_id)]);
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_subagent_commands_own_child_report_starts_its_turn() {
    let acp = start_session(
        WireOptions {
            on_command: Some(command_events(|call| {
                let session = call.session_id.as_str();
                vec![
                    // A config command with `subagent: true` prompts only its child.
                    child_created("ses_own", session, "own child"),
                    // A different child's report must not start the turn.
                    enqueued_event(session, "msg_foreign_report", report_item("ses_other")),
                    delivered(session, "msg_foreign_report"),
                    text_delta(session, "msg_foreign_wake", "foreign wake", 0),
                    succeeded(session),
                    // The report of the child this command created is its response.
                    enqueued_event(session, "msg_own_report", report_item("ses_own")),
                    delivered(session, "msg_own_report"),
                    text_delta(session, "msg_reaction", "reaction", 0),
                ]
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("/review the diff"));
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["content"]["text"] == "reaction").await;
    assert!(!prompt.is_finished(), "the foreign report's terminal answered the command");
    let chunks: Vec<String> = acp
        .turn_updates()
        .into_iter()
        .filter(|item| item["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|item| item["update"]["content"]["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(chunks, vec!["reaction"]);
    acp.server.send(&[succeeded(&acp.session_id)]);
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_synthetic_goal_kickoff_starts_the_command_turn() {
    let mut acp = start_wire(WireOptions {
        on_command: Some(command_events(|call| {
            let session = call.session_id.as_str();
            vec![
                // /goal without attachments admits its kickoff as a synthetic item, not a user prompt.
                enqueued_event(session, "msg_goal_kickoff", goal_item("keep going")),
                delivered(session, "msg_goal_kickoff"),
                text_delta(session, "msg_goal", "on it", 0),
            ]
        })),
        ..WireOptions::default()
    })
    .await;
    acp.server.state().commands = vec![json!({ "name": "goal", "description": "Set a goal" })];
    acp.initialize(json!({})).await;
    let session = acp.new_session("/workspace", json!([])).await.unwrap();
    acp.session_id = session["sessionId"].as_str().unwrap().to_owned();

    let prompt = tokio::spawn(acp.begin_prompt("/goal keep going"));
    acp.wait_for_update("agent_message_chunk", |item| item["update"]["content"]["text"] == "on it").await;
    acp.server.send(&[succeeded(&acp.session_id)]);
    let response = tokio::time::timeout(Duration::from_secs(5), prompt)
        .await
        .expect("the goal kickoff's delivery did not start the command turn")
        .unwrap()
        .unwrap();
    assert_eq!(response["stopReason"], "end_turn");
}

fn file_url(path: &std::path::Path) -> String {
    url::Url::from_file_path(path).unwrap().to_string()
}

#[tokio::test]
async fn attaches_readable_file_links_and_references_unreadable_ones_in_place() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let file = file_url(&dir.path().join("notes.md"));
    let folder = file_url(&dir.path().join("src"));
    let missing = file_url(&dir.path().join("missing.md"));
    let image = file_url(&dir.path().join("local.png"));
    let missing_image = file_url(&dir.path().join("missing.png"));
    std::fs::write(dir.path().join("notes.md"), "# notes\n").unwrap();
    std::fs::write(dir.path().join("local.png"), "png").unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let acp = start_session(WireOptions::default(), json!({})).await;

    let response = acp
        .prompt_blocks(
            &acp.session_id,
            json!([
                { "type": "text", "text": "compare" },
                { "type": "text", "text": "hidden context", "annotations": { "audience": ["assistant"] } },
                { "type": "resource_link", "uri": file, "name": "notes.md" },
                { "type": "resource_link", "uri": missing, "name": "missing.md" },
                { "type": "resource_link", "uri": folder, "name": "src" },
                { "type": "image", "data": "", "mimeType": "image/png", "uri": "https://example.com/remote.png" },
                { "type": "image", "data": "", "mimeType": "image/png", "uri": image },
                { "type": "image", "data": "", "mimeType": "image/png", "uri": missing_image },
                { "type": "text", "text": "please" },
            ]),
        )
        .await
        .unwrap();

    assert_eq!(response["stopReason"], "end_turn");
    let submissions = acp.server.state().submissions.clone();
    assert_eq!(
        submissions[0],
        json!({
            "kind": "synthetic", "sessionID": acp.session_id, "text": "hidden context",
            "description": "ACP embedded context", "delivery": "steer", "resume": false,
        })
    );
    assert_matches(
        &submissions[1],
        &json!({
            "kind": "prompt",
            "text": format!("compare\n[missing.md]({missing})\n[remote.png](https://example.com/remote.png)\n[missing.png]({missing_image})\nplease"),
            "files": [
                { "uri": file, "name": "notes.md" },
                { "uri": folder, "name": "src" },
                { "uri": image, "name": "local.png" },
            ],
        }),
    );
    let error = acp
        .prompt_blocks(
            &acp.session_id,
            json!([{ "type": "text", "text": "look" }, { "type": "image", "data": "", "mimeType": "image/png" }]),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, -32602);
    assert!(error.message.contains("image content has no data or uri"));
    assert_eq!(acp.server.state().submissions.len(), 2);

    acp.prompt_blocks(
        &acp.session_id,
        json!([
            { "type": "resource", "resource": { "uri": "file:///src/a.ts#L12", "text": "body" } },
            { "type": "resource", "resource": { "uri": "untitled:notes", "text": "notes" } },
            { "type": "resource", "resource": { "uri": "not a uri", "text": "raw" } },
            { "type": "resource", "resource": { "uri": "file:///a.bin", "mimeType": "application/octet-stream", "blob": "AAE=" } },
            { "type": "resource", "resource": { "uri": "file:///b.bin", "blob": "AAE=" } },
            { "type": "resource_link", "uri": format!("zed://file?path={}", dir.path().join("notes.md").display()), "name": "" },
            { "type": "resource_link", "uri": "https://example.com/a", "name": "" },
            { "type": "image", "mimeType": "image/png", "data": "iVBO" },
            { "type": "text", "text": "seen by user", "annotations": { "audience": ["user"] } },
            { "type": "audio", "mimeType": "audio/wav", "data": "AA==" },
        ]),
    )
    .await
    .unwrap();
    // A line fragment names the line, a resource without a MIME type infers one, and user-only text or audio is left out.
    assert_matches(
        &acp.server.state().submissions[2],
        &json!({
            "kind": "prompt",
            "text": "[/src/a.ts:12]\nbody\n[untitled:notes]\nnotes\n[not a uri]\nraw\nhttps://example.com/a",
            "files": [
                { "uri": "data:application/octet-stream;base64,AAE=", "name": "a.bin" },
                { "uri": "data:application/octet-stream;base64,AAE=", "name": "b.bin" },
                { "uri": file, "name": "notes.md" },
                { "uri": "data:image/png;base64,iVBO", "name": "image" },
            ],
        }),
    );
}

#[tokio::test]
async fn reports_a_slash_commands_own_failure_message() {
    let acp = start_session(
        WireOptions {
            fetch: Some(Arc::new(|_, request| {
                let path = request["path"].as_str().unwrap_or_default();
                if path.starts_with("/api/session/") && path.ends_with("/command") {
                    return Some(Box::pin(async {
                        json_response(
                            500,
                            json!({
                                "_tag": "CommandExecutionError",
                                "command": "review",
                                "message": "Usage: /review <target>",
                            }),
                        )
                    }));
                }
                None
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    let error = acp.prompt(&acp.session_id, "/review").await.unwrap_err();
    assert_eq!(
        error.json(),
        json!({
            "code": -32603,
            "message": "Internal error: Usage: /review <target>",
            "data": { "service": "command", "errorName": "CommandExecutionError" },
        })
    );
}

#[tokio::test]
async fn offers_skills_as_slash_commands_and_attaches_the_skill() {
    let acp = start_wire(WireOptions::default()).await;
    acp.server.state().skills = vec![
        json!({ "id": "aws", "name": "aws", "description": "AWS observability", "path": "/skills/aws/SKILL.md", "content": "" }),
        json!({ "id": "review", "name": "review", "path": "/skills/review/SKILL.md", "content": "" }),
    ];
    acp.initialize(json!({})).await;
    let session = acp.new_session("/workspace", json!([])).await.unwrap();
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    acp.prompt(&session_id, "/aws check the logs").await.unwrap();

    let commands =
        acp.wait_for_update("commands", |item| item["update"]["sessionUpdate"] == "available_commands_update").await;
    assert_eq!(
        commands["update"],
        json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                { "name": "review", "description": "Review changes" },
                { "name": "compact", "description": "Compact the session" },
                { "name": "aws", "description": "AWS observability" },
            ],
        })
    );
    assert_matches(
        &acp.server.state().prompts()[0],
        &json!({ "text": "/aws check the logs", "skills": [{ "id": "aws" }] }),
    );
}

#[tokio::test]
async fn reports_the_cost_of_a_session_and_its_subagents() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                turn(&call.session_id, &call.id, vec![step_ended(&call.session_id, "msg_assistant", "stop", tokens(1))])
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    {
        let mut state = acp.server.state();
        let mut root = make_session(&acp.session_id, "/workspace");
        root["cost"] = json!(4);
        state.sessions.insert(acp.session_id.clone(), root);
        let mut child = make_session("ses_child", "/workspace");
        child["cost"] = json!(100);
        child["parentID"] = json!(acp.session_id);
        state.sessions.insert("ses_child".to_owned(), child);
        let mut grandchild = make_session("ses_grandchild", "/workspace");
        grandchild["cost"] = json!(0.5);
        grandchild["parentID"] = json!("ses_child");
        state.sessions.insert("ses_grandchild".to_owned(), grandchild);
        let mut other = make_session("ses_other", "/workspace");
        other["cost"] = json!(1000);
        state.sessions.insert("ses_other".to_owned(), other);
    }

    acp.prompt(&acp.session_id, "delegate").await.unwrap();

    let usage = acp.wait_for_update("usage", |item| item["update"]["sessionUpdate"] == "usage_update").await;
    assert_matches(&usage["update"], &json!({ "cost": { "amount": 104.5, "currency": "USD" } }));
}

#[tokio::test]
async fn maps_failures_to_acp_errors() {
    type Failure = fn(&str) -> Value;
    let rows: Vec<(&str, Failure, Value)> = vec![
        (
            "an execution quota failure",
            |session| {
                failed(
                    session,
                    json!({
                        "type": "provider.quota",
                        "message": "Weekly limit reached",
                        "status": 429,
                        "retryAfterMs": 3_600_000,
                    }),
                )
            },
            json!({
                "code": -32003,
                "message": "Weekly limit reached",
                "data": {
                    "service": "session",
                    "errorName": "provider.quota",
                    "status": 429,
                    "retryAfterMs": 3_600_000,
                },
            }),
        ),
        (
            "a step quota failure",
            |session| {
                durable_event(
                    "session.step.failed",
                    json!({
                        "sessionID": session,
                        "assistantMessageID": "msg_quota",
                        "error": { "type": "provider.quota", "message": "Monthly limit reached", "status": 429 },
                    }),
                )
            },
            json!({
                "code": -32003,
                "message": "Monthly limit reached",
                "data": { "service": "session", "errorName": "provider.quota", "status": 429 },
            }),
        ),
        (
            "an execution auth failure",
            |session| failed(session, json!({ "type": "provider.auth", "message": "missing key" })),
            json!({ "code": -32000 }),
        ),
        (
            "a step auth failure",
            |session| {
                durable_event(
                    "session.step.failed",
                    json!({ "sessionID": session, "assistantMessageID": "msg_auth", "error": { "type": "provider.auth", "message": "expired" } }),
                )
            },
            json!({ "code": -32000 }),
        ),
        (
            "another execution failure",
            |session| failed(session, json!({ "type": "provider.rate-limit", "message": "slow down" })),
            json!({ "code": -32603, "message": "Internal error: slow down" }),
        ),
        (
            "an execution failure with a provider status and retry delay",
            |session| {
                failed(
                    session,
                    json!({
                        "type": "provider.rate-limit",
                        "message": "Rate limit reached",
                        "status": 429,
                        "retryAfterMs": 60_000,
                    }),
                )
            },
            json!({
                "code": -32603,
                "message": "Internal error: Rate limit reached",
                "data": {
                    "service": "session",
                    "errorName": "provider.rate-limit",
                    "status": 429,
                    "retryAfterMs": 60_000,
                },
            }),
        ),
        (
            "a step failure with a provider status",
            |session| {
                durable_event(
                    "session.step.failed",
                    json!({
                        "sessionID": session,
                        "assistantMessageID": "msg_auth",
                        "error": { "type": "provider.unavailable", "message": "Overloaded", "status": 503 },
                    }),
                )
            },
            json!({
                "code": -32603,
                "data": { "service": "session", "errorName": "provider.unavailable", "status": 503 },
            }),
        ),
    ];
    for (name, failure, expected) in rows {
        let acp = start_session(
            WireOptions {
                on_prompt: Some(events(move |call| {
                    vec![
                        delivered(&call.session_id, &call.id),
                        text_delta(&call.session_id, "msg_auth", "partial", 0),
                        failure(&call.session_id),
                        succeeded(&call.session_id),
                    ]
                })),
                ..WireOptions::default()
            },
            json!({}),
        )
        .await;
        let error = acp.prompt(&acp.session_id, "hello").await.unwrap_err();
        assert!(crate::wire::matches(&error.json(), &expected), "{name}: {}", error.json());
    }
}

#[tokio::test]
async fn session_cancel_during_setup_or_before_admission_returns_cancelled() {
    let dir = opencode_util::temp::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.md"), "# notes\n").unwrap();
    let aborted = CancellationToken::new();
    let seen = aborted.clone();
    let hook: Hook<PromptCall> = Arc::new(move |call| {
        let seen = seen.clone();
        // Dropping the request drops this hook, so a separate task watches for the abort.
        let aborted = call.aborted.clone();
        tokio::spawn(async move {
            aborted.cancelled().await;
            seen.cancel();
        });
        Box::pin(async move {
            call.aborted.cancelled().await;
            Vec::new()
        })
    });
    let acp = start_session(WireOptions { on_prompt: Some(hook), ..WireOptions::default() }, json!({})).await;

    // The linked file's readability check holds the prompt in setup, before it submits.
    let link = file_url(&dir.path().join("notes.md"));
    let preparing = tokio::spawn(acp.begin(
        "session/prompt",
        json!({ "sessionId": acp.session_id, "prompt": [{ "type": "resource_link", "uri": link, "name": "notes.md" }] }),
        None,
    ));
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));

    assert_eq!(preparing.await.unwrap().unwrap(), json!({ "stopReason": "cancelled", "_meta": {} }));
    assert!(acp.server.state().submissions.is_empty());

    let prompt = tokio::spawn(acp.begin_prompt("hello"));
    acp.until("prompt submission", || (acp.server.state().submissions.len() == 1).then_some(())).await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));

    assert_eq!(prompt.await.unwrap().unwrap(), json!({ "stopReason": "cancelled", "_meta": {} }));
    tokio::time::timeout(Duration::from_secs(5), aborted.cancelled()).await.expect("the submission was abandoned");
    assert_eq!(acp.server.state().interrupts, vec![acp.session_id.clone()]);
}

#[tokio::test]
async fn session_cancel_forwards_the_servers_wind_down_before_resolving_cancelled() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                if call.text == "again" {
                    return turn(session, &call.id, Vec::new());
                }
                vec![
                    delivered(session, &call.id),
                    tool_started(session, "call_sleep", "shell"),
                    tool_called(session, "call_sleep", json!({ "command": "sleep 60" })),
                    durable_event(
                        "session.compaction.started",
                        json!({ "sessionID": session, "reason": "manual", "inputID": call.id }),
                    ),
                    text_delta(session, "msg_held", "working", 0),
                ]
            })),
            on_interrupt: Some(Arc::new(|session: String| {
                Box::pin(async move {
                    let mut step_tokens = tokens(1);
                    step_tokens["input"] = json!(30);
                    step_tokens["output"] = json!(3);
                    vec![
                        tool_failed(
                            &session,
                            "call_sleep",
                            json!({ "error": { "type": "aborted", "message": "interrupted" } }),
                        ),
                        durable_event(
                            "session.compaction.failed",
                            json!({
                                "sessionID": session, "reason": "manual",
                                "error": { "type": "compaction.interrupted", "message": "Compaction was interrupted" },
                            }),
                        ),
                        durable_event(
                            "session.step.failed",
                            json!({
                                "sessionID": session, "assistantMessageID": "msg_held",
                                "error": { "type": "aborted", "message": "interrupted" },
                                "cost": 0, "tokens": step_tokens,
                            }),
                        ),
                        interrupted(&session),
                    ]
                })
            })),
            ..WireOptions::default()
        },
        json!({ "session": { "compaction": {} } }),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("hello"));
    admitted(&acp).await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));

    assert_eq!(
        prompt.await.unwrap().unwrap(),
        json!({
            "stopReason": "cancelled",
            "usage": { "inputTokens": 30, "outputTokens": 3, "totalTokens": 33 },
            "_meta": {},
        })
    );
    let before = received_before_response(&acp);
    assert!(before.iter().any(|update| crate::wire::matches(
        update,
        &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_sleep", "status": "failed" })
    )));
    assert!(
        before
            .iter()
            .any(|update| crate::wire::matches(update, &json!({ "sessionUpdate": "usage_update", "used": 33 })))
    );
    let compactions: Vec<Value> =
        before.iter().filter(|update| update["sessionUpdate"] == "compaction_update").cloned().collect();
    assert_matches(
        &json!(compactions),
        &json!([{ "status": "in_progress" }, { "status": "cancelled", "summary": null }]),
    );
    assert_eq!(acp.server.state().interrupts, vec![acp.session_id.clone()]);
    assert_eq!(acp.prompt(&acp.session_id, "again").await.unwrap()["stopReason"], "end_turn");
}

#[tokio::test]
async fn stops_waiting_for_a_wind_down_that_never_ends_and_fails_the_tools_left_running() {
    let acp = start_session(
        WireOptions {
            drain_timeout: Some(Duration::from_millis(50)),
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                vec![
                    delivered(session, &call.id),
                    tool_started(session, "call_stuck", "shell"),
                    tool_called(session, "call_stuck", json!({ "command": "sleep 60" })),
                    durable_event(
                        "session.compaction.started",
                        json!({ "sessionID": session, "reason": "manual", "inputID": call.id }),
                    ),
                    ephemeral_event("session.compaction.delta", json!({ "sessionID": session, "text": "partial" })),
                    text_delta(session, "msg_held", "working", 0),
                ]
            })),
            ..WireOptions::default()
        },
        json!({ "session": { "compaction": {} } }),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("hello"));
    admitted(&acp).await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));

    assert_eq!(prompt.await.unwrap().unwrap(), json!({ "stopReason": "cancelled", "_meta": {} }));
    let before = received_before_response(&acp);
    assert!(before.iter().any(|update| crate::wire::matches(
        update,
        &json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_stuck", "status": "failed",
            "rawOutput": { "error": "Cancelled" },
        })
    )));
    let compaction_id = acp.server.state().prompts()[0]["id"].clone();
    let compactions: Vec<Value> = before
        .into_iter()
        .filter(|update| update["sessionUpdate"].as_str().is_some_and(|kind| kind.starts_with("compaction_")))
        .collect();
    assert_eq!(
        compactions,
        vec![
            json!({ "sessionUpdate": "compaction_update", "compactionId": compaction_id, "status": "in_progress" }),
            json!({ "sessionUpdate": "compaction_summary_chunk", "compactionId": compaction_id, "content": { "type": "text", "text": "partial" } }),
            json!({ "sessionUpdate": "compaction_update", "compactionId": compaction_id, "status": "cancelled", "summary": null }),
        ]
    );
}

#[tokio::test]
async fn reports_full_file_diffs_for_a_completed_edit_and_patch() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    let file = |name: &str| resolve_from(&root, name);
    let edited = "one\r\nthree\r\n";
    let indented = "  const x = 1\n  const y = 3\n";
    let formatted = "keep\nnew\n// formatted\n";
    let added = "two\n";
    for (name, text) in
        [("edited.ts", edited), ("indented.ts", indented), ("formatted.ts", formatted), ("added.ts", added)]
    {
        std::fs::write(file(name), text).unwrap();
    }
    let patch = [
        "*** Begin Patch",
        "*** Update File: indented.ts",
        "@@",
        "   const x = 1",
        "-  const y = 2",
        "+  const y = 3",
        "*** Update File: formatted.ts",
        "@@",
        " keep",
        "-old",
        "+new",
        "*** Add File: added.ts",
        "+two",
        "*** Delete File: gone.ts",
        "*** End Patch",
    ]
    .join("\n");
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(move |call| {
            let session = call.session_id.as_str();
            turn(
                session,
                &call.id,
                vec![
                    tool_started(session, "call_edit", "edit"),
                    tool_called(
                        session,
                        "call_edit",
                        json!({ "path": "edited.ts", "oldString": "two", "newString": "three" }),
                    ),
                    tool_succeeded(
                        session,
                        "call_edit",
                        json!({ "files": [file_diff("edited.ts", "one\r\ntwo\r\n", edited, "modified")] }),
                        "edited",
                    ),
                    tool_started(session, "call_patch", "patch"),
                    tool_called(session, "call_patch", json!({ "patchText": patch })),
                    tool_succeeded(
                        session,
                        "call_patch",
                        json!({ "files": [
                            trimmed("indented.ts", "  const x = 1\n  const y = 2\n", indented),
                            file_diff("formatted.ts", "keep\nold\n", formatted, "modified"),
                            file_diff("added.ts", "", added, "added"),
                            file_diff("gone.ts", "gone\n", "", "deleted"),
                            file_diff("missing.ts", "one\n", "two\n", "modified"),
                        ] }),
                        "patched",
                    ),
                    tool_started(session, "call_snippet", "edit"),
                    tool_called(
                        session,
                        "call_snippet",
                        json!({ "path": "edited.ts", "oldString": "two", "newString": "three" }),
                    ),
                    tool_succeeded(session, "call_snippet", json!({}), "edited"),
                ],
            )
        })),
        ..WireOptions::default()
    })
    .await;
    acp.initialize(json!({})).await;
    let session = acp.new_session(&root, json!([])).await.unwrap();

    acp.prompt(session["sessionId"].as_str().unwrap(), "edit the files").await.unwrap();

    let completed = |id: &str| {
        acp.updates()
            .into_iter()
            .map(|item| item["update"].clone())
            .find(|update| {
                update["sessionUpdate"] == "tool_call_update"
                    && update["toolCallId"] == id
                    && update["status"] == "completed"
            })
            .unwrap()
    };
    let text = |text: &str| json!({ "type": "content", "content": { "type": "text", "text": text } });
    let diff = |name: &str, old: Value, new: &str| json!({ "type": "diff", "path": file(name), "oldText": old, "newText": new });
    assert_matches(
        &completed("call_edit"),
        &json!({ "content": [text("edited"), diff("edited.ts", json!("one\r\ntwo\r\n"), edited)] }),
    );
    assert_matches(
        &completed("call_patch"),
        &json!({ "content": [
            text("patched"),
            diff("indented.ts", json!("  const x = 1\n  const y = 2\n"), indented),
            diff("formatted.ts", json!("keep\nold\n"), formatted),
            diff("added.ts", Value::Null, added),
            diff("gone.ts", json!("gone\n"), ""),
        ] }),
    );
    assert_matches(&completed("call_snippet"), &json!({ "content": [text("edited")] }));
}

#[tokio::test]
async fn streams_a_later_wake_after_cancelling_without_child_or_shell() {
    let acp = start_session(held(), json!({})).await;
    let prompt = tokio::spawn(acp.begin_prompt("hold"));
    admitted(&acp).await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "cancelled");
    acp.server.send(&turn(&acp.session_id, "msg_w", vec![text_delta(&acp.session_id, "msg_r", "after cancel", 0)]));
    acp.wait_for_update("wake", |u| u["update"]["content"]["text"] == "after cancel").await;
}

#[tokio::test]
async fn cancel_request_on_the_prompt_cancels_the_turn_like_session_cancel() {
    let acp = start_session(held(), json!({})).await;
    let cancel = CancellationToken::new();

    let prompt = tokio::spawn(acp.begin(
        "session/prompt",
        json!({ "sessionId": acp.session_id, "prompt": [{ "type": "text", "text": "hold" }] }),
        Some(cancel.clone()),
    ));
    admitted(&acp).await;
    cancel.cancel();

    assert_matches(&prompt.await.unwrap().unwrap(), &json!({ "stopReason": "cancelled" }));
    assert_eq!(acp.server.state().interrupts, vec![acp.session_id.clone()]);
    assert_eq!(acp.prompt(&acp.session_id, "again").await.unwrap()["stopReason"], "end_turn");
}

async fn close_or_delete(method: &str) {
    let acp = start_session(held(), json!({})).await;
    let other = acp.new_session("/workspace", json!([])).await.unwrap();
    let other = other["sessionId"].as_str().unwrap().to_owned();

    let order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let prompt_order = order.clone();
    let holding = acp.begin_prompt("hold");
    let prompt = tokio::spawn(async move {
        let result = holding.await;
        lock(&prompt_order).push("prompt".to_owned());
        result
    });
    admitted(&acp).await;
    let response = acp.request(method, json!({ "sessionId": acp.session_id })).await.unwrap();
    lock(&order).push(method.to_owned());

    assert_eq!(response, json!({}));
    assert_matches(&prompt.await.unwrap().unwrap(), &json!({ "stopReason": "cancelled" }));
    assert_eq!(*lock(&order), vec!["prompt".to_owned(), method.to_owned()]);
    assert_eq!(acp.server.state().interrupts, vec![acp.session_id.clone()]);
    assert_eq!(acp.server.state().sessions.contains_key(&acp.session_id), method == "session/close");
    assert_matches(
        &acp.prompt(&acp.session_id, "again").await.unwrap_err().json(),
        &json!({ "code": -32602, "data": { "sessionId": acp.session_id } }),
    );
    assert_eq!(acp.prompt(&other, "still here").await.unwrap()["stopReason"], "end_turn");
    assert_eq!(acp.prompt(&other, "/review now").await.unwrap()["stopReason"], "end_turn");
    acp.request("session/close", json!({ "sessionId": other })).await.unwrap();
    assert_eq!(acp.server.state().interrupts, vec![acp.session_id.clone(), other]);
}

#[tokio::test]
async fn session_close_settles_the_active_turn_before_responding() {
    close_or_delete("session/close").await;
}

#[tokio::test]
async fn session_delete_settles_the_active_turn_before_responding() {
    close_or_delete("session/delete").await;
}

#[tokio::test]
async fn rejects_a_second_prompt_while_one_is_active() {
    let acp = start_session(held(), json!({})).await;
    let prompt = tokio::spawn(acp.begin_prompt("hold"));
    admitted(&acp).await;

    let error = acp.prompt(&acp.session_id, "again").await.unwrap_err();

    assert_eq!(
        error.json(),
        json!({
            "code": -32603,
            "message": format!("Internal error: Session already has an active ACP prompt: {}", acp.session_id),
            "data": { "service": "session" },
        })
    );
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));
    assert_matches(
        &prompt.await.unwrap().unwrap(),
        &json!({ "stopReason": "cancelled", "_meta": { "opencode/retry": { "attempt": 1, "nextRetryAt": "1970-01-01T00:00:00.000Z" } } }),
    );
}
