use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use opencode_acp::paths::resolve_from;
use opencode_util::path::Flavor;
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

fn reject_request() -> Reply {
    Reply::Result(json!({ "outcome": { "outcome": "selected", "optionId": "reject" } }))
}

#[tokio::test]
async fn does_not_read_a_file_outside_the_workspace_for_an_external_directory_ask() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let outside = opencode_util::temp::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    let parent = outside.path().to_str().unwrap().to_owned();
    let secret = resolve_from(&parent, "secret.txt");
    std::fs::write(&secret, "secret\n").unwrap();
    let patch_text = patch(&[&format!("*** Delete File: {secret}")]);
    let event_secret = secret.clone();
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(move |call| {
            let session = call.session_id.as_str();
            let secret = event_secret.clone();
            let parent = parent.clone();
            let patch_text = patch_text.clone();
            turn(
                session,
                &call.id,
                vec![
                    tool_started(session, "call_patch", "patch"),
                    tool_called(session, "call_patch", json!({ "patchText": patch_text })),
                    permission_asked(
                        session,
                        "perm_external",
                        json!({
                            "action": "external_directory",
                            "metadata": { "filepath": secret, "parentDir": parent },
                            "source": { "type": "tool", "messageID": "msg_external", "id": "call_patch" },
                        }),
                    ),
                ],
            )
        })),
        permission: Some(Arc::new(|_| reject_request())),
        ..WireOptions::default()
    })
    .await;
    acp.initialize(json!({})).await;
    let session = acp.new_session(&root, json!([])).await.unwrap();
    acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    assert_eq!(permissions.len(), 1);
    assert_matches(&permissions[0]["toolCall"], &json!({ "title": secret, "locations": [{ "path": secret }] }));
    assert!(permissions[0]["toolCall"].get("content").is_none());
    assert!(!serde_json::to_string(&permissions).unwrap().contains("secret\\n"));
}

// https://github.com/anomalyco/opencode/issues/66975
#[tokio::test]
async fn expands_tilde_in_permission_request_locations() {
    let target = "~/opencode-acp-tilde-probe.txt";
    let home = opencode_acp::paths::home();
    let expected = opencode_acp::paths::expand_home(target, &home);
    let event_expected = expected.clone();
    let event_home = home.clone();
    let acp = start_session(
        WireOptions {
            on_prompt: Some(events(move |call| {
                let session = call.session_id.as_str();
                turn(
                    session,
                    &call.id,
                    vec![
                        tool_started(session, "call_write", "write"),
                        tool_called(session, "call_write", json!({ "path": target, "content": "hi" })),
                        permission_asked(
                            session,
                            "perm_tilde",
                            json!({
                                "action": "external_directory",
                                "metadata": { "filepath": event_expected, "parentDir": event_home },
                                "source": { "type": "tool", "messageID": "msg_tilde", "id": "call_write" },
                            }),
                        ),
                    ],
                )
            })),
            permission: Some(Arc::new(|_| reject_request())),
            ..WireOptions::default()
        },
        json!({}),
    )
    .await;
    acp.prompt(&acp.session_id, "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    assert_eq!(permissions.len(), 1);
    assert_matches(
        &permissions[0]["toolCall"],
        &json!({
            "title": target,
            "locations": [{ "path": expected }],
            "rawInput": { "path": target, "content": "hi" },
        }),
    );
}

#[tokio::test]
async fn previews_only_regular_files_whose_real_path_stays_inside_the_workspace() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let outside = opencode_util::temp::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    let outside_root = outside.path().to_str().unwrap().to_owned();
    let secret = resolve_from(&outside_root, "secret.txt");
    let link = resolve_from(&root, "link.txt");
    std::fs::write(&secret, "top secret contents\nline to change\n").unwrap();
    std::fs::write(dir.path().join("inside.ts"), "one\n").unwrap();
    std::fs::write(dir.path().join("big.txt"), "x".repeat(1024 * 1024 + 1)).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    let relative = Flavor::NATIVE.relative(&root, &secret);
    let event_relative = relative.clone();
    let big = resolve_from(&root, "big.txt");
    let inside = resolve_from(&root, "inside.ts");
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(move |call| {
            let session = call.session_id.as_str();
            let relative = event_relative.clone();
            let mut events = Vec::new();
            events.extend(edit(
                session,
                "call_symlink",
                "patch",
                json!({ "patchText": patch(&["*** Delete File: link.txt"]) }),
                json!({}),
            ));
            events.extend(edit(
                session,
                "call_relative",
                "patch",
                json!({
                    "patchText": patch(&[
                        &format!("*** Update File: {relative}"), "@@", "-line to change", "+changed",
                    ])
                }),
                json!({}),
            ));
            events.extend(edit(
                session,
                "call_big",
                "patch",
                json!({ "patchText": patch(&["*** Delete File: big.txt"]) }),
                json!({}),
            ));
            events.extend(edit(
                session,
                "call_files",
                "edit",
                json!({ "path": relative, "oldString": "line to change", "newString": "changed" }),
                json!({ "files": [file_diff(
                    &relative,
                    "top secret contents\nline to change\n",
                    "top secret contents\nchanged\n",
                    "modified",
                )] }),
            ));
            events.extend(edit(
                session,
                "call_files_mixed",
                "edit",
                json!({ "path": "inside.ts", "oldString": "one", "newString": "two" }),
                json!({ "files": [
                    file_diff("inside.ts", "one\n", "two\n", "modified"),
                    file_diff(
                        &relative,
                        "top secret contents\nline to change\n",
                        "top secret contents\nchanged\n",
                        "modified",
                    ),
                ] }),
            ));
            events.extend(edit(
                session,
                "call_mixed",
                "patch",
                json!({
                    "patchText": patch(&[
                        "*** Delete File: link.txt", "*** Update File: inside.ts", "@@", "-one", "+two",
                    ])
                }),
                json!({}),
            ));
            turn(session, &call.id, events)
        })),
        permission: Some(Arc::new(|_| reject_request())),
        ..WireOptions::default()
    })
    .await;
    acp.initialize(json!({})).await;
    let session = acp.new_session(&root, json!([])).await.unwrap();
    acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    let diff = json!({ "type": "diff", "path": inside, "oldText": "one\n", "newText": "two\n" });
    let contents: Vec<Value> =
        permissions.iter().map(|request| request["toolCall"].get("content").cloned().unwrap_or(Value::Null)).collect();
    assert_eq!(
        contents,
        vec![Value::Null, Value::Null, Value::Null, Value::Null, json!([diff.clone()]), json!([diff])]
    );
    let titles: Vec<Value> = permissions.iter().map(|request| request["toolCall"]["title"].clone()).collect();
    assert_eq!(
        titles,
        vec![json!(link), json!(secret), json!(big), json!(relative), json!("2 files"), json!("2 files")]
    );
    assert_eq!(permissions[0]["toolCall"]["locations"], json!([{ "path": link }]));
    assert!(!serde_json::to_string(&permissions).unwrap().contains("top secret contents"));
}

#[tokio::test]
async fn previews_files_in_the_project_root_and_the_clients_additional_directories() {
    let project = opencode_util::temp::tempdir().unwrap();
    let shared = opencode_util::temp::tempdir().unwrap();
    let outside = opencode_util::temp::tempdir().unwrap();
    let project_root = project.path().to_str().unwrap().to_owned();
    let cwd = project.path().join("packages").join("foo");
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.to_str().unwrap().to_owned();
    let shared_root = shared.path().to_str().unwrap().to_owned();
    let root = resolve_from(&project_root, "package.json");
    let extra = resolve_from(&shared_root, "notes.md");
    let secret = resolve_from(outside.path().to_str().unwrap(), "secret.txt");
    std::fs::write(&root, "root\n").unwrap();
    std::fs::write(&extra, "extra\n").unwrap();
    std::fs::write(&secret, "top secret contents\n").unwrap();
    let event_root = root.clone();
    let event_extra = extra.clone();
    let event_secret = secret.clone();
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(move |call| {
            let session = call.session_id.as_str();
            let mut events = Vec::new();
            for (call_id, file) in
                [("call_root", &event_root), ("call_extra", &event_extra), ("call_outside", &event_secret)]
            {
                events.extend(edit(
                    session,
                    call_id,
                    "patch",
                    json!({ "patchText": patch(&[&format!("*** Delete File: {file}")]) }),
                    json!({}),
                ));
            }
            turn(session, &call.id, events)
        })),
        permission: Some(Arc::new(|_| reject_request())),
        ..WireOptions::default()
    })
    .await;
    acp.server.state().project_directory = Some(project_root);
    acp.initialize(json!({})).await;
    let session = acp
        .request("session/new", json!({ "cwd": cwd, "additionalDirectories": [shared_root], "mcpServers": [] }))
        .await
        .unwrap();
    acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    let contents: Vec<Value> =
        permissions.iter().map(|request| request["toolCall"].get("content").cloned().unwrap_or(Value::Null)).collect();
    assert_eq!(
        contents,
        vec![
            json!([{ "type": "diff", "path": root, "oldText": "root\n", "newText": "" }]),
            json!([{ "type": "diff", "path": extra, "oldText": "extra\n", "newText": "" }]),
            Value::Null,
        ]
    );
    assert!(!serde_json::to_string(&permissions).unwrap().contains("top secret contents"));
}

#[tokio::test]
async fn does_not_treat_a_filesystem_root_project_directory_as_a_preview_root() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let outside = opencode_util::temp::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    let secret = resolve_from(outside.path().to_str().unwrap(), "secret.txt");
    std::fs::write(&secret, "top secret contents\n").unwrap();
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(move |call| {
            let session = call.session_id.as_str();
            let patch_text = patch(&[&format!("*** Delete File: {secret}")]);
            turn(
                session,
                &call.id,
                vec![
                    tool_started(session, "call_outside", "patch"),
                    tool_called(session, "call_outside", json!({ "patchText": patch_text })),
                    permission_asked(
                        session,
                        "perm_outside",
                        json!({
                            "action": "edit",
                            "metadata": {},
                            "source": { "type": "tool", "messageID": "msg_edit", "id": "call_outside" },
                        }),
                    ),
                ],
            )
        })),
        permission: Some(Arc::new(|_| reject_request())),
        ..WireOptions::default()
    })
    .await;
    acp.server.state().project_directory = Some(Flavor::NATIVE.root(&root));
    acp.initialize(json!({})).await;
    let session = acp.new_session(&root, json!([])).await.unwrap();
    acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    assert_eq!(permissions.len(), 1);
    assert!(permissions[0]["toolCall"].get("content").is_none());
    assert!(!serde_json::to_string(&permissions).unwrap().contains("top secret contents"));
}

#[tokio::test]
async fn previews_files_when_the_sessions_cwd_or_additional_directory_is_a_filesystem_root() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let other = opencode_util::temp::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap().to_owned();
    let root = Flavor::NATIVE.root(&cwd);
    let file = resolve_from(other.path().to_str().unwrap(), "file.txt");
    std::fs::write(&file, "contents\n").unwrap();
    for (cwd, additional) in [(root.clone(), json!([])), (cwd, json!([root]))] {
        let target = file.clone();
        let acp = start_wire(WireOptions {
            on_prompt: Some(events(move |call| {
                let session = call.session_id.as_str();
                let input = json!({ "patchText": patch(&[&format!("*** Delete File: {target}")]) });
                turn(session, &call.id, edit(session, "call_delete", "patch", input, json!({})))
            })),
            permission: Some(Arc::new(|_| reject_request())),
            ..WireOptions::default()
        })
        .await;
        acp.server.state().project_directory = Some(root.clone());
        acp.initialize(json!({})).await;
        let params = json!({ "cwd": cwd, "additionalDirectories": additional, "mcpServers": [] });
        let session = acp.request("session/new", params).await.unwrap();
        acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

        let permissions = lock(&acp.permissions).clone();
        assert_eq!(permissions.len(), 1);
        assert_eq!(
            permissions[0]["toolCall"]["content"],
            json!([{ "type": "diff", "path": file, "oldText": "contents\n", "newText": "" }])
        );
    }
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

#[tokio::test]
async fn keeps_literal_tilde_directory_in_completed_diff_metadata_relative_to_cwd() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap().to_owned();
    let tilde_dir = dir.path().join("~");
    std::fs::create_dir(&tilde_dir).unwrap();
    std::fs::write(tilde_dir.join("notes.txt"), "in workspace\n").unwrap();
    let target = resolve_from(&cwd, "~/notes.txt");
    let input: opencode_acp::update::Input =
        serde_json::from_value(json!({ "path": "./~/notes.txt", "content": "in workspace\n" })).unwrap();
    let call = opencode_acp::tools::completed_tool_update("call_1".into(), "write", &input, &[], None, &cwd);
    let mut update = opencode_acp::update::Kind::ToolCallUpdate(call).into();
    let source = opencode_acp::tools::DiffSource {
        tool_name: "write".to_owned(),
        input: Arc::new(input),
        metadata: Some(
            serde_json::from_value(json!({ "files": [
                { "file": "~/notes.txt", "status": "added", "additions": 1, "deletions": 0, "patch": "@@ -0,0 +1 @@\n+in workspace\n" },
            ] }))
            .unwrap(),
        ),
    };
    opencode_acp::permission::add_completed_diffs(&mut update, Some(&source), &cwd).await;
    assert_eq!(
        json!(update)["content"],
        json!([{ "type": "diff", "path": target, "oldText": null, "newText": "in workspace\n" }])
    );
}

#[tokio::test]
async fn keeps_core_resolved_tilde_paths_in_permission_metadata_and_resources_under_cwd() {
    let dir = opencode_util::temp::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    let tilde_dir = dir.path().join("~");
    std::fs::create_dir(&tilde_dir).unwrap();
    std::fs::write(tilde_dir.join("notes.txt"), "before\n").unwrap();
    let target = resolve_from(&root, "~/notes.txt");
    let acp = start_wire(WireOptions {
        on_prompt: Some(events(|call| {
            let session = call.session_id.as_str();
            turn(
                session,
                &call.id,
                vec![
                    tool_started(session, "call_write", "write"),
                    tool_called(session, "call_write", json!({ "path": "./~/notes.txt", "content": "after\n" })),
                    permission_asked(
                        session,
                        "perm_edit",
                        json!({
                            "action": "edit",
                            "metadata": { "files": [file_diff("~/notes.txt", "before\n", "after\n", "modified")] },
                            "source": { "type": "tool", "messageID": "msg_1", "id": "call_write" },
                        }),
                    ),
                    permission_asked(
                        session,
                        "perm_resource",
                        json!({ "action": "edit", "resources": ["~/notes.txt"] }),
                    ),
                ],
            )
        })),
        permission: Some(Arc::new(|_| reject_request())),
        ..WireOptions::default()
    })
    .await;
    acp.initialize(json!({})).await;
    let session = acp.new_session(&root, json!([])).await.unwrap();
    acp.prompt(session["sessionId"].as_str().unwrap(), "hello").await.unwrap();

    let permissions = lock(&acp.permissions).clone();
    assert_eq!(permissions[0]["toolCall"]["locations"], json!([{ "path": target }]));
    assert_eq!(
        permissions[0]["toolCall"]["content"],
        json!([{ "type": "diff", "path": target, "oldText": "before\n", "newText": "after\n" }])
    );
    assert_eq!(permissions[1]["toolCall"]["locations"], json!([{ "path": target }]));
}

fn ask(s: &str, id: &str, tool: &str) -> Value {
    let src = (!tool.is_empty()).then(|| json!({ "source": { "type": "tool", "messageID": "mt", "id": tool } }));
    permission_asked(s, id, src.unwrap_or_else(|| json!({})))
}
fn replied(s: &str, id: &str) -> Value {
    ephemeral_event("permission.replied", json!({ "sessionID": s, "requestID": id, "reply": "once" }))
}
fn cancels(acp: &Wire) -> usize {
    lock(&acp.received).iter().filter(|m| m["method"] == "$/cancel_request").count()
}
fn hold(_: &Value) -> Reply {
    Reply::UntilCancelled(json!({ "outcome": { "outcome": "cancelled" } }))
}
async fn answer_perm(acp: &Wire, i: usize) {
    let m = "session/request_permission";
    let id = lock(&acp.received).iter().filter(|r| r["method"] == m).nth(i).map(|r| r["id"].clone()).unwrap();
    let res = json!({ "outcome": { "outcome": "selected", "optionId": "once" } });
    acp.send(json!({ "jsonrpc": "2.0", "id": id, "result": res }));
    acp.until("reply", || (acp.server.state().replies.len() > i).then_some(())).await;
}
async fn send_perm(acp: &Wire, ev: &[Value], n: usize) {
    acp.server.send(ev);
    acp.until("perm", || (lock(&acp.permissions).len() == n).then_some(())).await;
}
async fn perm_wire(f: fn(&str, &str, &str) -> Vec<Value>, p: fn(&Value) -> Reply) -> Wire {
    let opts = WireOptions {
        on_prompt: Some(events(move |c| f(&c.session_id, &c.id, &c.text))),
        on_interrupt: Some(Arc::new(|s| Box::pin(async move { vec![interrupted(&s)] }))),
        permission: Some(Arc::new(p)),
        elicitation: Some(Arc::new(|_| Reply::Result(json!({ "action": "accept", "content": { "q0": "Bun" } })))),
        ..Default::default()
    };
    start_session(opts, json!({ "elicitation": { "form": {} } })).await
}

#[tokio::test]
async fn child_and_wake_asks_survive_prompt_cancel_and_withdraw() {
    let f = |s: &str, id: &str, t: &str| match t {
        "end" => vec![delivered(s, id), ask(s, "p_fg", ""), succeeded(s), replied(s, "p_fg")],
        "cancel" => vec![delivered(s, id), text_delta(s, "m", "x", 0)],
        "next" => vec![text_delta(s, "mw2", "wait", 0)],
        _ => turn(s, id, vec![child_created("ses_c", s, "1")]),
    };
    let acp = perm_wire(f, |r| if r["toolCall"]["toolCallId"] == "ses_c:p_c" { Reply::Pending } else { hold(r) }).await;
    let s = &acp.session_id;
    acp.prompt(s, "launch").await.unwrap();
    send_perm(&acp, &turn(s, "mw", vec![ask("ses_c", "p_c", "cc"), question("ses_c", "f_c")]), 1).await;
    assert_eq!(acp.prompt(s, "end").await.unwrap()["stopReason"], "end_turn");
    let cancel = tokio::spawn(acp.begin_prompt("cancel"));
    acp.wait_for_update("x", |u| u["update"]["content"]["text"] == "x").await;
    acp.notify("session/cancel", json!({ "sessionId": s }));
    assert_eq!((cancel.await.unwrap().unwrap()["stopReason"].as_str(), cancels(&acp)), (Some("cancelled"), 0));
    answer_perm(&acp, 0).await;
    acp.until("form", || (acp.server.state().replied_forms.len() == 1).then_some(())).await;
    send_perm(&acp, &[succeeded("ses_c"), delivered(s, "mw2"), ask(s, "p_w", "")], 2).await;
    let next = tokio::spawn(acp.begin_prompt("next"));
    acp.wait_for_update("wait", |u| u["update"]["content"]["text"] == "wait").await;
    assert_eq!(cancels(&acp), 0);
    let id = acp.server.state().prompts()[3]["id"].as_str().unwrap().to_owned();
    acp.server.send(&[replied(s, "p_w"), delivered(s, &id), succeeded(s)]);
    assert_eq!(next.await.unwrap().unwrap()["stopReason"], "end_turn");
    acp.until("c1", || (cancels(&acp) == 1).then_some(())).await;
    assert!(acp.server.state().cancelled_forms.is_empty() && decisions(&acp) == vec![json!(["p_c", "once"])]);
}

#[tokio::test]
async fn foreground_asks_block_while_backgrounded_job_asks_do_not() {
    let f = |s: &str, id: &str, t: &str| match t {
        "fg" => turn(s, id, vec![ask(s, "p_fg", "")]),
        "bg" => vec![delivered(s, id), tool_started(s, "c1", "execute"), ask(s, "p_mid", "c1")],
        _ => vec![delivered(s, id), text_delta(s, "m", t, 0)],
    };
    let acp = perm_wire(f, |_| Reply::Pending).await;
    let s = &acp.session_id;
    let fg = tokio::spawn(acp.begin_prompt("fg"));
    acp.until("fg", || (lock(&acp.permissions).len() == 1).then_some(())).await;
    acp.request("session/set_mode", json!({ "sessionId": s, "modeId": "build" })).await.unwrap();
    assert!(!fg.is_finished());
    answer_perm(&acp, 0).await;
    assert_eq!(fg.await.unwrap().unwrap()["stopReason"], "end_turn");
    let bg = tokio::spawn(acp.begin_prompt("bg"));
    acp.until("bg", || (lock(&acp.permissions).len() == 2).then_some(())).await;
    acp.server.send(&[tool_succeeded(s, "c1", json!({ "jobID": "j1" }), "bg"), succeeded(s)]);
    assert_eq!(bg.await.unwrap().unwrap()["stopReason"], "end_turn");
    answer_perm(&acp, 1).await;
    send_perm(&acp, &[ask(s, "p_b", "c1")], 3).await;
    for (n, id, want) in [(2, "p_b", "cancelled"), (3, "p_d", "cancelled"), (4, "p_e", "end_turn")] {
        let p = tokio::spawn(acp.begin_prompt(id));
        acp.wait_for_update(id, |u| u["update"]["content"]["text"] == id).await;
        if n > 2 {
            send_perm(&acp, &[ask(s, id, "c1")], n + 1).await;
        }
        match want {
            "cancelled" => acp.notify("session/cancel", json!({ "sessionId": s })),
            _ => acp.server.send(&[succeeded(s)]),
        }
        assert_eq!((p.await.unwrap().unwrap()["stopReason"].as_str(), cancels(&acp)), (Some(want), 0));
        answer_perm(&acp, n).await;
    }
    assert_eq!(decisions(&acp), ["p_fg", "p_mid", "p_b", "p_d", "p_e"].map(|id| json!([id, "once"])));
}

#[tokio::test]
async fn interrupted_session_withdraws_only_its_tool_asks() {
    let f = |s: &str, id: &str, t: &str| {
        turn(s, id, vec![if t == "launch" { child_created("ses_o", s, "O") } else { ask(s, "p_next", "") }])
    };
    let acp = perm_wire(f, |r| if r["toolCall"]["toolCallId"] == "c_w" { hold(r) } else { allow_once() }).await;
    let s = &acp.session_id;
    acp.prompt(s, "launch").await.unwrap();
    acp.server.send(&[delivered(s, "mw"), tool_started(s, "c_w", "shell"), tool_called(s, "c_q", json!({}))]);
    acp.server.send(&[tool_started("ses_o", "c_o", "read"), ask(s, "p_w", "c_w"), ask(s, "p_q", "c_q")]);
    send_perm(&acp, &[ask("ses_o", "p_o", "c_o")], 1).await;
    acp.server.send(&[interrupted(s)]);
    assert_eq!(acp.prompt(s, "next").await.unwrap()["stopReason"], "end_turn");
    acp.until("r2", || (acp.server.state().replies.len() == 2).then_some(())).await;
    assert_eq!((cancels(&acp), decisions(&acp)), (1, vec![json!(["p_o", "once"]), json!(["p_next", "once"])]));
}

#[tokio::test]
async fn directly_prompted_child_handles_own_asks_until_detached() {
    let f = |s: &str, id: &str, _: &str| {
        if s != "ses_child" {
            return turn(s, id, vec![child_created("ses_child", s, "C"), succeeded("ses_child")]);
        }
        let st = durable_event("session.execution.started", json!({ "sessionID": s }));
        let mut v = vec![st, ask(s, "p_c", ""), question(s, "f_c"), child_created("ses_n", s, "N")];
        v.extend([tool_started("ses_n", "cr", "read"), ask("ses_n", "p_n", "cr"), question("ses_n", "f_n")]);
        turn(s, id, v)
    };
    for (c, detach) in [("ses_child", "session/close"), ("ses_child", "session/delete")] {
        let acp = perm_wire(f, |_| allow_once()).await;
        acp.prompt(&acp.session_id, "launch").await.unwrap();
        let mut cs = make_session(c, "/workspace");
        cs["parentID"] = json!(acp.session_id);
        acp.server.state().sessions.insert(c.into(), cs);
        acp.request("session/resume", json!({ "sessionId": c, "cwd": "/workspace", "mcpServers": [] })).await.unwrap();
        acp.prompt(c, "ask").await.unwrap();
        assert_eq!(acp.server.state().replied_forms.len(), 2);
        acp.server.send(&[child_created("ses_l", c, "L"), ask("ses_l", "p_l", "")]);
        acp.until("r3", || (acp.server.state().replies.len() == 3).then_some(())).await;
        acp.request(detach, json!({ "sessionId": c })).await.unwrap();
        acp.server.send(&[durable_event("session.execution.started", json!({ "sessionID": c })), ask(c, "p_p", "")]);
        acp.until("r4", || (acp.server.state().replies.len() == 4).then_some(())).await;
        let who: Vec<_> = lock(&acp.permissions).iter().map(|p| p["sessionId"].as_str().unwrap().to_owned()).collect();
        assert!(who == [c, c, c, &acp.session_id] && lock(&acp.permissions)[1]["toolCall"]["toolCallId"] == "ses_n:cr");
        assert_eq!(decisions(&acp), ["p_c", "p_n", "p_l", "p_p"].map(|id| json!([id, "once"])));
        assert_matches(&json!(*lock(&acp.elicitations)), &json!([{ "sessionId": c }, { "sessionId": c }]));
    }
}
