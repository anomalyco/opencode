//! Lazy `session_asset` index sync, overlay deduplication, live invalidation, and `503`/`404` fallback state.

use crate::common::*;

use std::sync::{Arc, Mutex};

use opencode_api::generated::SessionID;
use opencode_store::assets::SETTLE;
use opencode_store::{AssetStatus, Data, Options};
use serde_json::{Value, json};

fn sid(id: &str) -> SessionID {
    SessionID(id.into())
}

fn asset(session: &str, id: &str, kind: &str, key: &str, created: i64, updated: i64) -> Value {
    json!({
        "id": id,
        "sessionID": session,
        "messageID": id.split(':').next().unwrap_or(id),
        "source": "user",
        "type": kind,
        "mime": if kind == "video" { "video/mp4" } else { "image/png" },
        "key": key,
        "time": { "created": created, "updated": updated },
    })
}

fn page(items: Vec<Value>, next: Option<&str>) -> Reply {
    ok(json!({ "data": items, "cursor": { "next": next } }))
}

fn setup() -> (Data, Log<(Req, Slot<Reply>)>) {
    let calls = Log(Arc::new(Mutex::new(Vec::new())));
    let recorded = calls.clone();
    let data = data(
        handler(move |req: Req| {
            let recorded = recorded.clone();
            async move {
                if !req.path.ends_with("/asset") {
                    return ok(json!({ "data": [] }));
                }
                let slot = Slot::default();
                recorded.push((req, slot.clone()));
                slot.wait().await
            }
        }),
        Options::default(),
    );
    (data, calls)
}

async fn pump(mut check: impl FnMut() -> bool) {
    for _ in 0..256 {
        if check() {
            return;
        }
        tokio::task::yield_now().await;
    }
    assert!(check(), "condition never became true");
}

async fn fire_settle() {
    tokio::task::yield_now().await;
    tokio::time::advance(SETTLE).await;
}

async fn next_call(calls: &Log<(Req, Slot<Reply>)>, index: usize) -> (Req, Slot<Reply>) {
    pump(|| calls.len() > index).await;
    calls.get()[index].clone()
}

fn ids(data: &Data, session: &str) -> Option<(Vec<String>, bool)> {
    data.read(|state| match state.assets(&sid(session)) {
        AssetStatus::Ready(items, refreshing) => Some((items.iter().map(|item| item.id.clone()).collect(), refreshing)),
        _ => None,
    })
}

fn asset_event(kind: &str, id: &str, session: &str, body: Value) -> Value {
    let mut data = body;
    data["sessionID"] = json!(session);
    json!({ "id": id, "created": 10, "type": kind, "data": data })
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn unsynced_events_are_ignored() {
    let (data, calls) = setup();
    let item = asset("ses_1", "msg_1:file:0", "image", "sha256:a", 1, 1);
    emit(&data, asset_event("session.asset.added", "e1", "ses_1", json!({ "asset": item })));
    emit(&data, asset_event("session.asset.updated", "e2", "ses_1", json!({ "asset": item })));
    emit(&data, asset_event("session.asset.removed", "e3", "ses_1", json!({ "assetID": "msg_1:file:0" })));
    fire_settle().await;
    pump(|| true).await;
    assert!(data.read(|state| state.assets(&sid("ses_1")) == AssetStatus::Unloaded));
    assert_eq!(calls.len(), 0);
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn sync_paginates_with_expected_query() {
    let (data, calls) = setup();
    assert!(data.asset_sync(&sid("ses_1")));
    assert!(!data.asset_sync(&sid("ses_1")));
    let (req1, slot1) = next_call(&calls, 0).await;
    let types: Vec<&str> = req1.query.iter().filter(|(k, _)| k == "type").map(|(_, v)| v.as_str()).collect();
    assert_eq!(types, ["image", "video"]);
    assert_eq!(req1.param("order"), Some("asc"));
    assert_eq!(req1.param("distinct"), Some("true"));
    assert_eq!(req1.param("limit"), Some("200"));
    slot1.resolve(page(vec![asset("ses_1", "m1:0", "image", "k1", 1, 1)], Some("1.0")));

    let (req2, slot2) = next_call(&calls, 1).await;
    assert_eq!(req2.param("cursor"), Some("1.0"));
    slot2.resolve(page(vec![asset("ses_1", "m2:0", "video", "k2", 2, 2)], None));

    pump(|| ids(&data, "ses_1").is_some()).await;
    assert_eq!(ids(&data, "ses_1"), Some((vec!["m1:0".into(), "m2:0".into()], false)));
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn inflight_overlay_dedups_catchup_and_relists_on_new_asset() {
    let (data, calls) = setup();
    let a1 = asset("ses_1", "m1:0", "image", "k1", 1, 1);
    data.asset_sync(&sid("ses_1"));
    let (_, slot) = next_call(&calls, 0).await;
    emit(&data, asset_event("session.asset.added", "e1", "ses_1", json!({ "asset": a1 })));
    emit(
        &data,
        asset_event(
            "session.asset.added",
            "e2",
            "ses_1",
            json!({ "asset": asset("ses_1", "m9:0", "audio", "ka", 2, 2) }),
        ),
    );
    slot.resolve(page(vec![a1.clone()], None));
    pump(|| ids(&data, "ses_1").is_some()).await;
    // Duplicate lagging SSE is also a no-op.
    emit(&data, asset_event("session.asset.added", "e3", "ses_1", json!({ "asset": a1 })));
    fire_settle().await;
    tokio::task::yield_now().await;
    assert_eq!(calls.len(), 1);

    // A genuinely new asset arriving while a sync is in flight schedules one trailing re-list.
    assert!(data.asset_sync(&sid("ses_1")));
    let (_, slot) = next_call(&calls, 1).await;
    let a2 = asset("ses_1", "m2:0", "image", "k2", 2, 2);
    emit(&data, asset_event("session.asset.added", "e4", "ses_1", json!({ "asset": a2 })));
    slot.resolve(page(vec![a1.clone()], None));
    let (_, relist) = next_call(&calls, 2).await;
    relist.resolve(page(vec![a1, a2], None));
    pump(|| ids(&data, "ses_1") == Some((vec!["m1:0".into(), "m2:0".into()], false))).await;
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn live_events_update_remove_and_coalesce_relist() {
    let (data, calls) = setup();
    let a1 = asset("ses_1", "m1:0", "image", "k1", 1, 1);
    data.asset_sync(&sid("ses_1"));
    next_call(&calls, 0).await.1.resolve(page(vec![a1.clone()], None));
    pump(|| ids(&data, "ses_1").is_some()).await;

    let mut updated = a1.clone();
    updated["name"] = json!("renamed.png");
    updated["time"]["updated"] = json!(5);
    emit(&data, asset_event("session.asset.updated", "e1", "ses_1", json!({ "asset": updated })));
    assert_eq!(
        data.read(|state| match state.assets(&sid("ses_1")) {
            AssetStatus::Ready(items, _) => items[0].name.clone(),
            _ => None,
        }),
        Some("renamed.png".into())
    );
    assert_eq!(calls.len(), 1);

    // Two adds in a burst coalesce into a single re-list after SETTLE.
    let a2 = asset("ses_1", "m2:0", "image", "k2", 2, 2);
    let a3 = asset("ses_1", "m3:0", "image", "k3", 3, 3);
    emit(&data, asset_event("session.asset.added", "e2", "ses_1", json!({ "asset": a2 })));
    emit(&data, asset_event("session.asset.added", "e3", "ses_1", json!({ "asset": a3 })));
    assert_eq!(calls.len(), 1);
    fire_settle().await;
    next_call(&calls, 1).await.1.resolve(page(vec![a1, a2.clone()], None));
    pump(|| ids(&data, "ses_1") == Some((vec!["m1:0".into(), "m2:0".into()], false))).await;

    // Remove drops in place and schedules one coalesced re-list (to expose distinct duplicates).
    emit(&data, asset_event("session.asset.removed", "e4", "ses_1", json!({ "assetID": "m1:0" })));
    assert_eq!(ids(&data, "ses_1"), Some((vec!["m2:0".into()], false)));
    fire_settle().await;
    next_call(&calls, 2).await.1.resolve(page(vec![a2], None));
    pump(|| ids(&data, "ses_1") == Some((vec!["m2:0".into()], false))).await;
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn revert_move_and_reconnect_relist_tracked_sessions() {
    let (data, calls) = setup();
    data.asset_sync(&sid("ses_1"));
    next_call(&calls, 0).await.1.resolve(page(vec![], None));
    pump(|| ids(&data, "ses_1") == Some((vec![], false))).await;

    let durable = |kind: &str, id: &str, seq: i64, session: &str, mut body: Value| {
        body["sessionID"] = json!(session);
        json!({ "id": id, "created": seq, "type": kind, "durable": { "aggregateID": session, "seq": seq, "version": 1 }, "data": body })
    };
    for (seq, ev) in [
        durable("session.revert.staged", "e1", 1, "ses_1", json!({ "revert": { "messageID": "m1" } })),
        durable("session.revert.cleared", "e2", 2, "ses_1", json!({})),
        durable("session.moved", "e3", 3, "ses_1", json!({ "location": { "directory": "/other" }, "projectID": "p2" })),
        json!({ "id": "e4", "created": 4, "type": "server.connected", "data": {} }),
    ]
    .into_iter()
    .enumerate()
    {
        emit(&data, ev);
        next_call(&calls, seq + 1).await.1.resolve(page(vec![], None));
        pump(|| ids(&data, "ses_1") == Some((vec![], false))).await;
    }
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn unavailable_503_and_unrouted_404_vs_session_not_found() {
    let (data, calls) = setup();
    let reconnect = json!({ "id": "rc", "created": 2, "type": "server.connected", "data": {} });

    data.asset_sync(&sid("ses_1"));
    next_call(&calls, 0).await.1.resolve(Reply::Json(
        503,
        json!({ "_tag": "ServiceUnavailableError", "service": "session_asset", "message": "off" }),
    ));
    pump(|| data.read(|state| state.assets_unavailable())).await;
    assert!(!data.asset_sync(&sid("ses_2")));
    emit(&data, reconnect.clone());
    assert!(!data.read(|state| state.assets_unavailable()));

    data.asset_sync(&sid("ses_1"));
    next_call(&calls, 1).await.1.resolve(Reply::Text(404, "Not Found".into()));
    pump(|| data.read(|state| state.assets_unavailable())).await;
    emit(&data, reconnect);
    assert!(!data.read(|state| state.assets_unavailable()));

    data.asset_sync(&sid("ses_missing"));
    next_call(&calls, 2).await.1.resolve(Reply::Json(
        404,
        json!({ "_tag": "SessionNotFoundError", "sessionID": "ses_missing", "message": "gone" }),
    ));
    pump(|| data.read(|state| state.assets(&sid("ses_missing")) == AssetStatus::Unloaded)).await;
    assert!(!data.read(|state| state.assets_unavailable()));
}

#[tokio::test(flavor = "local", start_paused = true)]
async fn lru_cap_and_delete_drop_assets() {
    let (data, calls) = setup();
    for i in 0..9 {
        let name = format!("ses_{i}");
        data.asset_sync(&sid(&name));
        next_call(&calls, i).await.1.resolve(page(vec![], None));
        pump(|| ids(&data, &name).is_some()).await;
    }
    assert!(data.read(|state| state.assets(&sid("ses_0")) == AssetStatus::Unloaded));
    assert!(ids(&data, "ses_1").is_some());
    emit(
        &data,
        json!({
            "id": "e_del", "created": 9, "type": "session.deleted",
            "durable": { "aggregateID": "ses_8", "seq": 1, "version": 1 },
            "data": { "sessionID": "ses_8" },
        }),
    );
    assert!(data.read(|state| state.assets(&sid("ses_8")) == AssetStatus::Unloaded));
}
