//! Regression tests for #74465: preserving live session updates across replay and head-read refresh.

use std::sync::{Arc, Mutex};

use crate::common::*;
use opencode_api::generated::*;
use opencode_store::{Data, LoadMore, Options};
use serde_json::{Value, json};

const SES: &str = "ses_r";
const MSG: &str = "msg_a";

struct Server {
    messages: Vec<Value>,
    session: SessionInfo,
    requests: usize,
    gate: Option<(&'static str, Slot<()>, Slot<()>)>,
    next: Option<Vec<Value>>,
}

struct Stream {
    data: Data,
    id: SessionID,
    server: Arc<Mutex<Server>>,
    seq: u64,
}

fn note(n: usize) -> Value {
    json!({ "id": format!("msg_{n:03}"), "type": "user", "text": "n", "time": { "created": n } })
}

fn sinfo(dir: &str, subpath: Option<&str>) -> SessionInfo {
    let t = json!({ "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
    serde_json::from_value(json!({
        "id": SES, "parentID": null, "projectID": "project", "cost": 0, "subpath": subpath,
        "tokens": t, "time": { "created": 0, "updated": 0 }, "location": { "directory": dir },
    }))
    .unwrap()
}

fn with_content(mut row: Value, content: Value) -> Value {
    row["content"] = content;
    row
}

fn reply(s: &Server, req: &Req) -> Reply {
    if let Some(id) = req.path.strip_prefix(&format!("/api/session/{SES}/message/")) {
        return ok(json!({ "data": s.messages.iter().find(|m| m["id"] == id) }));
    }
    if req.path == format!("/api/session/{SES}/message") {
        let end = req.param("cursor").and_then(|v| v.parse().ok()).unwrap_or(s.messages.len());
        let start = end.saturating_sub(req.param("limit").and_then(|v| v.parse().ok()).unwrap_or(20));
        let data: Vec<_> = s.messages[start..end].iter().rev().collect();
        let cursor = if start > 0 { json!({ "next": start.to_string() }) } else { json!({}) };
        return ok(json!({ "data": data, "cursor": cursor }));
    }
    ok(json!({ "data": &s.session }))
}

impl Stream {
    fn new() -> Self {
        let session = sinfo("/project", None);
        let init = Server { messages: vec![note(1)], session: session.clone(), requests: 0, gate: None, next: None };
        let server = Arc::new(Mutex::new(init));
        let shared = server.clone();
        let data = data(
            handler(move |req: Req| {
                let (gate, shared) = (shared.lock().unwrap().take(&req), shared.clone());
                async move {
                    if let Some(rel) = gate {
                        rel.wait().await;
                    }
                    reply(&shared.lock().unwrap(), &req)
                }
            }),
            Options::default(),
        );
        data.remember(session);
        Self { data, id: SessionID(SES.into()), server, seq: 0 }
    }

    fn send(&mut self, kind: &str, mut body: Value) -> Value {
        self.seq += 1;
        let obj = body.as_object_mut().unwrap();
        obj.entry("sessionID").or_insert(SES.into());
        if !kind.starts_with("session.execution.") && kind != "session.moved" {
            obj.entry("assistantMessageID").or_insert(MSG.into());
        }
        let ver = if matches!(kind, "session.tool.success" | "session.tool.failed") { 2 } else { 1 };
        let (id, seq, loc) = (format!("evt_{}", self.seq), self.seq, json!({ "directory": "/project" }));
        let mut ev = json!({ "id": id, "created": seq, "type": kind, "location": loc, "data": body });
        if !kind.ends_with(".delta") && kind != "session.tool.progress" {
            ev["durable"] = json!({ "aggregateID": SES, "seq": seq, "version": ver });
        }
        emit(&self.data, ev.clone());
        ev
    }

    fn start(&mut self, id: &str, at: u64) -> Value {
        let m = json!({ "providerID": "demo", "id": "model" });
        self.send("session.step.started", json!({ "assistantMessageID": id, "started": at, "agent": "b", "model": m }))
    }
    fn end(&mut self) -> Value {
        let t = json!({ "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
        self.send("session.step.ended", json!({ "finish": "stop", "rawFinish": "end", "cost": 0, "tokens": t }))
    }
    fn retry(&mut self) {
        let e = json!({ "type": "aborted", "message": "x" });
        self.send("session.retry.scheduled", json!({ "attempt": 2, "at": 3, "error": e }));
    }
    fn frag(&mut self, kind: &str, op: &str, ord: i64, text: &str) -> Value {
        let k = if op == "delta" { "delta" } else { "text" };
        let body = if op == "started" { json!({ "ordinal": ord }) } else { json!({ "ordinal": ord, k: text }) };
        self.send(&format!("session.{kind}.{op}"), body)
    }
    fn tool(&mut self, id: &str, op: &str) -> Value {
        if op == "run" {
            self.tool(id, "start");
            return self.tool(id, "call");
        }
        let e = json!({ "type": "aborted", "message": "x" });
        let (kind, body) = match op {
            "start" => ("input.started", json!({ "id": id, "name": "read" })),
            "call" => ("called", json!({ "id": id, "input": {}, "executed": false })),
            "err" => ("failed", json!({ "id": id, "executed": true, "content": [], "error": e })),
            _ => ("success", json!({ "id": id, "executed": true, "content": [] })),
        };
        self.send(&format!("session.tool.{kind}"), body)
    }
    fn push(&self, row: Value) {
        self.server.lock().unwrap().messages.push(row);
    }
    fn gate(&self, suffix: &'static str) -> (Slot<()>, Slot<()>) {
        let (seen, rel): (Slot<()>, Slot<()>) = Default::default();
        self.server.lock().unwrap().gate = Some((suffix, seen.clone(), rel.clone()));
        (seen, rel)
    }
    async fn across<R>(&mut self, suffix: &'static str, f: impl FnOnce(&mut Self) -> R) -> R {
        let (seen, rel) = self.gate(suffix);
        self.data.message_invalidate(&self.id);
        let task = self.data.message_sync(&self.id);
        seen.wait().await;
        let out = f(self);
        rel.resolve(());
        task.await.unwrap();
        out
    }
    async fn revalidate<R>(&mut self, fresh: Value, f: impl FnOnce(&mut Self) -> R) {
        self.across("/message", |s| {
            f(s);
            s.server.lock().unwrap().next = Some(vec![note(1), fresh]);
        })
        .await;
        self.data.message_sync(&self.id).await.unwrap();
        assert_eq!(self.server.lock().unwrap().requests, 2);
    }
    fn row(&self) -> Value {
        self.data.read(|st| serde_json::to_value(st.message(&self.id, MSG).unwrap()).unwrap())
    }
}

impl Server {
    fn take(&mut self, req: &Req) -> Option<Slot<()>> {
        self.requests += usize::from(req.path.contains("/message"));
        if self.gate.as_ref().is_some_and(|(suf, _, _)| req.path.ends_with(suf)) {
            let (_, seen, rel) = self.gate.take().unwrap();
            seen.resolve(());
            return Some(rel);
        }
        if let Some(next) = self.next.take() {
            self.messages = next;
        }
        None
    }
}

#[tokio::test(flavor = "local")]
async fn session_moved_survives_concurrent_session_sync() {
    let mut s = Stream::new();
    let old = sinfo("/old", Some("old"));
    s.server.lock().unwrap().session = old.clone();
    s.data.remember(old);
    s.data.session_invalidate(&s.id);
    let (seen, rel) = s.gate(SES);
    let task = s.data.session_sync(&s.id, false);
    seen.wait().await;
    s.send("session.moved", json!({ "location": { "directory": "/new" }, "projectID": "new" }));
    rel.resolve(());
    task.await.unwrap();
    let cur = s.data.read(|st| st.session(&s.id).cloned().unwrap());
    assert_eq!((cur.location.directory.0.as_str(), cur.project_id.0.as_str(), cur.subpath), ("/new", "new", None));
    s.data.session_invalidate(&s.id);
    s.data.session_sync(&s.id, false).await.unwrap();
    assert_eq!(s.data.read(|st| st.session(&s.id).unwrap().location.directory.0.clone()), "/old");
}

#[tokio::test(flavor = "local")]
async fn step_started_ignores_stale_replay_and_completed_assistant() {
    let mut s = Stream::new();
    let orig = s.start(MSG, 1);
    s.retry();
    emit(&s.data, orig.clone());
    assert_eq!(s.row()["retry"]["attempt"], 2);
    let retry = s.start(MSG, 3);
    s.send("session.step.first-token", json!({}));
    emit(&s.data, retry);
    assert!(s.row()["retry"].is_null() && s.row()["time"] == json!({ "created": 3, "firstToken": 4 }));
    s.end();
    emit(&s.data, orig);
    assert_eq!((&s.row()["time"]["completed"], &s.row()["finish"]), (&json!(5), &json!("stop")));
}

#[tokio::test(flavor = "local")]
async fn step_started_closes_active_assistant_across_head_read() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.push(s.row());
    s.across("/message", |s| s.start("msg_b", 2)).await;
    assert!(s.row()["time"]["completed"].is_number());
}

#[tokio::test(flavor = "local")]
async fn cleared_retry_after_failed_step_survives_head_read() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.send("session.step.failed", json!({ "error": { "type": "aborted", "message": "x" } }));
    s.retry();
    s.push(s.row());
    s.across("/message", |s| s.send("session.execution.interrupted", json!({ "reason": "user" }))).await;
    assert!(s.row()["retry"].is_null());
}

fn fragment_ordinals(kind: &str) {
    let mut s = Stream::new();
    s.start(MSG, 1);
    let (s0, d0) = (s.frag(kind, "started", 0, ""), s.frag(kind, "delta", 0, "a"));
    emit(&s.data, s0.clone());
    let e0 = s.frag(kind, "ended", 0, "ab");
    s.frag(kind, "started", 1, "");
    s.frag(kind, "delta", 1, "c");
    for ev in [s0, d0, e0] {
        emit(&s.data, ev);
    }
    s.end();
    s.frag(kind, "delta", 1, "late");
    assert_eq!((&s.row()["content"][0]["text"], &s.row()["content"][1]["text"]), (&json!("ab"), &json!("c")));
}

#[tokio::test(flavor = "local")]
async fn text_ordinals_skip_duplicate_start_and_completed_delta() {
    fragment_ordinals("text");
}

#[tokio::test(flavor = "local")]
async fn reasoning_ordinals_skip_duplicate_start_and_completed_delta() {
    fragment_ordinals("reasoning");
}

#[tokio::test(flavor = "local")]
async fn reasoning_ordinal_gap_revalidates_without_appending() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.push(with_content(s.row(), json!([{ "type": "reasoning", "text": "A" }])));
    let fresh =
        with_content(s.row(), json!([{ "type": "reasoning", "text": "A" }, { "type": "reasoning", "text": "B" }]));
    s.revalidate(fresh, |s| {
        s.frag("reasoning", "started", 1, "");
        assert_eq!(s.row()["content"], json!([]));
    })
    .await;
    assert_eq!(s.row()["content"][1]["text"], "B");
}

#[tokio::test(flavor = "local")]
async fn text_ended_for_missing_ordinal_preserves_previous() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.frag("text", "started", 0, "");
    s.frag("text", "ended", 0, "A");
    s.push(s.row());
    let fresh = with_content(s.row(), json!([{ "type": "text", "text": "A" }, { "type": "text", "text": "B" }]));
    s.revalidate(fresh, |s| {
        s.frag("text", "ended", 1, "B");
        assert_eq!(s.row()["content"].as_array().unwrap().len(), 1);
    })
    .await;
    assert_eq!(s.row()["content"][1]["text"], "B");
}

#[tokio::test(flavor = "local")]
async fn touched_text_stays_live_across_head_read() {
    let mut s = Stream::new();
    s.across("/message", |s| {
        s.start(MSG, 1);
        s.push(s.row());
        s.frag("text", "started", 0, "")
    })
    .await;
    s.frag("text", "delta", 0, "Hi");
    assert_eq!(s.row()["content"][0]["text"], "Hi");
}

#[tokio::test(flavor = "local")]
async fn untouched_empty_text_reloads_and_waits_for_ended() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.tool("one", "run");
    s.frag("text", "started", 0, "");
    s.push(s.row());
    s.frag("text", "delta", 0, "Hel");
    s.across("/message", |s| s.tool("one", "ok")).await;
    s.frag("text", "started", 0, "");
    s.frag("text", "delta", 0, "lo");
    assert_eq!(s.row()["content"][1]["text"], "");
    s.frag("text", "ended", 0, "Hello");
    assert_eq!(s.row()["content"][1]["text"], "Hello");
}

#[tokio::test(flavor = "local")]
async fn reloaded_text_ended_fills_empty_placeholder() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.frag("text", "started", 0, "");
    s.frag("text", "started", 1, "");
    s.push(with_content(s.row(), json!([{ "type": "text", "text": "" }])));
    s.data.message_sync(&s.id).await.unwrap();
    s.frag("text", "ended", 1, "Fallback");
    assert_eq!(s.row()["content"][0]["text"], "Fallback");
}

#[tokio::test(flavor = "local")]
async fn tool_called_requires_streaming_state() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    let (ts, tc) = (s.tool("a", "start"), s.tool("a", "call"));
    s.tool("a", "ok");
    let tc2 = s.tool("b", "run");
    s.tool("b", "err");
    for ev in [tc, ts, tc2] {
        emit(&s.data, ev);
    }
    let c = &s.row()["content"];
    assert_eq!((&c[0]["state"]["status"], &c[1]["state"]["status"]), (&json!("completed"), &json!("error")));
}

async fn missed_tool_revalidates(streaming: bool) {
    let mut s = Stream::new();
    s.start(MSG, 1);
    let run = json!({ "status": "running", "input": {}, "metadata": {} });
    let part = json!({ "type": "tool", "id": "t", "name": "r", "time": { "created": 2, "ran": 3 }, "state": run });
    let mut snap = with_content(s.row(), json!([part]));
    if streaming {
        s.tool("t", "start");
    }
    s.push(snap.clone());
    snap["content"][0]["state"] = json!({ "status": "completed", "input": {}, "content": [] });
    s.revalidate(snap, |s| s.tool("t", "ok")).await;
    assert_eq!(s.row()["content"][0]["state"]["status"], "completed");
}

#[tokio::test(flavor = "local")]
async fn missing_tool_durable_event_revalidates() {
    missed_tool_revalidates(false).await;
}

#[tokio::test(flavor = "local")]
async fn tool_success_on_streaming_tool_revalidates() {
    missed_tool_revalidates(true).await;
}

#[tokio::test(flavor = "local")]
async fn unloaded_assistant_durable_event_revalidates_once() {
    let mut s = Stream::new();
    let m = json!({ "providerID": "demo", "id": "model" });
    let mut row = json!({
        "id": MSG, "type": "assistant", "agent": "b", "model": m, "time": { "created": 1 }, "content": [],
    });
    s.push(row.clone());
    (row["finish"], row["time"]["completed"]) = ("stop".into(), 3.into());
    let fresh = with_content(row, json!([{ "type": "text", "text": "Done" }]));
    s.revalidate(fresh, |s| {
        s.frag("text", "started", 0, "");
        s.frag("text", "ended", 0, "Done");
        s.end();
    })
    .await;
    assert_eq!(s.row()["content"][0]["text"], "Done");
}

async fn merges_sibling_tools(kept: bool) {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.tool("a", "run");
    s.tool("b", "run");
    s.push(s.row());
    if kept {
        s.server.lock().unwrap().messages.extend((2..=21).map(note));
        s.data.message_sync(&s.id).await.unwrap();
        s.data.message_load_more(&s.id, LoadMore { all: true, ..Default::default() }).await.unwrap();
    }
    let done = json!({ "status": "completed", "input": {}, "content": [] });
    s.across(if kept { MSG } else { "/message" }, |s| {
        s.server.lock().unwrap().messages[1]["content"][0]["state"] = done;
        s.tool("b", "ok")
    })
    .await;
    let c = &s.row()["content"];
    assert_eq!((&c[0]["state"]["status"], &c[1]["state"]["status"]), (&json!("completed"), &json!("completed")));
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_combines_sibling_tools_on_fetched_row() {
    merges_sibling_tools(false).await;
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_combines_sibling_tools_on_refreshed_row() {
    merges_sibling_tools(true).await;
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_keeps_live_tool_progress() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.tool("a", "run");
    s.tool("b", "run");
    let mut snap = s.row();
    snap["content"][0]["state"]["metadata"] = json!({ "p": 1 });
    snap["content"][1]["state"]["metadata"] = json!({ "p": 1 });
    s.push(snap);
    s.across("/message", |s| s.send("session.tool.progress", json!({ "id": "b", "metadata": { "p": 2 } }))).await;
    let c = &s.row()["content"];
    assert_eq!((&c[0]["state"]["metadata"]["p"], &c[1]["state"]["metadata"]["p"]), (&json!(1), &json!(2)));
}

async fn longer_prefix(local: &str, server: &str) {
    let mut s = Stream::new();
    s.across("/message", |s| {
        s.start(MSG, 1);
        s.frag("text", "started", 0, "");
        s.frag("text", "delta", 0, local);
        s.push(with_content(s.row(), json!([{ "type": "text", "text": server }])));
    })
    .await;
    s.frag("text", "delta", 0, "!");
    assert_eq!(s.row()["content"][0]["text"], "Hello!");
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_keeps_longer_local_text_prefix() {
    longer_prefix("Hello", "He").await;
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_keeps_longer_server_text_prefix() {
    longer_prefix("He", "Hello").await;
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_prefers_shorter_ended_text() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.frag("text", "started", 0, "");
    s.frag("text", "delta", 0, "draft");
    s.push(s.row());
    s.across("/message", |s| s.frag("text", "ended", 0, "done")).await;
    assert_eq!(s.row()["content"][0]["text"], "done");
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_keeps_newer_local_retry_until_refresh() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.retry();
    s.push(s.row());
    s.across("/message", |s| {
        s.start(MSG, 3);
        s.frag("text", "started", 0, "");
        s.frag("text", "ended", 0, "Done");
        s.end()
    })
    .await;
    let a = s.row();
    assert!(a["retry"].is_null() && a["time"]["created"] == 3 && a["content"][0]["text"] == "Done");
    s.data.message_invalidate(&s.id);
    s.data.message_sync(&s.id).await.unwrap();
    assert_eq!(s.row()["retry"]["attempt"], 2);
}

#[tokio::test(flavor = "local")]
async fn merge_assistant_revalidates_missed_retry_and_keeps_answer() {
    let mut s = Stream::new();
    s.start(MSG, 1);
    s.retry();
    let mut retry = s.row();
    retry.as_object_mut().unwrap().remove("retry");
    retry["time"] = json!({ "created": 3 });
    s.push(retry.clone());
    let (next_req, next_rel) = s
        .across("/message", |s| {
            s.frag("text", "started", 0, "");
            s.frag("text", "ended", 0, "Full");
            s.end();
            s.gate("/message")
        })
        .await;
    assert_eq!((&s.row()["content"][0]["text"], &s.row()["finish"]), (&json!("Full"), &json!("stop")));
    next_req.wait().await;
    (retry["time"]["completed"], retry["finish"]) = (6.into(), "stop".into());
    s.server.lock().unwrap().messages = vec![note(1), with_content(retry, json!([{ "type": "text", "text": "Full" }]))];
    next_rel.resolve(());
    s.data.message_sync(&s.id).await.unwrap();
    assert_eq!((&s.row()["time"]["created"], &s.row()["time"]["completed"]), (&json!(3), &json!(6)));
    assert_eq!(s.server.lock().unwrap().requests, 2);
}
