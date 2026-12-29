use opencode_acp::translate::{self, Event, Output, StartKind, Terminal, TurnContext, TurnStart, TurnState};
use serde_json::{Value, json};

use crate::wire::{
    assert_matches, background_shell, child_created, delivered, durable_event, failed, interrupted, reasoning_delta,
    shell_notice, step_ended, succeeded, text_delta, tool_called, tool_failed, tool_progress, tool_started,
    tool_succeeded, usage,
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
            "excludes child session steps from the turn usage",
            false,
            live(vec![
                child_created("ses_child", ROOT, "Explore"),
                step_ended("ses_child", "msg_child", "stop", usage(500, 50, 0, 0, 0)),
                succeeded("ses_child"),
                step_ended(ROOT, "msg_root", "stop", usage(20, 7, 0, 0, 0)),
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

#[test]
fn buffers_thoughts_that_arrive_after_their_text_until_the_step_ends() {
    let ctx = ctx(false);
    // Reasoning streams while the model thinks, but once a message's text is underway no thought lands
    // between its chunks; the held reasoning flushes as one chunk when the step moves on.
    let events = live(vec![
        reasoning_delta(ROOT, "msg_a", "before ", 0),
        text_delta(ROOT, "msg_a", "Hello", 0),
        reasoning_delta(ROOT, "msg_a", "mid ", 0),
        text_delta(ROOT, "msg_a", " world", 0),
        reasoning_delta(ROOT, "msg_a", "after", 0),
        step_ended(ROOT, "msg_a", "stop", usage(1, 1, 0, 0, 0)),
        succeeded(ROOT),
    ]);
    let result = run(&events, &ctx);
    let chunks: Vec<(String, Value)> = result
        .updates
        .iter()
        .filter_map(|update| {
            let kind = update["sessionUpdate"].as_str()?;
            (kind == "agent_thought_chunk" || kind == "agent_message_chunk")
                .then(|| (kind.to_owned(), update["content"]["text"].clone()))
        })
        .collect();
    assert_eq!(
        chunks,
        vec![
            ("agent_thought_chunk".to_owned(), json!("before ")),
            ("agent_message_chunk".to_owned(), json!("Hello")),
            ("agent_message_chunk".to_owned(), json!(" world")),
            ("agent_thought_chunk".to_owned(), json!("mid after")),
        ]
    );
    assert!(matches!(result.terminal, Some(Terminal::Succeeded)));
}

#[test]
fn abandon_flushes_thoughts_held_behind_text() {
    let ctx = ctx(false);
    let events = live(vec![text_delta(ROOT, "msg_a", "Hello", 0), reasoning_delta(ROOT, "msg_a", "held", 1)]);
    let mut result = run(&events, &ctx);
    let abandoned = updates(&translate::abandon(&mut result.state, &ctx).outputs);
    assert_eq!(
        abandoned,
        json!([{ "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:1", "content": { "type": "text", "text": "held" } }]),
    );
}

#[test]
fn a_reasoning_end_before_the_text_tail_holds_the_thought_until_the_text_ends() {
    let ctx = ctx(false);
    // OpenAI Chat finishes reasoning before the text's last batched delta, so reasoning.ended arrives while the
    // text part is still open; the held thought must not land between the text's chunks.
    let events = live(vec![
        text_delta(ROOT, "msg_a", "Hello", 0),
        reasoning_delta(ROOT, "msg_a", "mid", 0),
        durable_event(
            "session.reasoning.ended",
            json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "mid" }),
        ),
        text_delta(ROOT, "msg_a", " world", 0),
        durable_event(
            "session.text.ended",
            json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "Hello world" }),
        ),
        step_ended(ROOT, "msg_a", "stop", usage(1, 1, 0, 0, 0)),
        succeeded(ROOT),
    ]);
    let result = run(&events, &ctx);
    let chunks: Vec<(String, Value)> = result
        .updates
        .iter()
        .filter_map(|update| {
            let kind = update["sessionUpdate"].as_str()?;
            (kind == "agent_thought_chunk" || kind == "agent_message_chunk")
                .then(|| (kind.to_owned(), update["content"]["text"].clone()))
        })
        .collect();
    assert_eq!(
        chunks,
        vec![
            ("agent_message_chunk".to_owned(), json!("Hello")),
            ("agent_message_chunk".to_owned(), json!(" world")),
            ("agent_thought_chunk".to_owned(), json!("mid")),
        ]
    );
}

#[test]
fn a_reasoning_end_remainder_waits_behind_the_open_text() {
    let ctx = ctx(false);
    // The reasoning.ended snapshot adds a remainder no delta carried, and the text.ended snapshot adds the text's
    // tail: the tail goes out first, then the whole held thought, so neither snapshot duplicates a delta.
    let events = live(vec![
        text_delta(ROOT, "msg_a", "Hello", 0),
        reasoning_delta(ROOT, "msg_a", "mid", 0),
        durable_event(
            "session.reasoning.ended",
            json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "mid and more" }),
        ),
        durable_event(
            "session.text.ended",
            json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "Hello world" }),
        ),
        step_ended(ROOT, "msg_a", "stop", usage(1, 1, 0, 0, 0)),
        succeeded(ROOT),
    ]);
    let result = run(&events, &ctx);
    let chunks: Vec<(String, Value)> = result
        .updates
        .iter()
        .filter_map(|update| {
            let kind = update["sessionUpdate"].as_str()?;
            (kind == "agent_thought_chunk" || kind == "agent_message_chunk")
                .then(|| (kind.to_owned(), update["content"]["text"].clone()))
        })
        .collect();
    assert_eq!(
        chunks,
        vec![
            ("agent_message_chunk".to_owned(), json!("Hello")),
            ("agent_message_chunk".to_owned(), json!(" world")),
            ("agent_thought_chunk".to_owned(), json!("mid and more")),
        ]
    );
}

#[test]
fn a_terminal_without_a_text_end_releases_the_held_thought() {
    let ctx = ctx(false);
    // An interrupt can end the turn while the text part is still open, with no text.ended or step.ended after it:
    // the terminal itself must release the held thought, or it strands in the state the background inherits.
    let events =
        live(vec![text_delta(ROOT, "msg_a", "Hello", 0), reasoning_delta(ROOT, "msg_a", "held", 1), interrupted(ROOT)]);
    let result = run(&events, &ctx);
    let chunks: Vec<(String, Value)> = result
        .updates
        .iter()
        .filter_map(|update| {
            let kind = update["sessionUpdate"].as_str()?;
            (kind == "agent_thought_chunk" || kind == "agent_message_chunk")
                .then(|| (kind.to_owned(), update["content"]["text"].clone()))
        })
        .collect();
    assert_eq!(
        chunks,
        vec![("agent_message_chunk".to_owned(), json!("Hello")), ("agent_thought_chunk".to_owned(), json!("held")),]
    );
    assert!(matches!(result.terminal, Some(Terminal::Interrupted)));
    assert!(result.state.open_text.is_empty());
    assert!(result.state.thoughts.is_empty());
}

#[test]
fn abandon_clears_the_open_text_so_a_late_reasoning_end_streams_live() {
    let ctx = ctx(false);
    // Cut short mid-text with nothing held: the open part must not survive into the state the background inherits,
    // or a late reasoning end would hold forever behind a text that never ends.
    let events = live(vec![text_delta(ROOT, "msg_a", "Hello", 0)]);
    let mut result = run(&events, &ctx);
    let _ = translate::abandon(&mut result.state, &ctx);
    assert!(result.state.open_text.is_empty());
    let mut late = durable_event(
        "session.reasoning.ended",
        json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "late" }),
    );
    late["id"] = json!("evt_late");
    let late: Event = serde_json::from_value(late).unwrap();
    let folded = translate::fold(&mut result.state, &late, &ctx);
    assert_eq!(
        updates(&folded.outputs),
        json!([{ "sessionUpdate": "agent_thought_chunk", "messageId": "msg_a:reasoning:0", "content": { "type": "text", "text": "late" } }]),
    );
}

#[test]
fn a_held_thought_flushes_before_a_tool_call_that_follows_it() {
    let ctx = ctx(false);
    // A reasoning delta held behind the open text part must not wait for the text's end when a tool call arrives:
    // the thought precedes the card, in arrival order, instead of landing after it.
    let events = live(vec![
        text_delta(ROOT, "msg_a", "Hello", 0),
        reasoning_delta(ROOT, "msg_a", "mid", 0),
        tool_started(ROOT, "call_1", "read"),
        tool_called(ROOT, "call_1", json!({ "path": "/workspace/src/index.ts" })),
        text_delta(ROOT, "msg_a", " world", 0),
        durable_event(
            "session.text.ended",
            json!({ "sessionID": ROOT, "assistantMessageID": "msg_a", "ordinal": 0, "text": "Hello world" }),
        ),
        step_ended(ROOT, "msg_a", "stop", usage(1, 1, 0, 0, 0)),
        succeeded(ROOT),
    ]);
    let result = run(&events, &ctx);
    let kinds: Vec<&str> = result.updates.iter().filter_map(|update| update["sessionUpdate"].as_str()).collect();
    let thought = kinds.iter().position(|kind| *kind == "agent_thought_chunk").expect("a thought chunk");
    let card = kinds.iter().position(|kind| *kind == "tool_call").expect("a tool card");
    assert!(thought < card, "the thought must precede the tool card: {kinds:?}");
}
