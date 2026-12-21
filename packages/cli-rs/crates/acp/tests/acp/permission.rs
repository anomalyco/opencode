use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use opencode_acp::paths::resolve_from;
use serde_json::{Value, json};

use crate::wire::{
    Reply, Wire, WireOptions, assert_matches, child_created, delivered, durable_event, ephemeral_event, events,
    file_diff, interrupted, lock, make_session, permission_asked, start_session, start_wire, succeeded, text_delta,
    tool_called, tool_started, tool_succeeded, turn,
};

fn allow_once() -> Reply {
    Reply::Result(json!({ "outcome": { "outcome": "selected", "optionId": "once" } }))
}

fn decisions(acp: &Wire) -> Vec<Value> {
    acp.server.state().replies.iter().map(|reply| json!([reply["requestID"], reply["decision"]])).collect()
}

fn question(session: &str, id: &str) -> Value {
    ephemeral_event(
        "form.created",
        json!({ "form": {
            "id": id, "sessionID": session, "title": "Questions", "metadata": { "kind": "question" },
            "fields": [{ "key": "q0", "title": "Runtime", "type": "string", "options": [{ "value": "Bun", "label": "Bun" }] }],
        } }),
    )
}

#[tokio::test]
async fn forwards_allow_once_and_allow_always_selections_to_the_server() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                turn(
                    session,
                    &call.id,
                    vec![
                        tool_started(session, "call_once", "shell"),
                        tool_called(session, "call_once", json!({ "command": "printf hello" })),
                        tool_started(session, "call_always", "read"),
                        tool_called(session, "call_always", json!({ "path": "/workspace/file.ts" })),
                        permission_asked(
                            session,
                            "perm_once",
                            json!({
                                "action": "shell", "save": ["printf *"], "metadata": { "command": "printf hello" },
                                "source": { "type": "tool", "messageID": "msg_allow", "id": "call_once" },
                            }),
                        ),
                        permission_asked(
                            session,
                            "perm_always",
                            json!({
                                "action": "read", "save": ["*"], "metadata": { "path": "/workspace/file.ts" },
                                "source": { "type": "tool", "messageID": "msg_allow", "id": "call_always" },
                            }),
                        ),
                        permission_asked(session, "perm_selected_reject", json!({})),
                        permission_asked(session, "perm_cancelled", json!({})),
                        permission_asked(session, "perm_failed", json!({})),
                    ],
                )
            })),
            permission: Some(Arc::new(|request| {
                match request["toolCall"]["toolCallId"].as_str().unwrap_or_default() {
                    "call_once" => allow_once(),
                    "call_always" => {
                        Reply::Result(json!({ "outcome": { "outcome": "selected", "optionId": "always" } }))
                    }
                    "perm_selected_reject" => {
                        Reply::Result(json!({ "outcome": { "outcome": "selected", "optionId": "reject" } }))
                    }
                    "perm_cancelled" => Reply::Result(json!({ "outcome": { "outcome": "cancelled" } })),
                    _ => Reply::Error("client permission UI failed".to_owned()),
                }
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(acp.prompt(&acp.session_id, "hello").await.unwrap()["stopReason"], "end_turn");

    let permissions = lock(&acp.permissions).clone();
    assert_matches(
        &permissions[0],
        &json!({
            "sessionId": acp.session_id,
            "toolCall": {
                "toolCallId": "call_once", "status": "pending", "title": "printf hello", "kind": "execute",
                "locations": [{ "path": "/workspace" }],
                "rawInput": { "command": "printf hello", "cwd": "/workspace" },
            },
            "options": [
                { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
                { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
            ],
        }),
    );
    assert_matches(
        &permissions[1],
        &json!({
            "sessionId": acp.session_id,
            "toolCall": {
                "toolCallId": "call_always", "status": "pending", "title": "/workspace/file.ts", "kind": "read",
                "locations": [{ "path": "/workspace/file.ts" }], "rawInput": { "path": "/workspace/file.ts" },
            },
        }),
    );
    // Nothing to save, so no "Always allow".
    assert_eq!(
        permissions[2]["options"],
        json!([
            { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
            { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
        ])
    );
    assert_eq!(
        decisions(&acp),
        vec![
            json!(["perm_once", "once"]),
            json!(["perm_always", "always"]),
            json!(["perm_selected_reject", "reject"]),
            json!(["perm_cancelled", "reject"]),
            json!(["perm_failed", "reject"]),
        ]
    );
}

async fn cancelling_the_turn_cancels_its_pending_ask(method: &str, prefix: &'static str, outcome: &str) {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(move |call| {
                let session = call.session_id.as_str();
                let ask = |id: String| {
                    if prefix == "perm" { permission_asked(session, &id, json!({})) } else { question(session, &id) }
                };
                vec![delivered(session, &call.id), ask(format!("{prefix}_pending")), ask(format!("{prefix}_queued"))]
            })),
            on_interrupt: Some(Arc::new(|session: String| Box::pin(async move { vec![interrupted(&session)] }))),
            permission: Some(Arc::new(|_| Reply::UntilCancelled(json!({ "outcome": { "outcome": "cancelled" } })))),
            elicitation: Some(Arc::new(|_| Reply::UntilCancelled(json!({ "action": "cancel" })))),
            ..WireOptions::default()
        },
        json!({ "elicitation": { "form": {} } }),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("hello"));
    acp.until("the pending ask", || (lock(&acp.permissions).len() + lock(&acp.elicitations).len() == 1).then_some(()))
        .await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));

    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "cancelled");
    let settled = || -> Vec<Value> {
        let state = acp.server.state();
        state
            .replies
            .iter()
            .map(|reply| json!([reply["requestID"], reply["decision"]]))
            .chain(state.cancelled_forms.iter().map(|form| json!([form["formID"], "cancelled"])))
            .collect()
    };
    acp.until("both asks settled", || (settled().len() == 2).then_some(())).await;
    assert_eq!(
        settled(),
        vec![json!([format!("{prefix}_pending"), outcome]), json!([format!("{prefix}_queued"), outcome]),]
    );
    assert!(acp.server.state().replied_forms.is_empty());
    let received = lock(&acp.received).clone();
    let asked: Vec<&Value> =
        received.iter().filter(|message| message["method"] == method && message.get("id").is_some()).collect();
    assert_eq!(asked.len(), 1);
    assert!(received.contains(&json!({
        "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": asked[0]["id"] },
    })));
}

#[tokio::test]
async fn cancelling_the_turn_cancels_its_pending_permission_request() {
    cancelling_the_turn_cancels_its_pending_ask("session/request_permission", "perm", "reject").await;
}

#[tokio::test]
async fn cancelling_the_turn_cancels_its_pending_elicitation() {
    cancelling_the_turn_cancels_its_pending_ask("elicitation/create", "frm", "cancelled").await;
}

#[tokio::test]
async fn withdraws_permission_requests_settled_elsewhere_and_still_asks_the_remaining_one() {
    let asked = Arc::new(AtomicUsize::new(0));
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let session = call.session_id.as_str();
                vec![
                    delivered(session, &call.id),
                    permission_asked(session, "perm_elsewhere", json!({})),
                    permission_asked(session, "perm_queued", json!({})),
                    permission_asked(session, "perm_remaining", json!({})),
                ]
            })),
            fetch: Some(Arc::new(|server, request| {
                if request["path"].as_str().is_some_and(|path| path.ends_with("/permission/perm_remaining/reply")) {
                    let session = request["path"].as_str().unwrap().split('/').nth(3).unwrap();
                    server.send(&[succeeded(session)]);
                }
                None
            })),
            permission: Some(Arc::new(move |_| {
                if asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Reply::UntilCancelled(json!({ "outcome": { "outcome": "cancelled" } }));
                }
                allow_once()
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;

    let prompt = tokio::spawn(acp.begin_prompt("hello"));
    acp.until("permission request", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    acp.server.send(&[
        ephemeral_event(
            "permission.replied",
            json!({ "sessionID": acp.session_id, "requestID": "perm_queued", "reply": "always" }),
        ),
        ephemeral_event(
            "permission.replied",
            json!({ "sessionID": acp.session_id, "requestID": "perm_elsewhere", "reply": "always" }),
        ),
    ]);

    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
    let ids: Vec<Value> =
        lock(&acp.permissions).iter().map(|request| request["toolCall"]["toolCallId"].clone()).collect();
    assert_eq!(ids, vec![json!("perm_elsewhere"), json!("perm_remaining")]);
    assert_eq!(decisions(&acp), vec![json!(["perm_remaining", "once"])]);
    let cancels = lock(&acp.received).iter().filter(|message| message["method"] == "$/cancel_request").count();
    assert_eq!(cancels, 1);
}

fn edit(session: &str, call: &str, tool: &str, input: Value, metadata: Value) -> Vec<Value> {
    vec![
        tool_started(session, call, tool),
        tool_called(session, call, input),
        permission_asked(
            session,
            &format!("perm_{call}"),
            json!({
                "action": "edit", "metadata": metadata,
                "source": { "type": "tool", "messageID": "msg_edit", "id": call },
            }),
        ),
    ]
}

fn patch(lines: &[&str]) -> String {
    let mut all = vec!["*** Begin Patch"];
    all.extend(lines);
    all.push("*** End Patch");
    all.join("\n")
}

#[tokio::test]
async fn previews_added_files_as_new_and_deleted_files_as_empty() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    for (name, content) in [
        ("file.ts", "one\r\ntwo\r\n"),
        ("first.ts", "one\n"),
        ("second.ts", "alpha\n"),
        ("gone.ts", "gone\n"),
        ("stale.ts", "changed\n"),
        ("unpatched.ts", "changed\n"),
    ] {
        std::fs::write(dir.path().join(name), content).unwrap();
    }
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let file = |name: &str| resolve_from(&root, name);
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(|call| {
            let session = call.session_id.as_str();
            let mut events = Vec::new();
            events.extend(edit(
                session,
                "call_edit",
                "edit",
                json!({ "path": "file.ts", "oldString": "one\ntwo", "newString": "one\nthree" }),
                json!({ "files": [file_diff("file.ts", "one\r\ntwo\r\n", "one\r\nthree\r\n", "modified")] }),
            ));
            events.extend(edit(
                session,
                "call_patch",
                "patch",
                json!({ "patchText": patch(&[
                    "*** Update File: first.ts", "@@", "-one", "+two",
                    "*** Update File: second.ts", "@@", "-alpha", "+beta",
                ]) }),
                json!({}),
            ));
            events.extend(edit(
                session,
                "call_write",
                "write",
                json!({ "path": "written.ts", "content": "two\n" }),
                json!({ "files": [file_diff("written.ts", "", "two\n", "added")] }),
            ));
            events.extend(edit(
                session,
                "call_add",
                "patch",
                json!({ "patchText": patch(&[
                    "*** Add File: added.ts", "+one",
                    "*** Add File: notes.md", "+# Title", "+",
                    "*** Add File: blank.txt", "+",
                ]) }),
                json!({}),
            ));
            events.push(permission_asked(
                session,
                "perm_delete",
                json!({ "action": "edit", "metadata": { "files": [file_diff("gone.ts", "gone\n", "", "deleted")] } }),
            ));
            events.push(permission_asked(
                session,
                "perm_stale",
                json!({
                    "action": "edit", "resources": ["stale.ts"],
                    "metadata": { "files": [file_diff("stale.ts", "one\n", "two\n", "modified")] },
                }),
            ));
            events.push(permission_asked(
                session,
                "perm_folder",
                json!({
                    "action": "edit", "resources": ["folder"],
                    "metadata": { "files": [file_diff("folder", "one\n", "two\n", "modified")] },
                }),
            ));
            events.extend(edit(
                session,
                "call_unpatched",
                "patch",
                json!({ "patchText": patch(&["*** Update File: unpatched.ts", "@@", "-one", "+two"]) }),
                json!({}),
            ));
            turn(session, &call.id, events)
        })),
        permission: Some(Arc::new(|_| allow_once())),
        ..WireOptions::default()
    })
    .await;
    acp.initialize(json!({})).await;
    let session = acp.new_session(&root, json!([])).await.unwrap();

    acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    let diff = |name: &str, old: Value, new: &str| json!({ "type": "diff", "path": file(name), "oldText": old, "newText": new });
    let contents: Vec<Value> =
        permissions.iter().map(|request| request["toolCall"].get("content").cloned().unwrap_or(Value::Null)).collect();
    assert_eq!(
        contents,
        vec![
            json!([diff("file.ts", json!("one\r\ntwo\r\n"), "one\r\nthree\r\n")]),
            json!([diff("first.ts", json!("one\n"), "two\n"), diff("second.ts", json!("alpha\n"), "beta\n"),]),
            json!([diff("written.ts", Value::Null, "two\n")]),
            json!([
                diff("added.ts", Value::Null, "one\n"),
                diff("notes.md", Value::Null, "# Title\n\n"),
                diff("blank.txt", Value::Null, "\n"),
            ]),
            json!([diff("gone.ts", json!("gone\n"), "")]),
            Value::Null,
            Value::Null,
            Value::Null,
        ]
    );
    assert_matches(
        &json!([permissions[0]["toolCall"], permissions[1]["toolCall"]]),
        &json!([
            { "title": "file.ts", "kind": "edit", "locations": [{ "path": file("file.ts") }] },
            { "title": "2 files", "kind": "edit", "locations": [{ "path": file("first.ts") }, { "path": file("second.ts") }] },
        ]),
    );
    let locations: Vec<Value> =
        permissions[5..].iter().map(|request| request["toolCall"]["locations"].clone()).collect();
    assert_eq!(
        locations,
        vec![
            json!([{ "path": file("stale.ts") }]),
            json!([{ "path": file("folder") }]),
            json!([{ "path": file("unpatched.ts") }]),
        ]
    );
    assert_eq!(permissions[0]["toolCall"]["name"], "edit");
    assert!(permissions[4]["toolCall"].get("name").is_none());
    assert_eq!(decisions(&acp).len(), 8);
}

// completed-diffs.test.ts
#[tokio::test]
async fn leaves_a_scripts_changes_alone_some_have_no_diff_and_a_file_can_change_more_than_once() {
    let dir = opencode_util::temp::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
    let call =
        opencode_acp::tools::completed_tool_update("call_1".into(), "execute", &Default::default(), &[], None, "/");
    let mut update = opencode_acp::update::Kind::ToolCallUpdate(call).into();
    let before = json!(update);
    let source = opencode_acp::tools::DiffSource {
        tool_name: "execute".to_owned(),
        input: std::sync::Arc::new(serde_json::from_value(json!({ "code": "1" })).unwrap()),
        metadata: Some(serde_json::from_value(json!({ "files": [
            { "file": "a.txt", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ -1 +1,2 @@\n a\n+b\n" },
            { "file": "a.txt", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ -1,2 +1,3 @@\n a\n b\n+c\n" },
        ] })).unwrap()),
    };
    let cwd = dir.path().to_string_lossy();
    opencode_acp::permission::add_completed_diffs(&mut update, Some(&source), &cwd).await;
    assert_eq!(json!(update), before);
}

fn until_withdrawn() -> Reply {
    Reply::UntilCancelled(json!({ "outcome": { "outcome": "cancelled" } }))
}

fn cancel_count(acp: &Wire) -> usize {
    lock(&acp.received)
        .iter()
        .filter(|msg| msg.get("method").and_then(Value::as_str) == Some("$/cancel_request"))
        .count()
}

fn resolve_permission_once(acp: &Wire, index: usize) {
    let id = lock(&acp.received)
        .iter()
        .filter(|msg| msg.get("method").and_then(Value::as_str) == Some("session/request_permission"))
        .nth(index)
        .and_then(|msg| msg.get("id").cloned())
        .expect("permission request id");
    acp.send(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "outcome": { "outcome": "selected", "optionId": "once" } },
    }));
}

#[tokio::test]
async fn withdraws_a_childs_permission_settled_elsewhere_after_a_sibling_wakes_the_parent() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                turn(
                    &call.session_id,
                    &call.id,
                    vec![
                        child_created("ses_first", &call.session_id, "First"),
                        child_created("ses_second", &call.session_id, "Second"),
                    ],
                )
            })),
            permission: Some(Arc::new(|_| until_withdrawn())),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    acp.server.send(&[permission_asked("ses_first", "perm_first", json!({}))]);
    acp.until("child permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    let mut seq = vec![succeeded("ses_second")];
    seq.extend(turn(&acp.session_id, "msg_second", vec![]));
    seq.push(ephemeral_event(
        "permission.replied",
        json!({ "sessionID": "ses_first", "requestID": "perm_first", "reply": "once" }),
    ));
    seq.push(succeeded("ses_first"));
    seq.extend(turn(&acp.session_id, "msg_first", vec![text_delta(&acp.session_id, "msg_reply", "first finished", 0)]));
    acp.server.send(&seq);
    acp.wait_for_update("first finished", |item| item["update"]["messageId"] == "msg_reply").await;
    acp.until("cancelled", || (cancel_count(&acp) == 1).then_some(())).await;
    assert!(acp.server.state().replies.is_empty());
}

#[tokio::test]
async fn keeps_a_wakes_outstanding_child_permissions_across_a_new_prompt() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                if call.text == "launch" {
                    turn(&call.session_id, &call.id, vec![])
                } else {
                    turn(&call.session_id, &call.id, vec![text_delta(&call.session_id, "msg_next", "next", 0)])
                }
            })),
            permission: Some(Arc::new(|req| {
                if req["toolCall"]["toolCallId"] == "ses_first:perm_first" { Reply::Pending } else { allow_once() }
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    acp.server.send(&turn(
        &acp.session_id,
        "msg_wake",
        vec![
            child_created("ses_first", &acp.session_id, "First"),
            child_created("ses_second", &acp.session_id, "Second"),
            permission_asked("ses_first", "perm_first", json!({})),
            permission_asked("ses_second", "perm_second", json!({})),
        ],
    ));
    acp.until("first child permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    assert_eq!(acp.prompt(&acp.session_id, "next").await.unwrap()["stopReason"], "end_turn");
    assert_eq!(cancel_count(&acp), 0);
    assert!(acp.server.state().replies.is_empty());
    resolve_permission_once(&acp, 0);
    acp.until("both answered", || (acp.server.state().replies.len() == 2).then_some(())).await;
    assert_eq!(decisions(&acp), vec![json!(["perm_first", "once"]), json!(["perm_second", "once"])]);
}

#[tokio::test]
async fn keeps_a_wakes_pending_permission_until_answered_elsewhere_during_prompt_admission() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                if call.text == "launch" {
                    turn(&call.session_id, &call.id, vec![])
                } else {
                    vec![text_delta(&call.session_id, "msg_wake_reply", "waiting", 0)]
                }
            })),
            permission: Some(Arc::new(|_| until_withdrawn())),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    acp.server
        .send(&[delivered(&acp.session_id, "msg_wake"), permission_asked(&acp.session_id, "perm_wake", json!({}))]);
    acp.until("wake permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    let prompt = tokio::spawn(acp.begin_prompt("next"));
    acp.wait_for_update("waiting", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
    assert_eq!(cancel_count(&acp), 0);
    let next_id = acp.server.state().prompts()[1]["id"].as_str().unwrap().to_owned();
    let mut seq = vec![ephemeral_event(
        "permission.replied",
        json!({ "sessionID": acp.session_id, "requestID": "perm_wake", "reply": "once" }),
    )];
    seq.extend(turn(&acp.session_id, &next_id, vec![]));
    acp.server.send(&seq);
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
    acp.until("cancelled", || (cancel_count(&acp) == 1).then_some(())).await;
    assert!(acp.server.state().replies.is_empty());
}

#[tokio::test]
async fn a_childs_permission_during_a_later_prompt_does_not_hold_up_end_turn_or_its_wake() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let extra = if call.text == "launch" {
                    child_created("ses_child", &call.session_id, "First")
                } else {
                    permission_asked("ses_child", "perm_child", json!({}))
                };
                turn(&call.session_id, &call.id, vec![extra])
            })),
            permission: Some(Arc::new(|_| until_withdrawn())),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    let next = tokio::spawn(acp.begin_prompt("next"));
    acp.until("child permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    assert_eq!(next.await.unwrap().unwrap()["stopReason"], "end_turn");
    let mut seq = vec![
        ephemeral_event(
            "permission.replied",
            json!({ "sessionID": "ses_child", "requestID": "perm_child", "reply": "once" }),
        ),
        succeeded("ses_child"),
    ];
    seq.extend(turn(&acp.session_id, "msg_notice", vec![text_delta(&acp.session_id, "msg_reply", "finished", 0)]));
    acp.server.send(&seq);
    acp.wait_for_update("finished", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
    acp.until("cancelled", || (cancel_count(&acp) == 1).then_some(())).await;
    assert!(decisions(&acp).is_empty());
}

#[tokio::test]
async fn settles_a_queued_prompt_permission_answered_elsewhere_while_a_child_waits() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let s = call.session_id.as_str();
                if call.text == "launch" {
                    return turn(s, &call.id, vec![child_created("ses_child", s, "First")]);
                }
                let mut out = turn(s, &call.id, vec![permission_asked(s, "perm_parent", json!({}))]);
                out.push(ephemeral_event(
                    "permission.replied",
                    json!({ "sessionID": s, "requestID": "perm_parent", "reply": "once" }),
                ));
                out
            })),
            permission: Some(Arc::new(|req| {
                if req["toolCall"]["toolCallId"] == "ses_child:perm_child" { Reply::Pending } else { allow_once() }
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    acp.server.send(&[permission_asked("ses_child", "perm_child", json!({}))]);
    acp.until("child permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    assert_eq!(acp.prompt(&acp.session_id, "next").await.unwrap()["stopReason"], "end_turn");
    resolve_permission_once(&acp, 0);
    acp.server.send(&[permission_asked("ses_child", "perm_later", json!({}))]);
    acp.until("later answered", || {
        acp.server.state().replies.iter().any(|reply| reply["requestID"] == "perm_later").then_some(())
    })
    .await;
    assert_eq!(decisions(&acp), vec![json!(["perm_child", "once"]), json!(["perm_later", "once"])]);
}

#[tokio::test]
async fn cancelling_the_next_prompt_leaves_older_child_permissions_and_forms_open() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let s = call.session_id.as_str();
                if call.text == "launch" {
                    turn(s, &call.id, vec![child_created("ses_child", s, "First")])
                } else {
                    vec![delivered(s, &call.id), text_delta(s, "msg_next", "next", 0)]
                }
            })),
            on_interrupt: Some(Arc::new(|s: String| Box::pin(async move { vec![interrupted(&s)] }))),
            permission: Some(Arc::new(|_| Reply::Pending)),
            elicitation: Some(Arc::new(|_| Reply::Result(json!({ "action": "accept", "content": { "q0": "Bun" } })))),
            ..WireOptions::default()
        },
        json!({ "elicitation": { "form": {} } }),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    acp.server.send(&[
        permission_asked(
            "ses_child",
            "perm_child",
            json!({ "source": { "type": "tool", "messageID": "msg_child", "id": "call_child" } }),
        ),
        question("ses_child", "frm_child"),
    ]);
    acp.until("child permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    let next = tokio::spawn(acp.begin_prompt("next"));
    acp.wait_for_update("next chunk", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
    acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));
    assert_eq!(next.await.unwrap().unwrap()["stopReason"], "cancelled");
    assert_eq!(cancel_count(&acp), 0);
    resolve_permission_once(&acp, 0);
    acp.until("form replied", || (acp.server.state().replied_forms.len() == 1).then_some(())).await;
    assert_eq!(decisions(&acp), vec![json!(["perm_child", "once"])]);
    assert!(acp.server.state().cancelled_forms.is_empty());
}

#[tokio::test]
async fn keeps_a_background_job_permission_across_a_later_prompt() {
    for (when, reason) in [("before", "cancelled"), ("during", "cancelled"), ("during", "end_turn")] {
        let acp = start_session(
            WireOptions {
                on_prompt: Some(events(|call| {
                    let s = call.session_id.as_str();
                    if call.text == "launch" {
                        turn(
                            s,
                            &call.id,
                            vec![
                                tool_started(s, "call_image", "generate_image"),
                                tool_called(s, "call_image", json!({ "path": "art.png" })),
                                tool_succeeded(s, "call_image", json!({ "jobID": "img_1" }), "started"),
                            ],
                        )
                    } else {
                        vec![delivered(s, &call.id), text_delta(s, "msg_next", "next", 0)]
                    }
                })),
                on_interrupt: Some(Arc::new(|s: String| Box::pin(async move { vec![interrupted(&s)] }))),
                permission: Some(Arc::new(|_| Reply::Pending)),
                ..WireOptions::default()
            },
            json!({}),
        )
        .await;
        acp.prompt(&acp.session_id, "launch").await.unwrap();
        let ask = |acp: &Wire| {
            acp.server.send(&[permission_asked(
                &acp.session_id,
                "perm_overwrite",
                json!({
                    "action": "edit",
                    "resources": ["art.png"],
                    "source": { "type": "tool", "messageID": "msg_tools", "id": "call_image" },
                }),
            )]);
        };
        if when == "before" {
            ask(&acp);
            acp.until("overwrite ask", || (lock(&acp.permissions).len() == 1).then_some(())).await;
        }
        let next = tokio::spawn(acp.begin_prompt("next"));
        acp.wait_for_update("next chunk", |item| item["update"]["sessionUpdate"] == "agent_message_chunk").await;
        if when == "during" {
            ask(&acp);
            acp.until("overwrite ask", || (lock(&acp.permissions).len() == 1).then_some(())).await;
        }
        if reason == "cancelled" {
            acp.notify("session/cancel", json!({ "sessionId": acp.session_id }));
        } else {
            acp.server.send(&[succeeded(&acp.session_id)]);
        }
        assert_eq!(next.await.unwrap().unwrap()["stopReason"], reason, "{when}/{reason}");
        assert!(decisions(&acp).is_empty(), "{when}/{reason}");
        assert_eq!(cancel_count(&acp), 0, "{when}/{reason}");
        resolve_permission_once(&acp, 0);
        acp.until("overwrite reply", || (acp.server.state().replies.len() == 1).then_some(())).await;
        assert_eq!(decisions(&acp), vec![json!(["perm_overwrite", "once"])], "{when}/{reason}");
    }
}

#[tokio::test]
async fn a_script_moving_to_the_background_keeps_its_permission_open_without_delaying_end_turn() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let s = call.session_id.as_str();
                vec![
                    delivered(s, &call.id),
                    tool_started(s, "call_script", "execute"),
                    tool_called(s, "call_script", json!({ "code": "return await tools.read({ path: 'file' })" })),
                    permission_asked(
                        s,
                        "perm_read",
                        json!({ "action": "read", "source": { "type": "tool", "messageID": "msg_tools", "id": "call_script" } }),
                    ),
                ]
            })),
            permission: Some(Arc::new(|_| Reply::Pending)),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    let prompt = tokio::spawn(acp.begin_prompt("launch"));
    acp.until("script permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    acp.server.send(&[
        tool_succeeded(&acp.session_id, "call_script", json!({ "jobID": "cm_1" }), "backgrounded"),
        succeeded(&acp.session_id),
    ]);
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
    resolve_permission_once(&acp, 0);
    acp.until("script reply", || (acp.server.state().replies.len() == 1).then_some(())).await;
    assert_eq!(decisions(&acp), vec![json!(["perm_read", "once"])]);
}

#[tokio::test]
async fn withdraws_an_interrupted_wakes_tool_permission_before_the_next_prompt_asks() {
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(|call| {
                let s = call.session_id.as_str();
                if call.text == "launch" {
                    turn(s, &call.id, vec![])
                } else {
                    turn(s, &call.id, vec![permission_asked(s, "perm_next", json!({}))])
                }
            })),
            permission: Some(Arc::new(|req| {
                if req["toolCall"]["toolCallId"] == "call_wake" { until_withdrawn() } else { allow_once() }
            })),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    acp.server.send(&[
        delivered(&acp.session_id, "msg_wake"),
        tool_started(&acp.session_id, "call_wake", "shell"),
        tool_called(&acp.session_id, "call_queued", json!({ "command": "pwd" })),
        permission_asked(
            &acp.session_id,
            "perm_wake",
            json!({ "source": { "type": "tool", "messageID": "msg_wake", "id": "call_wake" } }),
        ),
        permission_asked(
            &acp.session_id,
            "perm_queued",
            json!({ "source": { "type": "tool", "messageID": "msg_wake", "id": "call_queued" } }),
        ),
    ]);
    acp.until("wake permission", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    acp.server.send(&[interrupted(&acp.session_id)]);
    assert_eq!(acp.prompt(&acp.session_id, "next").await.unwrap()["stopReason"], "end_turn");
    assert_eq!(cancel_count(&acp), 1);
    assert_eq!(decisions(&acp), vec![json!(["perm_next", "once"])]);
}

#[tokio::test]
async fn lets_a_directly_prompted_child_handle_its_own_permissions_and_forms_until_closed() {
    let child = "ses_child";
    let started = durable_event("session.execution.started", json!({ "sessionID": child }));
    let started_hook = started.clone();
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(move |call| {
                if call.session_id == child {
                    turn(
                        child,
                        &call.id,
                        vec![
                            started_hook.clone(),
                            permission_asked(child, "perm_child", json!({})),
                            question(child, "frm_child"),
                            child_created("ses_nested", child, "Nested"),
                            tool_started("ses_nested", "call_read", "read"),
                            tool_called("ses_nested", "call_read", json!({ "path": "notes.md" })),
                            permission_asked(
                                "ses_nested",
                                "perm_nested",
                                json!({ "source": { "type": "tool", "messageID": "msg_tools", "id": "call_read" } }),
                            ),
                            question("ses_nested", "frm_nested"),
                            succeeded("ses_nested"),
                        ],
                    )
                } else {
                    turn(
                        &call.session_id,
                        &call.id,
                        vec![child_created(child, &call.session_id, "Child"), succeeded(child)],
                    )
                }
            })),
            permission: Some(Arc::new(|_| allow_once())),
            elicitation: Some(Arc::new(|_| Reply::Result(json!({ "action": "accept", "content": { "q0": "Bun" } })))),
            ..WireOptions::default()
        },
        json!({ "elicitation": { "form": {} } }),
    )
    .await;
    acp.prompt(&acp.session_id, "launch").await.unwrap();
    let mut child_session = make_session(child, "/workspace");
    child_session["parentID"] = json!(acp.session_id);
    acp.server.state().sessions.insert(child.to_owned(), child_session);
    acp.request("session/resume", json!({ "sessionId": child, "cwd": "/workspace", "mcpServers": [] })).await.unwrap();
    acp.prompt(child, "ask").await.unwrap();
    let mut wake = vec![started.clone()];
    wake.extend(turn(child, "msg_wake", vec![permission_asked(child, "perm_wake", json!({}))]));
    acp.server.send(&wake);
    acp.until("wake reply", || acp.server.state().replies.iter().any(|r| r["requestID"] == "perm_wake").then_some(()))
        .await;

    // Both listeners also see new descendants without a listener of their own after the prompt ends.
    acp.server.send(&[child_created("ses_late", child, "Late"), permission_asked("ses_late", "perm_late", json!({}))]);
    acp.until("late reply", || acp.server.state().replies.iter().any(|r| r["requestID"] == "perm_late").then_some(()))
        .await;
    acp.request("session/close", json!({ "sessionId": child })).await.unwrap();
    acp.server.send(&[started, permission_asked(child, "perm_parent", json!({}))]);
    acp.until("parent reply", || {
        acp.server.state().replies.iter().any(|r| r["requestID"] == "perm_parent").then_some(())
    })
    .await;
    assert_matches(
        &json!(*lock(&acp.permissions)),
        &json!([
            { "sessionId": child },
            { "sessionId": child, "toolCall": { "toolCallId": "ses_nested:call_read" } },
            { "sessionId": child },
            { "sessionId": child, "toolCall": { "toolCallId": "ses_late:perm_late" } },
            { "sessionId": acp.session_id },
        ]),
    );
    assert_eq!(
        decisions(&acp),
        vec![
            json!(["perm_child", "once"]),
            json!(["perm_nested", "once"]),
            json!(["perm_wake", "once"]),
            json!(["perm_late", "once"]),
            json!(["perm_parent", "once"]),
        ]
    );
    assert_matches(&json!(*lock(&acp.elicitations)), &json!([{ "sessionId": child }, { "sessionId": child }]));
    let form_ids: Vec<Value> = acp.server.state().replied_forms.iter().map(|r| r["formID"].clone()).collect();
    assert_eq!(form_ids, vec![json!("frm_child"), json!("frm_nested")]);
}
