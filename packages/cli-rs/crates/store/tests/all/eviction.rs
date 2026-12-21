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
    data.message_invalidate(&id("ses_child"));
    let queued = data.message_sync(&id("ses_child"));
    data.evict(&id("ses_parent"));
    release.resolve(());
    let (first, second) = futures_util::future::join(initial, queued).await;
    first.unwrap();
    second.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(messages(&data, "ses_child").is_empty());
    data.message_sync(&id("ses_child")).await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(messages(&data, "ses_child").len(), 1);
}

#[tokio::test(flavor = "local")]
async fn deleted_sessions_active_and_queued_reads_cannot_clear_a_new_read() {
    let (first, second, started, restarted) =
        (Slot::<()>::default(), Slot::<()>::default(), Slot::<()>::default(), Slot::<()>::default());
    let requests = Arc::new(AtomicUsize::new(0));
    let (w1, w2, s1, s2, count) = (first.clone(), second.clone(), started.clone(), restarted.clone(), requests.clone());
    let data = fixture(Some(Arc::new(move |_req: &Req| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        let wait = if n == 0 {
            s1.resolve(());
            w1.wait()
        } else {
            s2.resolve(());
            w2.wait()
        };
        Some(
            async move {
                wait.await;
                ok(json!({
                    "data": [{ "id": "msg_page", "type": "user", "text": "page", "time": { "created": 0 } }],
                    "cursor": {},
                }))
            }
            .boxed(),
        )
    })));
    let target = id("ses_child");
    let active = data.message_sync(&target);
    started.wait().await;
    data.message_invalidate(&target);
    let queued = data.message_sync(&target);
    emit(
        &data,
        json!({
            "id": "evt_delete", "created": 1, "type": "session.deleted",
            "durable": { "aggregateID": "ses_child", "seq": 1, "version": 2 },
            "data": { "sessionID": "ses_child" },
        }),
    );
    data.remember(info("ses_child", None));
    let replacement = data.message_sync(&target);
    restarted.wait().await;
    first.resolve(());
    let (r1, r2) = futures_util::future::join(active, queued).await;
    r1.unwrap();
    r2.unwrap();
    assert!(messages(&data, "ses_child").is_empty());
    second.resolve(());
    replacement.await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(messages(&data, "ses_child"), ["msg_page"]);
}

#[tokio::test(flavor = "local")]
async fn late_older_page_cannot_publish_or_clear_replacement_after_evict_or_delete() {
    for action in ["evict", "delete"] {
        let (req1, req2, first, second) =
            (Slot::<()>::default(), Slot::<()>::default(), Slot::<Reply>::default(), Slot::<Reply>::default());
        let pages = Arc::new(AtomicUsize::new(0));
        let (s1, s2, w1, w2, count) = (req1.clone(), req2.clone(), first.clone(), second.clone(), pages.clone());
        let data = fixture(Some(Arc::new(move |req: &Req| {
            req.param("cursor")?;
            let n = count.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                s1.resolve(());
                Some(w1.wait())
            } else {
                s2.resolve(());
                Some(w2.wait())
            }
        })));
        let target = id("ses_child");
        data.message_sync(&target).await.unwrap();
        let stale = tokio::spawn(data.message_load_more(&target, opencode_store::LoadMore::default()));
        req1.wait().await;
        if action == "evict" {
            data.evict(&target);
        } else {
            emit(
                &data,
                json!({
                    "id": "evt_delete", "created": 1, "type": "session.deleted",
                    "durable": { "aggregateID": "ses_child", "seq": 1, "version": 2 },
                    "data": { "sessionID": "ses_child" },
                }),
            );
        }
        assert!(messages(&data, "ses_child").is_empty(), "{action}");
        data.remember(info("ses_child", None));
        data.message_sync(&target).await.unwrap();
        let replacement = tokio::spawn(data.message_load_more(&target, opencode_store::LoadMore::default()));
        req2.wait().await;
        let page = |msg: &str| {
            ok(json!({ "data": [{ "id": msg, "type": "user", "text": msg, "time": { "created": 0 } }], "cursor": {} }))
        };
        first.resolve(page("msg_stale"));
        stale.await.unwrap().unwrap();
        assert_eq!(messages(&data, "ses_child"), ["msg_page"], "{action}");
        assert!(data.read(|state| state.messages_loading(&target) && state.has_more_messages(&target)), "{action}");
        second.resolve(page("msg_older"));
        replacement.await.unwrap().unwrap();
        assert_eq!(messages(&data, "ses_child"), ["msg_older", "msg_page"], "{action}");
        assert!(!data.read(|state| state.messages_loading(&target)), "{action}");
        assert_eq!(pages.load(Ordering::SeqCst), 2, "{action}: stale load must not restart");
    }
}

#[tokio::test(flavor = "local")]
async fn session_moved_survives_concurrent_direct_and_family_reads() {
    for children in [false, true] {
        let mut child = info("ses_child", Some("ses_parent"));
        child.location.directory = AbsolutePath("/old".into());
        child.subpath = Some(RelativePath("old".into()));
        let (requested, release) = (Slot::<()>::default(), Slot::<()>::default());
        let (signal, wait, snapshot) = (requested.clone(), release.clone(), child.clone());
        let data = fixture(Some(Arc::new(move |req: &Req| {
            if req.path.ends_with("/ses_parent") {
                return Some(async { ok(json!({ "data": info("ses_parent", None) })) }.boxed());
            }
            if req.path != "/api/session" && !req.path.ends_with("/ses_child") {
                return None;
            }
            let list = req.path == "/api/session";
            let (wait, snapshot) = (wait.wait(), snapshot.clone());
            signal.resolve(());
            Some(
                async move {
                    wait.await;
                    ok(if list { json!({ "data": [snapshot], "cursor": {} }) } else { json!({ "data": snapshot }) })
                }
                .boxed(),
            )
        })));
        let target = id("ses_child");
        data.remember(child.clone());
        data.session_invalidate(&target);
        let reading =
            if children { data.session_sync(&id("ses_parent"), true) } else { data.session_sync(&target, false) };
        requested.wait().await;
        emit(
            &data,
            json!({
                "id": "evt_move", "created": 2, "type": "session.moved",
                "durable": { "aggregateID": "ses_child", "seq": 2, "version": 1 },
                "data": { "sessionID": "ses_child", "location": { "directory": "/new" }, "projectID": "new" },
            }),
        );
        release.resolve(());
        reading.await.unwrap();
        data.read(|state| {
            let current = state.session(&target).unwrap();
            assert_eq!(current.location.directory.0, "/new", "children={children}");
            assert_eq!(current.project_id.0, "new", "children={children}");
            assert!(current.subpath.is_none(), "children={children}");
        });
        data.session_invalidate(&target);
        data.session_sync(&target, false).await.unwrap();
        assert_eq!(data.read(|state| state.session(&target).unwrap().location.directory.0.clone()), "/old");
    }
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
