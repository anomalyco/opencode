//! Regression tests for #74465: preserving live session updates across replay and head-read refresh.

use crate::common;

use std::sync::{Arc, Mutex};

use common::*;
use opencode_api::generated::*;
use opencode_store::{Data, LoadMore, Options};
use serde_json::{Value, json};

const SESSION: &str = "ses_refresh";
const ASSISTANT: &str = "msg_assistant";

fn session_id() -> SessionID {
    SessionID(SESSION.into())
}

fn note(n: usize) -> Value {
    json!({ "id": format!("msg_{n:03}"), "type": "user", "text": format!("Note {n}"), "time": { "created": n } })
}

type Hold = Box<dyn FnMut(&Req, &mut Vec<Value>) -> Option<Slot<()>> + Send>;

struct Server {
    messages: Vec<Value>,
    requests: Vec<String>,
    hold: Option<Hold>,
}

struct Stream {
    data: Data,
    server: Arc<Mutex<Server>>,
    seq: u64,
}

impl Stream {
    fn new() -> Self {
        let server = Arc::new(Mutex::new(Server { messages: vec![note(1)], requests: Vec::new(), hold: None }));
        let shared = server.clone();
        let data = data(
            handler(move |req: Req| {
                let gate = {
                    let mut guard = shared.lock().unwrap();
                    let server = &mut *guard;
                    if req.path.contains("/message") {
                        server.requests.push(req.path.clone());
                    }
                    server.hold.as_mut().and_then(|hold| hold(&req, &mut server.messages))
                };
                let shared = shared.clone();
                async move {
                    if let Some(gate) = gate {
                        gate.wait().await;
                    }
                    let guard = shared.lock().unwrap();
                    if let Some(msg_id) = req.path.strip_prefix(&format!("/api/session/{SESSION}/message/")) {
                        match guard.messages.iter().find(|item| item["id"] == msg_id).cloned() {
                            Some(item) => ok(json!({ "data": item })),
                            None => Reply::Json(404, json!({ "name": "MessageNotFoundError" })),
                        }
                    } else if req.path == format!("/api/session/{SESSION}/message") {
                        let limit = req.param("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(20);
                        let end =
                            req.param("cursor").and_then(|v| v.parse::<usize>().ok()).unwrap_or(guard.messages.len());
                        let start = end.saturating_sub(limit);
                        let data: Vec<_> = guard.messages[start..end].iter().rev().cloned().collect();
                        let cursor = if start > 0 { json!({ "next": start.to_string() }) } else { json!({}) };
                        ok(json!({ "data": data, "cursor": cursor }))
                    } else {
                        ok(json!({ "data": [] }))
                    }
                }
            }),
            Options::default(),
        );
        data.remember(
            serde_json::from_value(json!({
                "id": SESSION, "projectID": "project", "cost": 0,
                "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                "time": { "created": 0, "updated": 0 }, "location": { "directory": "/project" },
            }))
            .unwrap(),
        );
        Self { data, server, seq: 0 }
    }

    fn send(&mut self, kind: &str, mut body: Value) -> Value {
        self.seq += 1;
        let obj = body.as_object_mut().unwrap();
        obj.insert("sessionID".into(), SESSION.into());
        if !kind.starts_with("session.execution.") {
            obj.insert("assistantMessageID".into(), ASSISTANT.into());
        }
        let version = if kind == "session.tool.success" || kind == "session.tool.failed" { 2 } else { 1 };
        let mut event = json!({
            "id": format!("evt_{}", self.seq), "created": self.seq, "type": kind,
            "location": { "directory": "/project" }, "data": body,
        });
        if !kind.ends_with(".delta") && kind != "session.tool.progress" {
            event["durable"] = json!({ "aggregateID": SESSION, "seq": self.seq, "version": version });
        }
        emit(&self.data, event.clone());
        event
    }

    fn start(&mut self, started: u64) -> Value {
        self.send(
            "session.step.started",
            json!({ "started": started, "agent": "build", "model": { "providerID": "demo", "id": "model" } }),
        )
    }

    fn end(&mut self) -> Value {
        self.send(
            "session.step.ended",
            json!({
                "finish": "stop", "rawFinish": "end", "cost": 0,
                "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            }),
        )
    }

    async fn hold(&self, suffix: &'static str) -> (Slot<()>, opencode_store::Task<()>) {
        let (requested, release) = (Slot::<()>::default(), Slot::<()>::default());
        let (s, r) = (requested.clone(), release.clone());
        self.server.lock().unwrap().hold = Some(Box::new(move |req, _| {
            if !req.path.ends_with(suffix) {
                return None;
            }
            s.resolve(());
            Some(r.clone())
        }));
        self.data.message_invalidate(&session_id());
        let task = self.data.message_sync(&session_id());
        requested.wait().await;
        self.server.lock().unwrap().hold = None;
        (release, task)
    }

    fn assistant(&self) -> Value {
        self.data.read(|state| serde_json::to_value(state.message(&session_id(), ASSISTANT).unwrap()).unwrap())
    }

    fn ids(&self) -> Vec<String> {
        self.data.read(|state| state.messages(&session_id()).iter().map(|m| m.id().to_owned()).collect())
    }

    fn requests(&self) -> usize {
        self.server.lock().unwrap().requests.len()
    }
}

fn aborted() -> Value {
    json!({ "type": "aborted", "message": "Cancelled" })
}

#[tokio::test(flavor = "local")]
async fn replayed_events_respect_ordinals_tool_status_and_step_attempts() {
    for kind in ["text", "reasoning"] {
        let mut s = Stream::new();
        s.start(1);
        let start = s.send(&format!("session.{kind}.started"), json!({ "ordinal": 0 }));
        let delta = s.send(&format!("session.{kind}.delta"), json!({ "ordinal": 0, "delta": "a" }));
        emit(&s.data, start.clone());
        s.send(&format!("session.{kind}.delta"), json!({ "ordinal": 0, "delta": "b" }));
        let end = s.send(&format!("session.{kind}.ended"), json!({ "ordinal": 0, "text": "ab" }));
        s.send(&format!("session.{kind}.started"), json!({ "ordinal": 1 }));
        emit(&s.data, start);
        s.send(&format!("session.{kind}.delta"), json!({ "ordinal": 1, "delta": "c" }));
        emit(&s.data, delta);
        emit(&s.data, end);
        s.send(&format!("session.{kind}.delta"), json!({ "ordinal": 1, "delta": "d" }));
        let content = s.assistant()["content"].clone();
        assert_eq!((&content[0]["text"], &content[1]["text"]), (&json!("ab"), &json!("cd")), "{kind}");
        s.end();
        emit(
            &s.data,
            json!({
                "id": "evt_late", "created": 99, "type": format!("session.{kind}.delta"),
                "data": { "sessionID": SESSION, "assistantMessageID": ASSISTANT, "ordinal": 1, "delta": "Late" },
            }),
        );
        assert_eq!(s.assistant()["content"][1]["text"], "cd", "{kind}: completed assistant rejects delta");
    }

    for outcome in ["success", "failed"] {
        let mut s = Stream::new();
        s.start(1);
        let start = s.send("session.tool.input.started", json!({ "id": "one", "name": "read" }));
        let call = s.send("session.tool.called", json!({ "id": "one", "input": {}, "executed": false }));
        let mut body = json!({ "id": "one", "executed": true, "content": [] });
        if outcome == "failed" {
            body["error"] = aborted();
        }
        s.send(&format!("session.tool.{outcome}"), body);
        emit(&s.data, call);
        emit(&s.data, start);
        let want = if outcome == "success" { "completed" } else { "error" };
        assert_eq!(s.assistant()["content"][0]["state"]["status"], want);
    }

    let mut s = Stream::new();
    let original = s.start(1);
    s.send("session.retry.scheduled", json!({ "attempt": 2, "at": 3, "error": aborted() }));
    emit(&s.data, original.clone());
    assert_eq!(s.assistant()["retry"]["attempt"], 2);
    let retry = s.start(3);
    s.send("session.step.first-token", json!({}));
    emit(&s.data, original.clone());
    emit(&s.data, retry);
    assert!(s.assistant()["retry"].is_null());
    assert_eq!(s.assistant()["time"], json!({ "created": 3, "firstToken": 4 }));
    s.end();
    emit(&s.data, original);
    assert_eq!((&s.assistant()["time"]["completed"], &s.assistant()["finish"]), (&json!(5), &json!("stop")));
}

#[tokio::test(flavor = "local")]
async fn reconnect_revalidates_missed_starts_gaps_tool_calls_and_mid_step_joins() {
    for kind in ["text", "reasoning"] {
        // Missed start on cached assistant.
        let mut s = Stream::new();
        s.start(1);
        let row = s.assistant();
        let mut snap = row.clone();
        snap["content"] = json!([{ "type": kind, "text": "Short" }]);
        s.server.lock().unwrap().messages.push(snap);
        let (release, task) = s.hold("/message").await;
        s.send(&format!("session.{kind}.ended"), json!({ "ordinal": 0, "text": "Full" }));
        s.end();
        let mut fresh = row;
        fresh["content"] = json!([{ "type": kind, "text": "Full" }]);
        fresh["finish"] = "stop".into();
        fresh["time"]["completed"] = 3.into();
        s.server.lock().unwrap().hold = Some(Box::new(move |_, msgs| {
            *msgs = vec![note(1), fresh.clone()];
            None
        }));
        release.resolve(());
        task.await.unwrap();
        s.data.message_sync(&session_id()).await.unwrap();
        assert_eq!(s.assistant()["content"][0]["text"], "Full", "{kind}");
        assert_eq!(s.requests(), 2, "{kind}");

        // Ordinal gap does not renumber.
        let mut s = Stream::new();
        s.start(1);
        let row = s.assistant();
        let mut snap = row.clone();
        snap["content"] = json!([{ "type": kind, "text": "First" }]);
        s.server.lock().unwrap().messages.push(snap);
        let (release, task) = s.hold("/message").await;
        s.send(&format!("session.{kind}.started"), json!({ "ordinal": 1 }));
        assert_eq!(s.assistant()["content"], json!([]), "{kind}: gap must not append");
        let mut fresh = row;
        fresh["content"] = json!([{ "type": kind, "text": "First" }, { "type": kind, "text": "Second" }]);
        s.server.lock().unwrap().hold = Some(Box::new(move |_, msgs| {
            *msgs = vec![note(1), fresh.clone()];
            None
        }));
        release.resolve(());
        task.await.unwrap();
        s.data.message_sync(&session_id()).await.unwrap();
        assert_eq!(s.assistant()["content"][1]["text"], "Second", "{kind}");
        assert_eq!(s.requests(), 2, "{kind}");
    }

    // Missing ordinal cannot overwrite previous text.
    let mut s = Stream::new();
    s.start(1);
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.ended", json!({ "ordinal": 0, "text": "First" }));
    let mut fresh = s.assistant();
    s.server.lock().unwrap().messages.push(fresh.clone());
    let (release, task) = s.hold("/message").await;
    s.send("session.text.ended", json!({ "ordinal": 1, "text": "Second" }));
    assert_eq!(s.assistant()["content"], json!([{ "type": "text", "text": "First" }]));
    fresh["content"] = json!([{ "type": "text", "text": "First" }, { "type": "text", "text": "Second" }]);
    s.server.lock().unwrap().hold = Some(Box::new(move |_, msgs| {
        *msgs = vec![note(1), fresh.clone()];
        None
    }));
    release.resolve(());
    task.await.unwrap();
    s.data.message_sync(&session_id()).await.unwrap();
    assert_eq!(
        s.assistant()["content"],
        json!([{ "type": "text", "text": "First" }, { "type": "text", "text": "Second" }])
    );
    assert_eq!(s.requests(), 2);

    // Missed tool start / call triggers revalidation.
    for missed in ["start", "call"] {
        let mut s = Stream::new();
        s.start(1);
        if missed == "call" {
            s.send("session.tool.input.started", json!({ "id": "one", "name": "read" }));
        }
        let mut snap = s.assistant();
        snap["content"] = json!([{
            "type": "tool", "id": "one", "name": "read", "time": { "created": 2, "ran": 3 },
            "state": { "status": "running", "input": {}, "metadata": {} },
        }]);
        s.server.lock().unwrap().messages.push(snap.clone());
        let (release, task) = s.hold("/message").await;
        s.send("session.tool.success", json!({ "id": "one", "executed": true, "content": [] }));
        let mut fresh = snap;
        fresh["content"][0]["state"] = json!({ "status": "completed", "input": {}, "content": [] });
        s.server.lock().unwrap().hold = Some(Box::new(move |_, msgs| {
            *msgs = vec![note(1), fresh.clone()];
            None
        }));
        release.resolve(());
        task.await.unwrap();
        s.data.message_sync(&session_id()).await.unwrap();
        assert_eq!(s.assistant()["content"][0]["state"]["status"], "completed", "{missed}");
        assert_eq!(s.requests(), 2, "{missed}");
    }

    // Mid-step join (assistant not yet loaded) revalidates once.
    let mut s = Stream::new();
    let open = json!({
        "id": ASSISTANT, "type": "assistant", "agent": "build",
        "model": { "providerID": "demo", "id": "model" }, "time": { "created": 1 }, "content": [],
    });
    s.server.lock().unwrap().messages.push(open.clone());
    let (release, task) = s.hold("/message").await;
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.ended", json!({ "ordinal": 0, "text": "Done" }));
    s.end();
    s.send("session.execution.succeeded", json!({}));
    let mut fresh = open;
    fresh["content"] = json!([{ "type": "text", "text": "Done" }]);
    fresh["finish"] = "stop".into();
    fresh["time"]["completed"] = 3.into();
    s.server.lock().unwrap().hold = Some(Box::new(move |_, msgs| {
        *msgs = vec![
            note(1),
            fresh.clone(),
            json!({ "id": "msg_4", "type": "idle", "outcome": "succeeded", "time": { "created": 4 } }),
        ];
        None
    }));
    release.resolve(());
    task.await.unwrap();
    s.data.message_sync(&session_id()).await.unwrap();
    assert_eq!(s.assistant()["content"][0]["text"], "Done");
    assert_eq!(s.requests(), 2);
}

#[tokio::test(flavor = "local")]
async fn head_read_merges_parts_tool_progress_prefixes_and_streaming_state() {
    // Missed shorter text ending preserved when ordinal 1 streams during read.
    let mut s = Stream::new();
    s.start(1);
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.delta", json!({ "ordinal": 0, "delta": "Draft reply" }));
    let mut snap = s.assistant();
    snap["content"] = json!([{ "type": "text", "text": "Final" }]);
    s.server.lock().unwrap().messages.push(snap);
    let (release, task) = s.hold("/message").await;
    s.send("session.text.started", json!({ "ordinal": 1 }));
    s.send("session.text.ended", json!({ "ordinal": 1, "text": "More" }));
    s.end();
    release.resolve(());
    task.await.unwrap();
    assert_eq!(
        s.assistant()["content"],
        json!([{ "type": "text", "text": "Final" }, { "type": "text", "text": "More" }])
    );
    assert_eq!(s.requests(), 1);

    // Untouched open text block waits for full text after sibling tool update.
    let mut s = Stream::new();
    s.start(1);
    s.send("session.tool.input.started", json!({ "id": "one", "name": "read" }));
    s.send("session.tool.called", json!({ "id": "one", "input": {}, "executed": false }));
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.server.lock().unwrap().messages.push(s.assistant());
    s.send("session.text.delta", json!({ "ordinal": 0, "delta": "Hel" }));
    let (release, task) = s.hold("/message").await;
    s.send("session.tool.success", json!({ "id": "one", "executed": true, "content": [] }));
    release.resolve(());
    task.await.unwrap();
    s.send("session.text.delta", json!({ "ordinal": 0, "delta": "lo" }));
    assert_eq!(s.assistant()["content"][1]["text"], "");
    // A replayed start over an untouched reloaded empty block must not re-enable partial deltas.
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.delta", json!({ "ordinal": 0, "delta": "lo" }));
    assert_eq!(s.assistant()["content"][1]["text"], "");
    s.send("session.text.ended", json!({ "ordinal": 0, "text": "Hello" }));
    assert_eq!(s.assistant()["content"][1]["text"], "Hello");

    // Live tool progress and settlement merge over snapshot metadata.
    let mut s = Stream::new();
    s.start(1);
    for tool in ["server", "local", "settled"] {
        s.send("session.tool.input.started", json!({ "id": tool, "name": "read" }));
        s.send("session.tool.called", json!({ "id": tool, "input": {}, "executed": false }));
    }
    let mut snap = s.assistant();
    for part in snap["content"].as_array_mut().unwrap() {
        part["state"]["metadata"] = json!({ "progress": 10 });
    }
    s.server.lock().unwrap().messages.push(snap);
    let (release, task) = s.hold("/message").await;
    s.send("session.tool.progress", json!({ "id": "local", "metadata": { "progress": 20 } }));
    s.send("session.tool.success", json!({ "id": "settled", "executed": true, "content": [] }));
    release.resolve(());
    task.await.unwrap();
    let content = s.assistant()["content"].clone();
    assert_eq!(content[0]["state"]["metadata"]["progress"], 10);
    assert_eq!(content[1]["state"]["metadata"]["progress"], 20);
    assert_eq!(content[2]["state"]["status"], "completed");

    // Longer text prefix wins from either side, and authoritative shorter ended text wins over open snapshot.
    for side in ["server", "local"] {
        let mut s = Stream::new();
        let (release, task) = s.hold("/message").await;
        s.start(1);
        s.send("session.text.started", json!({ "ordinal": 0 }));
        s.send("session.text.delta", json!({ "ordinal": 0, "delta": if side == "local" { "Hello" } else { "He" } }));
        let mut snap = s.assistant();
        snap["content"] = json!([{ "type": "text", "text": if side == "server" { "Hello" } else { "He" } }]);
        s.server.lock().unwrap().messages.push(snap);
        release.resolve(());
        task.await.unwrap();
        s.send("session.text.delta", json!({ "ordinal": 0, "delta": "!" }));
        assert_eq!(s.assistant()["content"][0]["text"], "Hello!", "{side}");
    }

    let mut s = Stream::new();
    s.start(1);
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.delta", json!({ "ordinal": 0, "delta": "draft" }));
    s.server.lock().unwrap().messages.push(s.assistant());
    let (release, task) = s.hold("/message").await;
    s.send("session.text.ended", json!({ "ordinal": 0, "text": "done" }));
    release.resolve(());
    task.await.unwrap();
    assert_eq!(s.assistant()["content"][0]["text"], "done");

    // Assistant missing, empty, or settled during delayed read.
    for mode in ["missing", "empty", "settled"] {
        let mut s = Stream::new();
        let (release, task) = s.hold("/message").await;
        s.start(1);
        if mode != "missing" {
            let mut snap = s.assistant();
            if mode == "settled" {
                snap["content"] = json!([{ "type": "text", "text": "Done" }]);
                snap["time"]["completed"] = 5.into();
            }
            s.server.lock().unwrap().messages.push(snap);
        }
        s.send("session.text.started", json!({ "ordinal": 0 }));
        release.resolve(());
        task.await.unwrap();
        if mode == "settled" {
            assert_eq!(
                (&s.assistant()["time"]["completed"], &s.assistant()["content"][0]["text"]),
                (&json!(5), &json!("Done"))
            );
            continue;
        }
        s.send("session.text.delta", json!({ "ordinal": 0, "delta": "Hi" }));
        assert_eq!(s.assistant()["content"][0]["text"], "Hi", "{mode}: text.started must remain live");
    }
}

#[tokio::test(flavor = "local")]
async fn head_read_merges_sibling_tools_and_same_id_retries() {
    for mode in ["new", "existing", "kept"] {
        let mut s = Stream::new();
        let seed = |s: &mut Stream| {
            s.start(1);
            for tool in ["server", "local"] {
                s.send("session.tool.input.started", json!({ "id": tool, "name": "read" }));
                s.send("session.tool.called", json!({ "id": tool, "input": {}, "executed": false }));
            }
            s.server.lock().unwrap().messages.push(s.assistant());
        };
        if mode != "new" {
            seed(&mut s);
        }
        if mode == "kept" {
            s.server.lock().unwrap().messages.extend((2..=21).map(note));
            s.data.message_sync(&session_id()).await.unwrap();
            s.data.message_load_more(&session_id(), LoadMore { all: true, ..Default::default() }).await.unwrap();
        }
        let suffix = if mode == "kept" { ASSISTANT } else { "/message" };
        let (release, task) = s.hold(suffix).await;
        if mode == "new" {
            seed(&mut s);
        }
        let row = s.server.lock().unwrap().messages.iter_mut().find(|m| m["id"] == ASSISTANT).unwrap().clone();
        let mut updated = row;
        updated["content"][0]["state"] = json!({ "status": "completed", "input": {}, "content": [] });
        *s.server.lock().unwrap().messages.iter_mut().find(|m| m["id"] == ASSISTANT).unwrap() = updated;
        s.send("session.tool.success", json!({ "id": "local", "executed": true, "content": [] }));
        release.resolve(());
        task.await.unwrap();
        let content = s.assistant()["content"].clone();
        assert_eq!(content[0]["state"]["status"], "completed", "{mode}");
        assert_eq!(content[1]["state"]["status"], "completed", "{mode}");
    }

    // Missed same-ID retry start keeps settled answer until fresh read lands.
    let mut s = Stream::new();
    s.start(1);
    s.send("session.retry.scheduled", json!({ "attempt": 2, "at": 3, "error": aborted() }));
    let mut retry_row = s.assistant();
    retry_row.as_object_mut().unwrap().remove("retry");
    retry_row["time"] = json!({ "created": 3 });
    s.server.lock().unwrap().messages.push(retry_row.clone());
    let (release, task) = s.hold("/message").await;
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.ended", json!({ "ordinal": 0, "text": "Full answer" }));
    s.end();
    let (next_req, next_rel) = (Slot::<()>::default(), Slot::<()>::default());
    let (ns, nr) = (next_req.clone(), next_rel.clone());
    s.server.lock().unwrap().hold = Some(Box::new(move |_, _| {
        ns.resolve(());
        Some(nr.clone())
    }));
    release.resolve(());
    task.await.unwrap();
    assert_eq!(
        (&s.assistant()["content"][0]["text"], &s.assistant()["finish"]),
        (&json!("Full answer"), &json!("stop"))
    );
    next_req.wait().await;
    retry_row["time"]["completed"] = 6.into();
    retry_row["finish"] = "stop".into();
    retry_row["content"] = json!([{ "type": "text", "text": "Full answer" }]);
    s.server.lock().unwrap().messages = vec![note(1), retry_row];
    next_rel.resolve(());
    s.data.message_sync(&session_id()).await.unwrap();
    assert_eq!((&s.assistant()["time"]["created"], &s.assistant()["time"]["completed"]), (&json!(3), &json!(6)));
    assert_eq!(s.ids(), ["msg_001", ASSISTANT]);
    assert_eq!(s.requests(), 2);

    // Same-ID retry finishing during a read survives until the next refresh.
    let mut s = Stream::new();
    s.start(1);
    s.send("session.retry.scheduled", json!({ "attempt": 2, "at": 3, "error": aborted() }));
    s.server.lock().unwrap().messages.push(s.assistant());
    let (release, task) = s.hold("/message").await;
    s.start(3);
    s.send("session.text.started", json!({ "ordinal": 0 }));
    s.send("session.text.ended", json!({ "ordinal": 0, "text": "Done" }));
    s.end();
    release.resolve(());
    task.await.unwrap();
    assert!(s.assistant()["retry"].is_null());
    assert_eq!((&s.assistant()["time"]["created"], &s.assistant()["content"][0]["text"]), (&json!(3), &json!("Done")));
    s.data.message_invalidate(&session_id());
    s.data.message_sync(&session_id()).await.unwrap();
    assert_eq!(s.assistant()["retry"]["attempt"], 2);

    // Delayed read cannot restore retry cleared after a failed step.
    let mut s = Stream::new();
    s.start(1);
    let err = json!({ "type": "provider.transport", "message": "Disconnected" });
    s.send("session.step.failed", json!({ "error": err }));
    s.send("session.retry.scheduled", json!({ "attempt": 2, "at": 4, "error": err }));
    s.server.lock().unwrap().messages.push(s.assistant());
    let (release, task) = s.hold("/message").await;
    s.send("session.execution.interrupted", json!({ "reason": "user" }));
    release.resolve(());
    task.await.unwrap();
    assert!(s.assistant()["retry"].is_null());
}
