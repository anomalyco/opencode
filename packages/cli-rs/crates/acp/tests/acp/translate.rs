use opencode_acp::translate::{self, Event, Output, StartKind, Terminal, TurnContext, TurnStart, TurnState};
use serde_json::{Value, json};

use crate::wire::{
    assert_matches, background_shell, child_created, child_created_with, delivered, durable_event, failed,
    reasoning_delta, shell_notice, step_ended, step_started, succeeded, text_delta, tool_called, tool_failed,
    tool_progress, tool_started, tool_succeeded, usage, usage_updated,
};

const ROOT: &str = "ses_root";

fn ctx(child_updates: bool) -> TurnContext {
    TurnContext {
        session_id: ROOT.to_owned(),
        cwd: "/workspace".to_owned(),
        start: Some(TurnStart { kind: StartKind::Input, id: "msg_input".to_owned() }),
        child_updates,
        compaction: false,
    }
}

fn live(events: Vec<Value>) -> Vec<Value> {
    let mut all = vec![delivered(ROOT, "msg_input")];
    all.extend(events);
    all
}

struct Run {
    state: TurnState,
    updates: Vec<Value>,
    children: Vec<Value>,
    terminal: Option<Terminal>,
}

fn run(events: &[Value], ctx: &TurnContext) -> Run {
    let mut result = Run { state: TurnState::default(), updates: Vec::new(), children: Vec::new(), terminal: None };
    for (index, event) in events.iter().enumerate() {
        let mut event = event.clone();
        event["id"] = json!(format!("evt_{}", index + 1));
        let event: Event = serde_json::from_value(event).unwrap();
        let folded = translate::fold(&mut result.state, &event, ctx);
        for output in folded.outputs {
            match output {
                Output::SessionUpdate { update, .. } => result.updates.push(json!(update)),
                Output::ChildUpdate { update, .. } => result.children.push(json!(update)),
                _ => {}
            }
        }
        if folded.terminal.is_some() {
            result.terminal = folded.terminal;
        }
    }
    result
}

fn updates(outputs: &[Output]) -> Value {
    json!(
        outputs
            .iter()
            .filter_map(|output| match output {
                Output::SessionUpdate { update, .. } => Some(json!(update)),
                _ => None,
            })
            .collect::<Vec<_>>()
    )
}

/// The fields a row checks, as `translate()` in the TS test builds them.
fn translated(events: &[Value], ctx: &TurnContext) -> Value {
    let mut result = run(events, ctx);
    let terminal = result.terminal.map(|terminal| match terminal {
        Terminal::Succeeded => "succeeded",
        Terminal::Failed => "failed",
        Terminal::Interrupted => "interrupted",
    });
    let usage = result.state.usage.map(|usage| {
        let last = usage.last;
        json!({
            "input": translate::number(last.input), "output": translate::number(last.output),
            "reasoning": translate::number(last.reasoning),
            "cache": { "read": translate::number(last.cache_read), "write": translate::number(last.cache_write) },
        })
    });
    json!({
        "updates": result.updates,
        "children": result.children,
        "terminal": terminal,
        "response": result.terminal.map(|terminal| translate::response(&result.state, ROOT, terminal)),
        "failure": translate::failure(&result.state).map(|failure| failure.tag()),
        "context": usage,
        "pending": translate::pending(&result.state),
        "abandoned": updates(&translate::abandon(&mut result.state, ctx).outputs),
    })
}

fn child_meta(id: &str, parent: &str, depth: u64, title: &str) -> Value {
    json!({ "opencode/child-session": { "id": id, "parentID": parent, "depth": depth, "title": title } })
}

fn step_failed(error: Value, tokens: Option<Value>) -> Value {
    let mut data = json!({ "sessionID": ROOT, "assistantMessageID": "msg_1", "error": error });
    if let Some(tokens) = tokens {
        data["cost"] = json!(0);
        data["tokens"] = tokens;
    }
    durable_event("session.step.failed", data)
}

fn child_retry() -> Value {
    durable_event(
        "session.retry.scheduled",
        json!({
            "sessionID": "ses_child", "assistantMessageID": "msg_child", "attempt": 2, "at": 1_000,
            "error": { "type": "provider.transport", "message": "lost" },
        }),
    )
}

#[test]
fn turn_translation() {
    let rows: Vec<(&str, bool, Vec<Value>, Value)> = vec![
        (
            "ignores a session's events until its own input is delivered",
            false,
            vec![text_delta(ROOT, "msg_early", "early", 0), delivered(ROOT, "msg_other_input"), succeeded(ROOT)],
            json!({ "updates": [], "terminal": null }),
        ),
        (
            "ignores other sessions' events",
            false,
            live(vec![
                delivered("ses_other", "msg_input"),
                text_delta("ses_other", "msg_other", "other", 0),
                text_delta(ROOT, "msg_ok", "accepted", 0),
            ]),
            json!({ "updates": [{ "sessionUpdate": "agent_message_chunk", "messageId": "msg_ok" }] }),
        ),
        (
            "sends text and reasoning delivered only in their ended snapshots",
            false,
            live(vec![
                durable_event(
                    "session.reasoning.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "think" }),
                ),
                durable_event(
                    "session.text.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "answer" }),
                ),
            ]),
            json!({ "updates": [
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:0", "content": { "text": "think" } },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a", "content": { "text": "answer" } },
            ] }),
        ),
        (
            "sends only what an ended snapshot adds beyond the streamed deltas",
            false,
            live(vec![
                text_delta(ROOT, "msg_a", "ans", 0),
                durable_event(
                    "session.text.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "answer" }),
                ),
                reasoning_delta(ROOT, "msg_a", "think", 1),
                durable_event(
                    "session.reasoning.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 1, "text": "think" }),
                ),
            ]),
            json!({ "updates": [
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a", "content": { "text": "ans" } },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a", "content": { "text": "wer" } },
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:1", "content": { "text": "think" } },
            ] }),
        ),
        (
            "ignores empty and rewritten ended snapshots and separates shared ordinals",
            false,
            live(vec![
                text_delta(ROOT, "msg_a", "same", 0),
                reasoning_delta(ROOT, "msg_a", "thi", 0),
                durable_event(
                    "session.text.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "same" }),
                ),
                durable_event(
                    "session.reasoning.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "think" }),
                ),
                text_delta(ROOT, "msg_b", "draft", 0),
                durable_event(
                    "session.text.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_b", "ordinal": 0, "text": "revised" }),
                ),
                durable_event(
                    "session.text.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_c", "ordinal": 0, "text": "" }),
                ),
                durable_event(
                    "session.reasoning.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_c", "ordinal": 0, "text": "" }),
                ),
            ]),
            json!({ "updates": [
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a", "content": { "text": "same" } },
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:0", "content": { "text": "thi" } },
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:0", "content": { "text": "nk" } },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_b", "content": { "text": "draft" } },
            ] }),
        ),
        (
            "streams separate text parts of one message with distinct message IDs",
            false,
            live(vec![
                text_delta(ROOT, "msg_a", "Checking the file.", 0),
                text_delta(ROOT, "msg_a", " Still checking.", 0),
                text_delta(ROOT, "msg_a", "Found it.", 1),
                durable_event(
                    "session.text.ended",
                    json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 1, "text": "Found it. Done." }),
                ),
            ]),
            json!({ "updates": [
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a", "content": { "text": "Checking the file." } },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a", "content": { "text": " Still checking." } },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a:text:1", "content": { "text": "Found it." } },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a:text:1", "content": { "text": " Done." } },
            ] }),
        ),
        (
            "ends a length-limited step with max_tokens",
            false,
            live(vec![step_ended(ROOT, "msg_1", "length", usage(1, 1, 0, 0, 0)), succeeded(ROOT)]),
            json!({ "response": { "stopReason": "max_tokens" } }),
        ),
        (
            "ends a content-filtered step with refusal",
            false,
            live(vec![step_ended(ROOT, "msg_1", "content-filter", usage(1, 1, 0, 0, 0)), succeeded(ROOT)]),
            json!({ "response": { "stopReason": "refusal" } }),
        ),
        (
            "ends a content-filter failure with refusal and no error",
            false,
            live(vec![failed(ROOT, json!({ "type": "provider.content-filter", "message": "blocked" }))]),
            json!({ "response": { "stopReason": "refusal" }, "failure": null }),
        ),
        (
            "ends a server-side interruption with cancelled",
            false,
            live(vec![durable_event(
                "session.execution.interrupted",
                json!({ "sessionID": ROOT, "reason": "shutdown" }),
            )]),
            json!({ "terminal": "interrupted", "response": { "stopReason": "cancelled" } }),
        ),
        (
            "ends an aborted execution with cancelled and no error",
            false,
            live(vec![failed(ROOT, json!({ "type": "aborted", "message": "interrupted" }))]),
            json!({ "response": { "stopReason": "cancelled" }, "failure": null }),
        ),
        (
            "sums usage across steps and reports thought and cache tokens",
            false,
            live(vec![
                step_ended(ROOT, "msg_1", "tool-calls", usage(100, 10, 0, 0, 50)),
                step_ended(ROOT, "msg_2", "stop", usage(20, 5, 3, 150, 0)),
                succeeded(ROOT),
            ]),
            json!({
                "response": { "usage": {
                    "inputTokens": 120, "outputTokens": 15, "thoughtTokens": 3,
                    "cachedReadTokens": 150, "cachedWriteTokens": 50, "totalTokens": 338,
                } },
                "context": usage(20, 5, 3, 150, 0),
            }),
        ),
        (
            "counts a failed step's tokens and clears its error when the next step starts",
            false,
            live(vec![
                step_failed(
                    json!({ "type": "provider.stream", "message": "stream interrupted" }),
                    Some(usage(40, 4, 0, 0, 0)),
                ),
                durable_event(
                    "session.step.started",
                    json!({
                        "sessionID": ROOT, "assistantMessageID": "msg_2", "agent": "build",
                        "model": { "providerID": "test", "id": "test-model" }, "started": 0,
                    }),
                ),
                step_ended(ROOT, "msg_2", "stop", usage(20, 7, 0, 0, 0)),
                succeeded(ROOT),
            ]),
            json!({
                "response": { "stopReason": "end_turn", "usage": { "inputTokens": 60, "outputTokens": 11, "totalTokens": 71 } },
                "failure": null,
                "context": usage(20, 7, 0, 0, 0),
            }),
        ),
        (
            "excludes child session steps and running totals from the turn usage",
            false,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                step_ended("ses_child", "msg_child", "stop", usage(500, 50, 0, 0, 0)),
                usage_updated("ses_child", usage(500, 50, 0, 0, 0)),
                succeeded("ses_child"),
                step_ended(ROOT, "msg_root", "stop", usage(20, 7, 0, 0, 0)),
                usage_updated(ROOT, usage(99, 99, 0, 0, 0)),
                succeeded(ROOT),
            ]),
            json!({
                "response": { "usage": { "inputTokens": 20, "outputTokens": 7, "totalTokens": 27 } },
                "context": usage(20, 7, 0, 0, 0),
            }),
        ),
        (
            "fails a tool call with its partial content and error",
            false,
            live(vec![
                tool_started(ROOT, "call_fail", "read"),
                tool_called(ROOT, "call_fail", json!({ "path": "/workspace/missing.ts" })),
                tool_failed(
                    ROOT,
                    "call_fail",
                    json!({
                        "error": { "type": "tool.error", "message": "not found" },
                        "metadata": { "bytes": 0 },
                        "content": [{ "type": "text", "text": "opening" }],
                    }),
                ),
            ]),
            json!({ "updates": [
                { "status": "pending" },
                { "status": "in_progress" },
                {
                    "status": "failed", "kind": "read",
                    "locations": [{ "path": "/workspace/missing.ts" }],
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "opening" } },
                        { "type": "content", "content": { "type": "text", "text": "not found" } },
                    ],
                    "rawOutput": { "metadata": { "bytes": 0 }, "error": "not found" },
                },
            ] }),
        ),
        (
            "projects a child's tool call onto the parent with its ID and title prefixed",
            false,
            live(vec![child_created("ses_child", ROOT, "Explore"), tool_started("ses_child", "call_1", "read")]),
            json!({
                "updates": [{
                    "sessionUpdate": "tool_call", "toolCallId": "ses_child:call_1", "title": "Explore: read",
                    "_meta": child_meta("ses_child", ROOT, 1, "Explore"),
                }],
                "children": [],
            }),
        ),
        (
            "projects a nested child with its depth and its own parent, and ignores unrelated sessions",
            false,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                child_created("ses_grandchild", "ses_child", "Deeper"),
                child_created("ses_stranger", "ses_unknown", "Unrelated"),
                tool_started("ses_grandchild", "call_1", "read"),
                text_delta("ses_stranger", "msg_stranger", "ignored", 0),
            ]),
            json!({ "updates": [{
                "toolCallId": "ses_grandchild:call_1", "title": "Deeper: read",
                "_meta": child_meta("ses_grandchild", "ses_child", 2, "Deeper"),
            }] }),
        ),
        (
            "routes child work to the extension when the client supports it",
            true,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                durable_event("session.execution.started", json!({ "sessionID": "ses_child" })),
                text_delta("ses_child", "msg_child", "nested", 0),
                failed("ses_child", json!({ "type": "tool.error", "message": "boom" })),
            ]),
            json!({
                "updates": [],
                "terminal": null,
                "children": [
                    { "childSessionId": "ses_child", "parentSessionId": ROOT, "depth": 1, "type": "status", "status": "created" },
                    { "childSessionId": "ses_child", "type": "status", "status": "running" },
                    { "childSessionId": "ses_child", "type": "update", "update": { "sessionUpdate": "agent_message_chunk" } },
                    { "childSessionId": "ses_child", "type": "status", "status": "failed", "error": { "type": "tool.error" } },
                ],
            }),
        ),
        (
            "sends a client without the extension no model or token total, and still clears a child's retry",
            false,
            live(vec![
                child_created_with("ses_child", ROOT, "Explore", json!({ "id": "first", "providerID": "test" })),
                child_retry(),
                step_started("ses_child", json!({ "id": "first", "providerID": "test" })),
                usage_updated("ses_child", usage(10, 1, 0, 0, 0)),
            ]),
            json!({
                "updates": [{ "_meta": { "opencode/retry": { "attempt": 2 } } }, { "_meta": { "opencode/retry": null } }],
                "children": [],
            }),
        ),
        (
            "fails the tools a cancelled turn left open, including a child's",
            false,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                tool_started(ROOT, "call_root", "shell"),
                tool_called(ROOT, "call_root", json!({ "command": "sleep 60" })),
                tool_progress(ROOT, "call_root", json!({ "pid": 1 })),
                tool_started("ses_child", "call_child", "read"),
            ]),
            json!({ "abandoned": [
                {
                    "toolCallId": "call_root", "status": "failed", "rawInput": { "command": "sleep 60" },
                    "rawOutput": { "metadata": { "pid": 1 }, "error": "Cancelled" },
                },
                { "toolCallId": "ses_child:call_child", "status": "failed", "title": "Explore: read" },
            ] }),
        ),
        (
            "keeps a background shell pending after its turn ends",
            false,
            live([background_shell(ROOT, "sh_bg"), vec![succeeded(ROOT)]].concat()),
            json!({ "terminal": "succeeded", "pending": true }),
        ),
        (
            "keeps a background shell pending until its queued notice is delivered",
            false,
            live(
                [
                    background_shell(ROOT, "sh_bg"),
                    vec![shell_notice(ROOT, "msg_notice", "sh_bg", true), succeeded(ROOT)],
                ]
                .concat(),
            ),
            json!({ "pending": true }),
        ),
        (
            "settles a background shell once its notice is delivered",
            false,
            live(
                [
                    background_shell(ROOT, "sh_bg"),
                    vec![shell_notice(ROOT, "msg_notice", "sh_bg", true), delivered(ROOT, "msg_notice")],
                ]
                .concat(),
            ),
            json!({ "pending": false }),
        ),
        (
            "settles a background shell whose notice is cancelled",
            false,
            live(
                [
                    background_shell(ROOT, "sh_bg"),
                    vec![
                        shell_notice(ROOT, "msg_notice", "sh_bg", true),
                        durable_event("session.inbox.cancelled", json!({ "sessionID": ROOT, "inboxID": "msg_notice" })),
                    ],
                ]
                .concat(),
            ),
            json!({ "pending": false }),
        ),
        (
            "settles a shell that exits before its call's result arrives",
            false,
            live(
                [
                    vec![shell_notice(ROOT, "msg_notice", "sh_fast", true)],
                    background_shell(ROOT, "sh_fast"),
                    vec![delivered(ROOT, "msg_notice")],
                ]
                .concat(),
            ),
            json!({ "pending": false }),
        ),
        (
            "leaves a user's shell command, whose notice waits for the next prompt, out of pending work",
            false,
            live(vec![shell_notice(ROOT, "msg_user_shell", "sh_user", false), succeeded(ROOT)]),
            json!({ "pending": false }),
        ),
        (
            "keeps a finished child's background shell pending",
            false,
            live(
                [
                    vec![
                        child_created("ses_child", ROOT, "Explore"),
                        durable_event("session.execution.started", json!({ "sessionID": "ses_child" })),
                    ],
                    background_shell("ses_child", "sh_child"),
                    vec![succeeded("ses_child"), succeeded(ROOT)],
                ]
                .concat(),
            ),
            json!({ "terminal": "succeeded", "pending": true }),
        ),
    ];
    for (name, child_updates, events, expected) in rows {
        let actual = translated(&events, &ctx(child_updates));
        assert!(crate::wire::matches(&actual, &expected), "{name}\n  actual:   {actual}\n  expected: {expected}");
    }
}

#[test]
fn sends_exactly_each_childs_model_at_creation_and_every_step_and_its_own_running_token_total() {
    let first = json!({ "id": "first", "providerID": "test", "variant": "high" });
    let second = json!({ "id": "second", "providerID": "test" });
    let sent = |id: &str, parent: &str, depth: u64, title: &str, event: Value| {
        let mut update = json!({
            "rootSessionId": ROOT, "childSessionId": id, "parentSessionId": parent, "depth": depth, "title": title,
        });
        update.as_object_mut().unwrap().extend(event.as_object().unwrap().clone());
        update
    };
    let child = |event| sent("ses_child", ROOT, 1, "Explore", event);
    let grandchild = |event| sent("ses_grandchild", "ses_child", 2, "Deeper", event);
    let retried = |retry: Value| {
        let mut meta = child_meta("ses_child", ROOT, 1, "Explore");
        meta["opencode/retry"] = retry;
        child(json!({ "type": "update", "update": { "sessionUpdate": "session_info_update", "_meta": meta } }))
    };
    let result = run(
        &live(vec![
            child_created_with("ses_child", ROOT, "Explore", first.clone()),
            child_created("ses_grandchild", "ses_child", "Deeper"),
            child_retry(),
            step_started("ses_child", first.clone()),
            usage_updated("ses_child", usage(0, 0, 0, 0, 0)),
            step_started("ses_child", second.clone()),
            step_started("ses_grandchild", second.clone()),
            usage_updated("ses_grandchild", usage(4, 6, 0, 0, 0)),
            usage_updated("ses_stranger", usage(99, 99, 0, 0, 0)),
            usage_updated(ROOT, usage(99, 99, 0, 0, 0)),
            succeeded("ses_child"),
            usage_updated("ses_child", usage(300, 30, 5, 1000, 7)),
        ]),
        &ctx(true),
    );
    assert_eq!(result.updates, Vec::<Value>::new());
    assert!(result.state.usage.is_none());
    assert_eq!(
        result.children,
        vec![
            child(json!({ "type": "status", "status": "created" })),
            child(json!({ "type": "model", "model": first })),
            grandchild(json!({ "type": "status", "status": "created" })),
            retried(json!({
                "attempt": 2, "nextRetryAt": "1970-01-01T00:00:01.000Z",
                "error": { "type": "provider.transport", "message": "lost" },
            })),
            child(json!({ "type": "model", "model": first })),
            retried(Value::Null),
            child(json!({ "type": "usage", "tokens": usage(0, 0, 0, 0, 0) })),
            child(json!({ "type": "model", "model": second })),
            grandchild(json!({ "type": "model", "model": second })),
            grandchild(json!({ "type": "usage", "tokens": usage(4, 6, 0, 0, 0) })),
            child(json!({ "type": "status", "status": "completed" })),
            child(json!({ "type": "usage", "tokens": usage(300, 30, 5, 1000, 7) })),
        ]
    );
}

#[test]
fn clears_a_childs_retry_with_an_explicit_null_for_clients_without_the_extension() {
    let events = live(vec![
        child_created("ses_child", ROOT, "Explore"),
        child_retry(),
        step_started("ses_child", json!({ "id": "first", "providerID": "test" })),
    ]);
    let updates = run(&events, &ctx(false)).updates;
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[1]["_meta"].get("opencode/retry"), Some(&Value::Null));
}

#[test]
fn reports_a_pending_retry_and_clears_it_when_the_next_step_starts() {
    // `provider` stands for a field a newer server adds: the error passes through as it arrived.
    let error = json!({ "type": "provider.transport", "message": "lost", "provider": { "id": "p" } });
    let retry = durable_event(
        "session.retry.scheduled",
        json!({ "sessionID": ROOT, "assistantMessageID": "msg_1", "attempt": 2, "at": 1_000, "error": error }),
    );
    let pending = run(&live(vec![retry.clone()]), &ctx(false));
    assert_matches(
        &json!(pending.updates),
        &json!([{ "sessionUpdate": "session_info_update", "_meta": { "opencode/retry": { "attempt": 2, "nextRetryAt": "1970-01-01T00:00:01.000Z", "error": error } } }]),
    );
    assert_eq!(
        translate::response(&pending.state, ROOT, Terminal::Interrupted)["_meta"],
        json!({ "opencode/retry": { "attempt": 2, "nextRetryAt": "1970-01-01T00:00:01.000Z", "error": error } })
    );

    let cleared = run(
        &live(vec![
            retry,
            durable_event(
                "session.step.started",
                json!({ "sessionID": ROOT, "assistantMessageID": "msg_2", "agent": "build", "model": { "providerID": "p", "id": "m" }, "started": 1 }),
            ),
        ]),
        &ctx(false),
    );
    assert_eq!(
        cleared.updates[1],
        json!({ "sessionUpdate": "session_info_update", "_meta": { "opencode/retry": null } })
    );
    assert_eq!(translate::response(&cleared.state, ROOT, Terminal::Succeeded)["_meta"], json!({}));
}

fn compaction_started(session: &str) -> Value {
    durable_event(
        "session.compaction.started",
        json!({ "sessionID": session, "reason": "manual", "inputID": "msg_compact" }),
    )
}

fn compaction_delta(text: &str, session: &str) -> Value {
    crate::wire::ephemeral_event("session.compaction.delta", json!({ "sessionID": session, "text": text }))
}

fn compaction_ended(text: &str, session: &str) -> Value {
    durable_event("session.compaction.ended", json!({ "sessionID": session, "reason": "manual", "text": text }))
}

fn compaction_failed(error: Value, reason: &str) -> Value {
    durable_event("session.compaction.failed", json!({ "sessionID": ROOT, "reason": reason, "error": error }))
}

fn marker(value: Value) -> Value {
    let mut marker = json!({ "messageId": "msg_compact", "reason": "manual" });
    if let (Some(marker), Value::Object(value)) = (marker.as_object_mut(), value) {
        marker.extend(value);
    }
    json!({ "sessionUpdate": "session_info_update", "_meta": { "opencode/compaction": marker } })
}

fn provider_error() -> Value {
    json!({ "type": "provider.error", "message": "summary request failed" })
}

#[test]
fn tool_location_and_compaction_rows() {
    let edit = |id: &str, name: &str, input: Value, path: &str| {
        (
            live(vec![
                tool_started(ROOT, id, name),
                tool_called(ROOT, id, input),
                tool_succeeded(ROOT, id, json!({}), "done"),
            ]),
            json!({ "updates": [{}, { "locations": [{ "path": path }] }, { "locations": [{ "path": path }] }] }),
        )
    };
    let (edit_events, edit_expected) = edit(
        "call_edit",
        "edit",
        json!({ "path": "/workspace/a.ts", "oldString": "a", "newString": "b" }),
        "/workspace/a.ts",
    );
    let (write_events, write_expected) =
        edit("call_write", "write", json!({ "path": "/workspace/b.ts", "content": "b" }), "/workspace/b.ts");
    let (patch_events, patch_expected) = edit(
        "call_patch",
        "patch",
        json!({ "patchText": "*** Begin Patch\n*** Update File: /workspace/c.ts\n@@\n-one\n+two\n*** End Patch" }),
        "/workspace/c.ts",
    );
    let child = |compaction: Value| {
        let mut meta = child_meta("ses_child", ROOT, 1, "Explore");
        meta["opencode/compaction"] = compaction;
        json!({ "_meta": meta })
    };
    // (name, compaction, child updates, events, expected)
    let rows: Vec<(&str, bool, bool, Vec<Value>, Value)> = vec![
        ("locates the file of an edit tool", false, false, edit_events, edit_expected),
        ("locates the file of a write tool", false, false, write_events, write_expected),
        ("locates the files of a patch tool", false, false, patch_events, patch_expected),
        (
            "cancels the compaction a cancelled turn left open",
            true,
            false,
            live(vec![compaction_started(ROOT)]),
            json!({ "abandoned": [{ "sessionUpdate": "compaction_update", "compactionId": "msg_compact", "status": "cancelled" }] }),
        ),
        (
            "clears the summary of a compaction that completes without a readable one",
            true,
            false,
            live(vec![compaction_started(ROOT), compaction_ended("", ROOT)]),
            json!({ "updates": [{ "status": "in_progress" }, { "status": "completed", "summary": null }] }),
        ),
        (
            "fails a compaction with its error and clears the partial summary",
            true,
            false,
            live(vec![
                compaction_started(ROOT),
                compaction_delta("partial", ROOT),
                compaction_failed(provider_error(), "manual"),
            ]),
            json!({ "updates": [
                { "status": "in_progress" },
                { "sessionUpdate": "compaction_summary_chunk" },
                { "status": "failed", "summary": null, "error": "summary request failed" },
            ] }),
        ),
        (
            "keeps core's own compaction failure messages",
            true,
            false,
            live(vec![
                compaction_started(ROOT),
                compaction_failed(json!({ "type": "compaction.failed", "message": "Output limit" }), "manual"),
            ]),
            json!({ "updates": [{ "status": "in_progress" }, { "status": "failed", "error": "Output limit" }] }),
        ),
        (
            "reports a compaction defect as a generic failure",
            true,
            false,
            live(vec![
                compaction_started(ROOT),
                compaction_failed(
                    json!({ "type": "compaction.failed", "message": "Error: locked\n    at run (compaction.ts:1:1)" }),
                    "manual",
                ),
            ]),
            json!({ "updates": [{ "status": "in_progress" }, { "status": "failed", "error": "Compaction failed" }] }),
        ),
        (
            "reports an interrupted compaction as cancelled",
            true,
            false,
            live(vec![
                compaction_started(ROOT),
                compaction_failed(json!({ "type": "compaction.interrupted", "message": "interrupted" }), "manual"),
            ]),
            json!({ "updates": [{ "status": "in_progress" }, { "status": "cancelled", "summary": null }] }),
        ),
        (
            "reports an aborted compaction as cancelled",
            true,
            false,
            live(vec![
                compaction_started(ROOT),
                compaction_failed(json!({ "type": "aborted", "message": "Compaction cancelled" }), "manual"),
            ]),
            json!({ "updates": [{ "status": "in_progress" }, { "status": "cancelled", "summary": null }] }),
        ),
        (
            "opens a compaction that fails before it starts before settling it",
            true,
            false,
            live(vec![compaction_failed(
                json!({ "type": "compaction.unavailable", "message": "Nothing to compact yet" }),
                "auto",
            )]),
            json!({ "updates": [
                { "compactionId": "msg_2", "status": "in_progress" },
                { "compactionId": "msg_2", "status": "failed", "error": "Nothing to compact yet" },
            ] }),
        ),
        (
            "drops summary chunks outside an open compaction",
            true,
            false,
            live(vec![
                compaction_delta("early", ROOT),
                compaction_started(ROOT),
                compaction_ended("Summary", ROOT),
                compaction_delta("late", ROOT),
            ]),
            json!({ "updates": [{ "status": "in_progress" }, { "status": "completed" }] }),
        ),
        (
            "drops a compaction end without a start",
            true,
            false,
            live(vec![compaction_ended("Summary", ROOT)]),
            json!({ "updates": [] }),
        ),
        (
            "marks a failed compaction with the full error",
            false,
            false,
            live(vec![compaction_started(ROOT), compaction_failed(provider_error(), "manual")]),
            json!({ "updates": [
                marker(json!({ "status": "started" })),
                marker(json!({ "status": "failed", "error": provider_error() })),
            ] }),
        ),
        (
            "marks a compaction that fails before it starts without opening it",
            false,
            false,
            live(vec![compaction_failed(provider_error(), "auto")]),
            json!({ "updates": [{ "_meta": { "opencode/compaction": {
                "status": "failed", "messageId": "msg_2", "reason": "auto", "error": provider_error(),
            } } }] }),
        ),
        (
            "keeps a child's compaction projected onto the parent as a marker",
            true,
            false,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                compaction_started("ses_child"),
                compaction_ended("Summary", "ses_child"),
            ]),
            json!({ "updates": [child(json!({ "status": "started" })), child(json!({ "status": "completed" }))] }),
        ),
        (
            "sends a child's compaction as standard updates through the extension",
            true,
            true,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                compaction_started("ses_child"),
                compaction_ended("Summary", "ses_child"),
            ]),
            json!({
                "updates": [],
                "children": [
                    { "status": "created" },
                    { "type": "update", "update": { "sessionUpdate": "compaction_update", "status": "in_progress" } },
                    { "type": "update", "update": { "sessionUpdate": "compaction_update", "status": "completed" } },
                ],
            }),
        ),
    ];
    for (name, compaction, child_updates, events, expected) in rows {
        let mut context = ctx(child_updates);
        context.compaction = compaction;
        let actual = translated(&events, &context);
        assert!(crate::wire::matches(&actual, &expected), "{name}\n  actual:   {actual}\n  expected: {expected}");
    }
}

fn compaction_message(status: &str, extra: Value) -> Value {
    let mut message = json!({ "id": "msg_compaction", "type": "compaction", "reason": "auto", "time": { "created": 1 }, "status": status });
    if let (Some(message), Value::Object(extra)) = (message.as_object_mut(), extra) {
        message.extend(extra);
    }
    message
}

#[test]
fn replay_rows() {
    // (name, compaction, messages, expected updates)
    let rows: Vec<(&str, bool, Vec<Value>, Value)> = vec![
        (
            "replays a completed compaction as one terminal update",
            true,
            vec![compaction_message("completed", json!({ "summary": "Summary" }))],
            json!([{ "compactionId": "msg_compaction", "status": "completed", "summary": [{ "type": "text", "text": "Summary" }] }]),
        ),
        (
            "replays a compaction without a summary as cleared",
            true,
            vec![compaction_message("completed", json!({ "summary": "" }))],
            json!([{ "status": "completed", "summary": null }]),
        ),
        (
            "replays a failed compaction with its error",
            true,
            vec![compaction_message("failed", json!({ "error": provider_error() }))],
            json!([{ "status": "failed", "summary": null, "error": "summary request failed" }]),
        ),
        (
            "replays a cancelled compaction as cancelled",
            true,
            vec![compaction_message(
                "failed",
                json!({ "error": { "type": "aborted", "message": "Compaction cancelled" } }),
            )],
            json!([{ "status": "cancelled", "summary": null }]),
        ),
        (
            "skips a running compaction on replay",
            true,
            vec![compaction_message("running", json!({ "summary": "" }))],
            json!([]),
        ),
        (
            "replays a compaction as a marker when the client lacks the capability",
            false,
            vec![compaction_message("completed", json!({ "summary": "Summary" }))],
            json!([{
                "sessionUpdate": "session_info_update",
                "_meta": { "opencode/compaction": { "status": "completed", "messageId": "msg_compaction", "reason": "auto" } },
            }]),
        ),
        (
            "replays reasoning with the same message IDs as live reasoning ordinals",
            false,
            vec![crate::wire::assistant_message(
                "msg_a",
                json!([
                    { "type": "reasoning", "text": "think" },
                    { "type": "text", "text": "answer" },
                    { "type": "reasoning", "text": "more" },
                ]),
            )],
            json!([
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:0" },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a" },
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:1" },
            ]),
        ),
        (
            "replays separate text parts with the same message IDs as live text ordinals",
            false,
            vec![crate::wire::assistant_message(
                "msg_a",
                json!([
                    { "type": "text", "text": "Checking the file." },
                    { "type": "reasoning", "text": "think" },
                    { "type": "text", "text": "Found it." },
                ]),
            )],
            json!([
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a" },
                { "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:0" },
                { "sessionUpdate": "agent_message_chunk", "messageId": "msg_a:text:1" },
            ]),
        ),
    ];
    for (name, compaction, messages, expected) in rows {
        let capabilities = opencode_acp::capabilities::Capabilities {
            child_session_updates: false,
            form_elicitation: false,
            compaction,
        };
        let actual = json!(
            messages
                .iter()
                .flat_map(|message| opencode_acp::replay::updates(message, "/workspace", &capabilities))
                .map(|(update, _)| json!(update))
                .collect::<Vec<_>>()
        );
        assert!(crate::wire::matches(&actual, &expected), "{name}\n  actual:   {actual}\n  expected: {expected}");
    }
}
