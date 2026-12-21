use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use opencode_api::generated::*;
use opencode_store::{Data, Options, SessionStatus};
use serde_json::json;

fn id(value: &str) -> SessionID {
    SessionID(value.into())
}

fn info(session: &str, parent: Option<&str>) -> SessionInfo {
    serde_json::from_value(json!({
        "id": session, "parentID": parent, "projectID": "project", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": 0, "updated": 0 }, "location": { "directory": "/project" },
    }))
    .unwrap()
}

fn enqueued(session: &str, inbox: &str) -> serde_json::Value {
    json!({
        "id": format!("evt_{inbox}"), "created": 1, "type": "session.inbox.enqueued",
        "durable": { "aggregateID": session, "seq": 1, "version": 1 },
        "data": {
            "sessionID": session, "inboxID": inbox,
            "item": { "type": "user", "delivery": "steer", "payload": { "text": "pending" } },
        },
    })
}

type Read = Arc<dyn Fn(&Req) -> Option<BoxFuture<'static, Reply>> + Send + Sync>;

/// Inbox reads list one pending prompt, message reads one page with an older cursor; `read` may
/// answer first.
fn fixture(read: Option<Read>) -> Data {
    let data = data(
        handler(move |req: Req| {
            let answer = read.as_ref().and_then(|read| read(&req));
            async move {
                if let Some(answer) = answer {
                    return answer.await;
                }
                let session = req.path.split('/').nth(3).unwrap_or_default().to_owned();
                if req.path.ends_with("/inbox") {
                    return ok(json!({ "data": [{
                        "id": "msg_pending", "sessionID": session, "type": "user", "delivery": "steer",
                        "payload": { "text": "pending" }, "time": { "created": 1 },
                    }] }));
                }
                let cursor = match req.param("cursor") {
                    Some(_) => json!({}),
                    None => json!({ "next": "older" }),
                };
                ok(json!({
                    "data": [{ "id": "msg_page", "type": "user", "text": "page", "time": { "created": 0 } }],
                    "cursor": cursor,
                }))
            }
        }),
        Options::default(),
    );
    data.remember(info("ses_parent", None));
    data.remember(info("ses_child", Some("ses_parent")));
    data.remember(info("ses_grandchild", Some("ses_child")));
    data.remember(info("ses_other", None));
    data
}

fn messages(data: &Data, session: &str) -> Vec<String> {
    data.read(|state| state.messages(&id(session)).iter().map(|item| item.id().to_owned()).collect())
}

#[tokio::test(flavor = "local")]
async fn evicts_a_whole_family_while_preserving_metadata_and_attention() {
    let data = fixture(None);
    for session in ["ses_parent", "ses_child", "ses_grandchild", "ses_other"] {
        data.message_sync(&id(session)).await.unwrap();
        data.pending_sync(&id(session)).await.unwrap();
    }
    data.set_status(&id("ses_child"), SessionStatus::Running);
    emit(
        &data,
        json!({
            "id": "evt_permission", "created": 1, "type": "permission.asked",
            "data": { "id": "per_test", "sessionID": "ses_child", "action": "bash", "resources": ["bun test"] },
        }),
    );

    data.evict(&id("ses_parent"));

    data.read(|state| {
        for session in ["ses_parent", "ses_child", "ses_grandchild"] {
            let session = id(session);
            assert!(state.messages(&session).is_empty());
            assert!(state.message(&session, "msg_page").is_none());
            assert!(!state.has_more_messages(&session));
            assert!(!state.messages_loading(&session));
            assert!(state.pending(&session).is_empty());
            assert!(state.inputs(&session).is_empty());
            assert_eq!(state.session(&session).map(|info| &info.id), Some(&session));
        }
        assert_eq!(state.family(&id("ses_parent")), [id("ses_parent"), id("ses_child"), id("ses_grandchild")]);
        assert_eq!(state.status(&id("ses_child")), SessionStatus::Running);
        assert_eq!(state.permissions(&id("ses_child"))[0].id.0, "per_test");
    });
    assert_eq!(messages(&data, "ses_other").len(), 2);

    emit(
        &data,
        json!({
            "id": "evt_agent", "created": 1, "type": "session.agent.selected",
            "durable": { "aggregateID": "ses_parent", "seq": 1, "version": 1 },
            "data": { "sessionID": "ses_parent", "agent": "build" },
        }),
    );
    // An evicted session adds no rows until it is read again.
    assert!(messages(&data, "ses_parent").is_empty());
    data.message_sync(&id("ses_parent")).await.unwrap();
    assert_eq!(messages(&data, "ses_parent"), ["msg_page"]);
    data.message_sync(&id("ses_grandchild")).await.unwrap();
    data.pending_sync(&id("ses_grandchild")).await.unwrap();
    assert_eq!(messages(&data, "ses_grandchild").len(), 2);
    assert!(messages(&data, "ses_child").is_empty());
}

#[tokio::test(flavor = "local")]
async fn a_subagent_nobody_opened_holds_no_transcript() {
    let data = fixture(None);
    for (session, parent) in [("ses_new", None), ("ses_sub", Some("ses_new"))] {
        let created = json!({ "sessionID": session, "parentID": parent, "projectID": "project", "slug": "s",
            "location": { "directory": "/project" }, "version": "2" });
        let note = json!({ "sessionID": session, "text": "note" });
        for (seq, (kind, body)) in [("session.created", created), ("session.synthetic", note)].into_iter().enumerate() {
            let durable = json!({ "aggregateID": session, "seq": seq, "version": 1 });
            let id = if seq == 0 { format!("evt_{session}") } else { "evt_note".into() };
            emit(&data, json!({ "id": id, "created": seq, "type": kind, "durable": durable, "data": body }));
        }
    }
    assert_eq!(messages(&data, "ses_new"), ["msg_note"]);
    assert!(messages(&data, "ses_sub").is_empty());
    data.message_sync(&id("ses_sub")).await.unwrap();
    assert_eq!(messages(&data, "ses_sub"), ["msg_page"]);
}

#[tokio::test(flavor = "local")]
async fn evicting_an_in_flight_read_leaves_the_next_sync_invalidated() {
    let requested = Slot::<()>::default();
    let release = Slot::<()>::default();
    let requests = Arc::new(AtomicUsize::new(0));
    let (signal, wait, count) = (requested.clone(), release.clone(), requests.clone());
    let data = fixture(Some(Arc::new(move |_req: &Req| {
        if count.fetch_add(1, Ordering::SeqCst) != 0 {
            return None;
        }
        signal.resolve(());
        let wait = wait.wait();
        // Answer with the default page once released.
        Some(
            async move {
                wait.await;
                ok(json!({
                    "data": [{ "id": "msg_page", "type": "user", "text": "page", "time": { "created": 0 } }],
                    "cursor": { "next": "older" },
                }))
            }
            .boxed(),
        )
    })));
    let initial = data.message_sync(&id("ses_child"));
    requested.wait().await;
    data.evict(&id("ses_parent"));
    release.resolve(());
    initial.await.unwrap();
    data.message_sync(&id("ses_child")).await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(messages(&data, "ses_child").len(), 1);
}

type Pair<T> = [Slot<T>; 2];
fn gated(cursor: bool) -> (Data, Pair<()>, Pair<Reply>, Arc<AtomicUsize>) {
    let (seen, gate, count): (Pair<()>, Pair<Reply>, Arc<AtomicUsize>) = Default::default();
    let (s, g, n) = (seen.clone(), gate.clone(), count.clone());
    let f = move |req: &Req| {
        let i = (!cursor || req.param("cursor").is_some()).then(|| n.fetch_add(1, Ordering::SeqCst))?;
        s.get(i)?.resolve(());
        Some(g.get(i)?.wait())
    };
    (fixture(Some(Arc::new(f))), seen, gate, count)
}
fn page(id: &str, next: Option<&str>) -> Reply {
    let d = json!([{"id":id,"type":"user","text":id,"time":{"created":0}}]);
    ok(json!({"data":d,"cursor":next.map_or_else(|| json!({}), |n| json!({"next":n}))}))
}
#[tokio::test(flavor = "local")]
async fn evict_and_delete_retire_in_flight_head_read() {
    for delete in [false, true] {
        let ((d, s, g, n), t) = (gated(false), id("ses_child"));
        let active = d.message_sync(&t);
        s[0].wait().await;
        d.message_invalidate(&t);
        let queued = d.message_sync(&t);
        if delete {
            let ev = json!({"id":"e","created":1,"type":"session.deleted","durable":{"aggregateID":"ses_child","seq":1,"version":2},"data":{"sessionID":"ses_child"}});
            emit(&d, ev);
            d.remember(info("ses_child", None));
        } else {
            d.evict(&id("ses_parent"));
        }
        let next = d.message_sync(&t);
        s[1].wait().await;
        g[0].resolve(page("stale", None));
        assert!(active.await.is_ok() && queued.await.is_ok() && messages(&d, "ses_child").is_empty());
        g[1].resolve(page("new", None));
        assert!(next.await.is_ok() && n.load(Ordering::SeqCst) == 2 && messages(&d, "ses_child") == ["new"]);
    }
}
#[tokio::test(flavor = "local")]
async fn evict_stops_stale_load_more_from_clearing_replacement() {
    let ((d, s, g, n), t) = (gated(true), id("ses_child"));
    d.message_sync(&t).await.unwrap();
    let stale = tokio::spawn(d.message_load_more(&t, opencode_store::LoadMore { all: true, ..Default::default() }));
    s[0].wait().await;
    d.evict(&id("ses_parent"));
    d.message_sync(&t).await.unwrap();
    let next = tokio::spawn(d.message_load_more(&t, Default::default()));
    s[1].wait().await;
    g[0].resolve(page("stale", Some("oldest")));
    assert!(stale.await.unwrap().is_ok() && messages(&d, "ses_child") == ["msg_page"]);
    assert!(d.read(|r| r.messages_loading(&t) && r.has_more_messages(&t)));
    g[1].resolve(page("older", None));
    assert!(next.await.unwrap().is_ok() && messages(&d, "ses_child") == ["older", "msg_page"]);
    assert!(!d.read(|r| r.messages_loading(&t)) && n.load(Ordering::SeqCst) == 2);
}
async fn preserves_optimistic(mode: &'static str) {
    let release = Slot::<()>::default();
    let wait = release.clone();
    let data = fixture(Some(Arc::new(move |req: &Req| {
        if !req.path.ends_with("/prompt") {
            return None;
        }
        let wait = wait.wait();
        let id = req.id();
        Some(
            async move {
                wait.await;
                match mode {
                    "reject" => Reply::Json(400, json!({ "message": "rejected" })),
                    _ => ok(json!({ "data": {
                        "id": id, "sessionID": "ses_child", "type": "user", "delivery": "steer",
                        "time": { "created": 1 }, "payload": { "text": "local" },
                    } })),
                }
            }
            .boxed(),
        )
    })));
    let request = data.prompt(SessionPromptInput {
        session_id: id("ses_child"),
        id: Some(Some(SessionMessageID("msg_local".into()))),
        text: "local".into(),
        ..Default::default()
    });
    data.evict(&id("ses_parent"));
    assert_eq!(messages(&data, "ses_child"), ["msg_local"]);
    if mode == "echo" {
        emit(&data, enqueued("ses_child", "msg_local"));
    }
    release.resolve(());
    let _ = request.await;
    let expected = if mode == "echo" { 1 } else { 0 };
    assert_eq!(messages(&data, "ses_child").len(), expected);
    assert_eq!(data.read(|state| state.pending(&id("ses_child")).len()), expected);
}

#[tokio::test(flavor = "local")]
async fn eviction_preserves_optimistic_submissions_until_echo() {
    preserves_optimistic("echo").await;
}

#[tokio::test(flavor = "local")]
async fn eviction_preserves_optimistic_submissions_until_reject() {
    preserves_optimistic("reject").await;
}
