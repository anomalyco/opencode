use opencode_acp::translate::{self, Event, Output, StartKind, Terminal, TurnContext, TurnStart, TurnState};
use serde_json::{Value, json};

use crate::wire::{
    assert_matches, background_shell, child_created, delivered, durable_event, failed, file_diff, interrupted,
    shell_notice, step_ended, subagent_report, succeeded, text_delta, tool_called, tool_failed, tool_progress,
    tool_started, tool_succeeded, usage,
};

const ROOT: &str = "ses_root";

fn ctx(child_updates: bool) -> TurnContext {
    TurnContext {
        session_id: ROOT.to_owned(),
        cwd: "/workspace".to_owned(),
        start: Some(TurnStart { kind: StartKind::Input, id: "msg_input".to_owned() }),
        child_updates,
        subagents: false,
        compaction: false,
        terminal_output: false,
    }
}

fn live(events: Vec<Value>) -> Vec<Value> {
    let mut all = vec![delivered(ROOT, "msg_input")];
    all.extend(events);
    all
}

/// A command turn: no inbox id of its own, so any delivery may start its fold.
fn command_ctx() -> TurnContext {
    TurnContext {
        session_id: ROOT.to_owned(),
        cwd: "/workspace".to_owned(),
        start: None,
        child_updates: false,
        subagents: false,
        compaction: false,
        terminal_output: false,
    }
}

struct Run {
    state: TurnState,
    updates: Vec<Value>,
    children: Vec<Value>,
    subagents: Vec<Value>,
    to_child: Vec<Value>,
    terminal: Option<Terminal>,
}

fn run(events: &[Value], ctx: &TurnContext) -> Run {
    let mut result = Run {
        state: TurnState::default(),
        updates: Vec::new(),
        children: Vec::new(),
        subagents: Vec::new(),
        to_child: Vec::new(),
        terminal: None,
    };
    for (index, event) in events.iter().enumerate() {
        let mut event = event.clone();
        event["id"] = json!(format!("evt_{}", index + 1));
        let event: Event = serde_json::from_value(event).unwrap();
        let folded = translate::fold(&mut result.state, &event, ctx);
        for output in folded.outputs {
            match output {
                Output::SessionUpdate { update, .. } => result.updates.push(json!(update)),
                Output::SubagentUpdate { session, update } => {
                    result.subagents.push(json!({ "sessionId": session, "update": update }));
                }
                Output::ChildUpdate { update, .. } => result.children.push(json!(update)),
                Output::SessionUpdateTo { session, update, diff } => {
                    result.to_child.push(json!({ "session": session, "update": update, "diff": diff.is_some() }));
                }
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
    ];
    for (name, compaction, messages, expected) in rows {
        let capabilities = opencode_acp::capabilities::Capabilities {
            child_session_updates: false,
            subagents: false,
            form_elicitation: false,
            compaction,
            terminal_output: false,
        };
        let mut holds = std::collections::HashMap::new();
        let actual = json!(
            messages
                .iter()
                .flat_map(|message| opencode_acp::replay::updates(message, "/workspace", &capabilities, &mut holds))
                .map(|(update, _)| json!(update))
                .collect::<Vec<_>>()
        );
        assert!(crate::wire::matches(&actual, &expected), "{name}\n  actual:   {actual}\n  expected: {expected}");
    }
}

// A backgrounded shell replays as an in-progress card, and its notice further down the history completes it -
// succeeded or not - instead of leaving the card spinning forever.
#[test]
fn completes_a_backgrounded_shell_card_from_its_replayed_notice() {
    let capabilities = opencode_acp::capabilities::Capabilities {
        child_session_updates: false,
        subagents: false,
        form_elicitation: false,
        compaction: false,
        terminal_output: false,
    };
    let tool = json!({
        "type": "tool", "id": "call_sh_bg", "name": "shell",
        "state": {
            "status": "running", "input": { "command": "build", "background": true },
            "metadata": { "shellID": "sh_bg", "status": "running" },
        },
    });
    let notice = json!({
        "id": "msg_notice", "type": "user",
        "text": "<background-result kind=\"shell\" id=\"sh_bg\" state=\"completed\" command=\"build\">\noutput\n</background-result>",
    });
    let failed = json!({
        "id": "msg_notice", "type": "user",
        "text": "<background-result kind=\"shell\" id=\"sh_bg\" state=\"error\" command=\"build\">\nboom\n</background-result>",
    });
    let run = |messages: &[Value]| -> Value {
        let mut holds = std::collections::HashMap::new();
        json!(
            messages
                .iter()
                .flat_map(|message| opencode_acp::replay::updates(message, "/workspace", &capabilities, &mut holds))
                .map(|(update, _)| json!(update))
                .collect::<Vec<_>>()
        )
    };
    assert_matches(
        &run(&[crate::wire::assistant_message("msg_a", json!([tool.clone()])), notice]),
        &json!([
            { "sessionUpdate": "tool_call", "toolCallId": "call_sh_bg", "status": "pending" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_sh_bg", "status": "in_progress" },
            { "sessionUpdate": "user_message_chunk", "messageId": "msg_notice" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_sh_bg", "status": "completed" },
        ]),
    );
    assert_matches(
        &run(&[crate::wire::assistant_message("msg_a", json!([tool.clone()])), failed]),
        &json!([
            { "sessionUpdate": "tool_call", "toolCallId": "call_sh_bg", "status": "pending" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_sh_bg", "status": "in_progress" },
            { "sessionUpdate": "user_message_chunk", "messageId": "msg_notice" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_sh_bg", "status": "failed" },
        ]),
    );
    // A notice the producer stored with metadata - the shape the core always sends - settles the
    // card carrying that metadata, the same card the live settle attaches it to.
    let rich = json!({
        "id": "msg_notice", "type": "user",
        "text": "<background-result kind=\"shell\" id=\"sh_bg\" state=\"completed\" command=\"build\">\noutput\n</background-result>",
        "metadata": { "source": "shell", "shellID": "sh_bg", "state": "completed", "exit": 0 },
    });
    assert_matches(
        &run(&[crate::wire::assistant_message("msg_a", json!([tool])), rich]),
        &json!([
            { "sessionUpdate": "tool_call", "toolCallId": "call_sh_bg", "status": "pending" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_sh_bg", "status": "in_progress" },
            { "sessionUpdate": "user_message_chunk", "messageId": "msg_notice" },
            { "sessionUpdate": "tool_call_update", "toolCallId": "call_sh_bg", "status": "completed",
              "rawOutput": { "metadata": { "source": "shell", "shellID": "sh_bg", "state": "completed", "exit": 0 } } },
        ]),
    );
}

// A terminal-capable client gets the `_meta` terminal protocol on shell calls: the pending call
// creates the terminal, a backgrounded one streams its handoff text while the card spins, its
// notice finishes it, and a foreground result - succeeded or failed - carries its output and exit
// code.
#[test]
fn streams_shell_calls_through_the_terminal_meta() {
    let mut terminals = ctx(false);
    terminals.terminal_output = true;
    let events = live(
        [
            background_shell(ROOT, "sh_bg"),
            vec![
                shell_notice(ROOT, "msg_notice", "sh_bg", true),
                delivered(ROOT, "msg_notice"),
                tool_started(ROOT, "call_fg", "shell"),
                tool_called(ROOT, "call_fg", json!({ "command": "echo hi" })),
                tool_succeeded(ROOT, "call_fg", json!({ "exit": 0 }), "hi"),
                tool_started(ROOT, "call_bad", "shell"),
                tool_called(ROOT, "call_bad", json!({ "command": "exit 2" })),
                tool_failed(
                    ROOT,
                    "call_bad",
                    json!({
                        "error": { "type": "tool.error", "message": "boom" },
                        "metadata": { "exit": 2 },
                        "content": [{ "type": "text", "text": "boom" }],
                    }),
                ),
                // A non-shell tool never gets terminal meta, capability or not.
                tool_started(ROOT, "call_read", "read"),
                tool_called(ROOT, "call_read", json!({ "path": "/workspace/src/index.ts" })),
                tool_succeeded(ROOT, "call_read", json!({}), "contents"),
            ],
        ]
        .concat(),
    );
    let result = run(&events, &terminals);
    let metas: Vec<Value> = result
        .updates
        .iter()
        .filter(|update| {
            matches!(update.get("sessionUpdate").and_then(Value::as_str), Some("tool_call") | Some("tool_call_update"))
        })
        .map(|update| update.get("_meta").cloned().unwrap_or(Value::Null))
        .collect();
    assert_matches(
        &json!(metas),
        &json!([
            { "terminal_info": { "terminal_id": "call_sh_bg" } },
            null,
            { "terminal_output": { "terminal_id": "call_sh_bg", "data": "backgrounded" } },
            { "terminal_exit": { "terminal_id": "call_sh_bg" } },
            { "terminal_info": { "terminal_id": "call_fg" } },
            null,
            { "terminal_output": { "terminal_id": "call_fg", "data": "hi" },
              "terminal_exit": { "terminal_id": "call_fg", "exit_code": 0 } },
            { "terminal_info": { "terminal_id": "call_bad" } },
            null,
            { "terminal_output": { "terminal_id": "call_bad", "data": "boom" },
              "terminal_exit": { "terminal_id": "call_bad", "exit_code": 2 } },
            null,
            null,
            null,
        ]),
    );
    // The card link rides the content, which replaces wholesale on every update: each shell
    // update re-carries the terminal item, and a non-shell call never grows one.
    let content_of = |id: &str, status: &str| {
        result
            .updates
            .iter()
            .rev()
            .find(|update| {
                update.get("toolCallId").and_then(Value::as_str) == Some(id)
                    && update.get("status").and_then(Value::as_str) == Some(status)
            })
            .map(|update| update["content"].clone())
    };
    assert_eq!(
        content_of("call_sh_bg", "pending").unwrap(),
        json!([{ "type": "terminal", "terminalId": "call_sh_bg" }]),
    );
    // The handoff update materializes the item on an update that had no content.
    assert_eq!(
        content_of("call_sh_bg", "in_progress").unwrap(),
        json!([{ "type": "terminal", "terminalId": "call_sh_bg" }]),
    );
    // Two helpers run on one completed update: exactly one item, then the text parts.
    assert_eq!(
        content_of("call_fg", "completed").unwrap(),
        json!([
            { "type": "terminal", "terminalId": "call_fg" },
            { "type": "content", "content": { "type": "text", "text": "hi" } },
        ]),
    );
    assert_eq!(content_of("call_bad", "failed").unwrap()[0], json!({ "type": "terminal", "terminalId": "call_bad" }),);
    let read = content_of("call_read", "completed").unwrap();
    assert!(!read.as_array().is_some_and(|items| items.iter().any(|item| item["type"] == "terminal")));
}

// A cancelled turn abandons its open shell call: the terminal finishes without an exit code, since
// the command never reported one and no notice can arrive for it anymore, and the card must stop
// spinning rather than wait forever.
#[test]
fn finishes_an_abandoned_shell_terminal_without_an_exit() {
    let mut terminals = ctx(false);
    terminals.terminal_output = true;
    let events = live(vec![
        tool_started(ROOT, "call_open", "shell"),
        tool_called(ROOT, "call_open", json!({ "command": "sleep 60" })),
    ]);
    let result = translated(&events, &terminals);
    let abandoned = &result["abandoned"][0];
    assert_matches(
        abandoned,
        &json!({
            "toolCallId": "call_open", "status": "failed",
            "_meta": { "terminal_exit": { "terminal_id": "call_open" } },
        }),
    );
    // The subset matcher above cannot enforce absence: an exit code the command never reported, or
    // streamed output, would stay green. Pin both.
    assert!(abandoned["_meta"]["terminal_exit"].get("exit_code").is_none());
    assert!(abandoned["_meta"].get("terminal_output").is_none());
}

// The replayed history of a terminal-capable client carries the same meta: the replayed call
// creates the terminal, its stored output streams whatever the stored end state - completed or
// error - and the replayed notice finishes a backgrounded one with the exit code the notice's
// metadata names.
#[test]
fn replays_shell_calls_through_the_terminal_meta() {
    let capabilities = opencode_acp::capabilities::Capabilities {
        child_session_updates: false,
        subagents: false,
        form_elicitation: false,
        compaction: false,
        terminal_output: true,
    };
    let tool = json!({
        "type": "tool", "id": "call_sh_bg", "name": "shell",
        "state": {
            "status": "running", "input": { "command": "build", "background": true },
            "metadata": { "shellID": "sh_bg", "status": "running" },
            "content": [{ "type": "text", "text": "backgrounded" }],
        },
    });
    let completed = json!({
        "type": "tool", "id": "call_done", "name": "shell",
        "state": {
            "status": "completed", "input": { "command": "echo hi" },
            "metadata": { "exit": 0 },
            "content": [{ "type": "text", "text": "hi" }],
        },
    });
    let errored = json!({
        "type": "tool", "id": "call_bad", "name": "shell",
        "state": {
            "status": "error", "input": { "command": "exit 2" },
            "metadata": { "exit": 2 },
            "content": [{ "type": "text", "text": "boom" }],
            "error": { "type": "tool.error", "message": "boom" },
        },
    });
    let notice = json!({
        "id": "msg_notice", "type": "user",
        "text": "<background-result kind=\"shell\" id=\"sh_bg\" state=\"completed\" command=\"build\">\noutput\n</background-result>",
        "metadata": { "source": "shell", "shellID": "sh_bg", "state": "completed", "exit": 0 },
    });
    let mut holds = std::collections::HashMap::new();
    let updates: Vec<Value> = [crate::wire::assistant_message("msg_a", json!([tool, completed, errored])), notice]
        .iter()
        .flat_map(|message| opencode_acp::replay::updates(message, "/workspace", &capabilities, &mut holds))
        .map(|(update, _)| json!(update))
        .collect();
    let metas: Vec<Value> = updates
        .iter()
        .filter(|update| {
            matches!(update.get("sessionUpdate").and_then(Value::as_str), Some("tool_call") | Some("tool_call_update"))
        })
        .map(|update| update.get("_meta").cloned().unwrap_or(Value::Null))
        .collect();
    assert_matches(
        &json!(metas),
        &json!([
            { "terminal_info": { "terminal_id": "call_sh_bg" } },
            { "terminal_output": { "terminal_id": "call_sh_bg", "data": "backgrounded" } },
            { "terminal_info": { "terminal_id": "call_done" } },
            { "terminal_output": { "terminal_id": "call_done", "data": "hi" },
              "terminal_exit": { "terminal_id": "call_done", "exit_code": 0 } },
            { "terminal_info": { "terminal_id": "call_bad" } },
            { "terminal_output": { "terminal_id": "call_bad", "data": "boom" },
              "terminal_exit": { "terminal_id": "call_bad", "exit_code": 2 } },
            { "terminal_exit": { "terminal_id": "call_sh_bg", "exit_code": 0 } },
        ]),
    );
    // The same link rides the replayed content: each replayed shell update re-carries the item.
    let content_of = |id: &str, status: &str| {
        updates
            .iter()
            .rev()
            .find(|update| {
                update.get("toolCallId").and_then(Value::as_str) == Some(id)
                    && update.get("status").and_then(Value::as_str) == Some(status)
            })
            .map(|update| update["content"].clone())
    };
    assert_eq!(
        content_of("call_sh_bg", "pending").unwrap(),
        json!([{ "type": "terminal", "terminalId": "call_sh_bg" }]),
    );
    // The handoff update materializes the item on an update that had no content.
    assert_eq!(
        content_of("call_sh_bg", "in_progress").unwrap(),
        json!([{ "type": "terminal", "terminalId": "call_sh_bg" }]),
    );
    assert_eq!(
        content_of("call_sh_bg", "completed").unwrap(),
        json!([{ "type": "terminal", "terminalId": "call_sh_bg" }]),
    );
    // Two helpers run on one completed update: exactly one item, then the text parts.
    assert_eq!(
        content_of("call_done", "completed").unwrap(),
        json!([
            { "type": "terminal", "terminalId": "call_done" },
            { "type": "content", "content": { "type": "text", "text": "hi" } },
        ]),
    );
    assert_eq!(content_of("call_bad", "failed").unwrap()[0], json!({ "type": "terminal", "terminalId": "call_bad" }),);
}

// #67598: the standard `subagents` capability maps each child lifecycle status onto a `subagent_update` for its
// immediate parent, with the terminal statuses carrying the RFD's idle stop reasons.
#[test]
fn reports_child_lifecycle_as_standard_subagent_updates() {
    let mut standard = ctx(false);
    standard.subagents = true;

    let announce = run(
        &live(vec![
            child_created("ses_child", ROOT, "Explore"),
            durable_event("session.execution.started", json!({ "sessionID": "ses_child" })),
        ]),
        &standard,
    );
    assert_matches(
        &json!(announce.subagents),
        &json!([
            { "sessionId": ROOT, "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore", "state": { "state": "running" } } },
            { "sessionId": ROOT, "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore", "state": { "state": "running" } } },
        ]),
    );

    let interrupted_run =
        run(&live(vec![child_created("ses_child", ROOT, "Explore"), interrupted("ses_child")]), &standard);
    assert_matches(
        &json!(interrupted_run.subagents),
        &json!([
            { "sessionId": ROOT, "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore", "state": { "state": "running" } } },
            { "sessionId": ROOT, "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore", "state": { "state": "idle", "stopReason": "cancelled" } } },
        ]),
    );

    let failed_run = run(
        &live(vec![
            child_created("ses_child", ROOT, "Explore"),
            failed("ses_child", json!({ "type": "tool.error", "message": "boom" })),
        ]),
        &standard,
    );
    assert_matches(
        &json!(failed_run.subagents),
        &json!([
            { "sessionId": ROOT, "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore", "state": { "state": "running" } } },
            { "sessionId": ROOT, "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_child", "title": "Explore", "state": { "state": "idle", "stopReason": "error", "error": { "type": "tool.error", "message": "boom" } } } },
        ]),
    );

    // A child without a title announces without one, and a grandchild announces on its intermediate parent.
    let nested = run(
        &live(vec![child_created("ses_child", ROOT, ""), child_created("ses_grandchild", "ses_child", "Deeper")]),
        &standard,
    );
    assert!(nested.subagents[0]["update"].get("title").is_none());
    assert_matches(
        &json!(nested.subagents[1]),
        &json!({ "sessionId": "ses_child", "update": { "sessionUpdate": "subagent_update", "sessionId": "ses_grandchild", "title": "Deeper", "state": { "state": "running" } } }),
    );

    // Without either capability nothing is reported; with both, a client receives both forms of the same status.
    let plain = run(&live(vec![child_created("ses_child", ROOT, "Explore")]), &ctx(false));
    assert!(plain.subagents.is_empty());
    assert!(plain.children.is_empty());
    let mut both = ctx(true);
    both.subagents = true;
    let both_run = run(&live(vec![child_created("ses_child", ROOT, "Explore")]), &both);
    assert_eq!(both_run.subagents.len(), 1);
    assert_matches(
        &json!(both_run.children),
        &json!([{ "childSessionId": "ses_child", "depth": 1, "type": "status", "status": "created" }]),
    );
}

/// A command turn records what started its fold: a report's delivery streams the report's parent turn but is
/// reset before resolving (`consume`), a prompt delivery is the turn's own. Without the terminal event, which
/// resets `started` itself for the next fold (`terminal`), so the flags here are the delivery gate's record.
#[test]
fn a_command_turn_records_whether_a_report_delivery_started_its_fold() {
    let events = [
        subagent_report(ROOT, "msg_report", "ses_child"),
        delivered(ROOT, "msg_report"),
        text_delta(ROOT, "msg_report_reply", "found", 0),
    ];
    let report = run(&events, &command_ctx());
    assert!(report.state.started);
    assert!(report.state.report_turn);
    assert_eq!(report.updates.len(), 1);

    let prompt = run(&[delivered(ROOT, "msg_input"), text_delta(ROOT, "msg_reply", "hi", 0)], &command_ctx());
    assert!(prompt.state.started);
    assert!(!prompt.state.report_turn);
}

/// A child's completed tool call is delivered only to the child session in the standard `subagents` path, and it
/// carries the diff source the client turns into content, like the `child_updates` path does.
#[test]
fn a_child_tool_call_reaches_the_child_session_with_its_diff_source() {
    let mut standard = ctx(false);
    standard.subagents = true;
    let result = run(
        &live(vec![
            child_created("ses_child", ROOT, "Edit"),
            tool_started("ses_child", "call_edit", "edit"),
            tool_succeeded(
                "ses_child",
                "call_edit",
                json!({ "files": [file_diff("src/a.ts", "one\n", "two\n", "modified")] }),
                "done",
            ),
        ]),
        &standard,
    );
    assert!(result.updates.is_empty());
    assert_eq!(result.to_child.len(), 2);
    assert_eq!(result.to_child[0]["diff"], json!(false));
    assert_eq!(result.to_child[1]["diff"], json!(true));
}

// Zed renders its subagent card from `_meta.subagent_session_info` on the delegation tool call, so the link
// rides the running and completed updates as soon as the tool's metadata names the child — but only for
// `subagents` clients, only on a `subagent` tool, and only when the metadata has the session.
#[test]
fn links_the_subagent_tool_call_with_the_child_session() {
    let mut standard = ctx(false);
    standard.subagents = true;

    let linked = run(
        &live(vec![
            tool_started(ROOT, "call_subagent", "subagent"),
            tool_called(ROOT, "call_subagent", json!({ "description": "Map the auth flow" })),
            tool_progress(ROOT, "call_subagent", json!({ "sessionID": "ses_child" })),
            tool_succeeded(
                ROOT,
                "call_subagent",
                json!({ "sessionID": "ses_child", "status": "running" }),
                "background",
            ),
        ]),
        &standard,
    );
    assert_eq!(linked.updates.len(), 4);
    // The pending and first running updates precede the metadata, so they carry no link yet.
    assert!(linked.updates[0].get("_meta").is_none());
    assert!(linked.updates[1].get("_meta").is_none());
    for update in &linked.updates[2..] {
        assert_matches(
            update,
            &json!({ "_meta": { "subagent_session_info": { "session_id": "ses_child", "message_start_index": 0 } } }),
        );
    }

    // A failed delegation links the same way, for the card a client may already have shown.
    let failed_link = run(
        &live(vec![
            tool_started(ROOT, "call_subagent", "subagent"),
            tool_progress(ROOT, "call_subagent", json!({ "sessionID": "ses_child" })),
            tool_failed(ROOT, "call_subagent", json!({ "error": { "type": "tool.error", "message": "boom" } })),
        ]),
        &standard,
    );
    let failed_update = failed_link.updates.last().expect("failed tool call update");
    assert_matches(
        failed_update,
        &json!({ "status": "failed", "_meta": { "subagent_session_info": { "session_id": "ses_child" } } }),
    );

    // No capability, another tool, or a childless metadata: no link.
    for (events, ctx) in [
        (
            vec![
                tool_started(ROOT, "call_subagent", "subagent"),
                tool_progress(ROOT, "call_subagent", json!({ "sessionID": "ses_child" })),
            ],
            ctx(false),
        ),
        (
            vec![
                tool_started(ROOT, "call_read", "read"),
                tool_progress(ROOT, "call_read", json!({ "sessionID": "ses_child" })),
            ],
            standard.clone(),
        ),
        (
            vec![tool_started(ROOT, "call_subagent", "subagent"), tool_progress(ROOT, "call_subagent", json!({}))],
            standard.clone(),
        ),
    ] {
        let run = run(&live(events), &ctx);
        assert_eq!(run.updates.len(), 2);
        assert!(run.updates.iter().all(|update| update.get("_meta").is_none()));
    }
}
