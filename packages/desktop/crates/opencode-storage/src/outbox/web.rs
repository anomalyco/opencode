//! The outbox in IndexedDB (`outbox`, `blobs`) and per-server cross-tab pump lease coordination
//! (`navigator.locks` with an atomic IndexedDB fencing-token lease fallback). Every `"sending"`
//! claim revalidates durable row eligibility inside the IndexedDB `Readwrite` transaction so
//! duplicate tabs can never double-send, and leases release immediately once claim transactions
//! settle (never held across slow network I/O, disconnects, or unconfirmed rows).

#[path = "lock.rs"]
mod lock;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use serde::Serialize;
use wasm_bindgen::JsValue;
use web_sys::{IdbRequest, IdbTransaction, IdbTransactionMode};

pub(super) use self::lock::{acquire_lease, release_lease};
pub(crate) use self::lock::{attach_web, release_all_leases};
use self::lock::{StrictVal, note_claim_finished, note_claim_started};
use super::{OutboxEntry, OutboxOp, OutboxPut, Written};
use crate::cache::OutboxCache;
use crate::machine::draft_gc::{KeyStr, StrictSkip, strict_map};
use crate::web::idb::{
    TxErrTrack, blob_meta_key, bytes, classify_js_error, note_connection_error, store, transaction,
    wire_req, wire_tx,
};
use crate::web::{Web, lock_cache, now_ms};
use crate::{Done, Loaded, OutboxAttachment, OutboxRow, StorageError};

fn finish_load_outbox(
    cache: &Arc<std::sync::Mutex<crate::cache::Cache>>,
    done: Option<Loaded>,
    all: JsValue,
) {
    let mut rows: BTreeMap<String, Vec<OutboxRow>> = BTreeMap::new();
    if !all.is_undefined() && !all.is_null() {
        for v in js_sys::Array::from(&all)
            .iter()
            .filter_map(|v| v.as_string())
        {
            if let Some(row) = outbox_from(&v) {
                rows.entry(row.server.clone()).or_default().push(row);
            }
        }
    }
    rows.values_mut().for_each(|l| l.sort_by_key(|r| r.seq));
    let mut c = lock_cache(cache);
    if matches!(c.outbox, OutboxCache::Unloaded) {
        c.outbox = OutboxCache::Loaded(rows);
    }
    drop(c);
    if let Some(done) = done {
        done();
    }
}

pub(crate) fn load_outbox(web: &Rc<RefCell<Web>>, done: Option<Loaded>) {
    let cache = web.borrow().cache.clone();
    let req = store(web, "outbox", IdbTransactionMode::Readonly).and_then(|s| s.get_all().ok());
    let Some(req) = req else {
        if let Some(done) = done {
            done();
        }
        return;
    };
    let done = Rc::new(RefCell::new(done));
    let (ok_done, err_done) = (done.clone(), done);
    wire_req(
        &req,
        move |all| {
            let cb = ok_done.borrow_mut().take();
            finish_load_outbox(&cache, cb, all);
        },
        move |(msg, _)| {
            web_sys::console::warn_1(
                &format!("opencode-storage: outbox load failed: {msg}").into(),
            );
            let cb = err_done.borrow_mut().take();
            if let Some(cb) = cb {
                cb();
            }
        },
    );
}

macro_rules! strict_seq {
    ($lt:lifetime, $ty:ty, $default:expr, |$seq:ident| $body:block) => {
        impl<$lt> ::serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: ::serde::de::Deserializer<$lt>>(d: D) -> ::std::result::Result<Self, D::Error> {
                struct V;
                impl<$lt> ::serde::de::Visitor<$lt> for V {
                    crate::machine::draft_gc::strict_scalars!($lt, $ty, $default);
                    fn visit_str<E: ::serde::de::Error>(self, _: &str) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
                    fn visit_map<A: ::serde::de::MapAccess<$lt>>(self, mut map: A) -> ::std::result::Result<$ty, A::Error> { while map.next_entry::<crate::machine::draft_gc::StrictSkip, crate::machine::draft_gc::StrictSkip>()?.is_some() {} ::std::result::Result::Ok($default) }
                    fn visit_seq<A: ::serde::de::SeqAccess<$lt>>(self, mut $seq: A) -> ::std::result::Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}

#[derive(Serialize)]
struct OutboxRowRef<'a> {
    server: &'a str, id: &'a str, seq: i64, session: &'a str, state: &'a str,
    operation_json: &'a str, draft_json: &'a str, prompt_json: Option<&'a str>,
    attachments: &'a [OutboxAttachment], paths_json: &'a str, inbox: bool, why: &'a str,
    after_check: Option<&'a str>, restored: bool, durable: bool, legacy_json: Option<&'a str>,
}

fn outbox_json(row: &OutboxRow) -> String {
    serde_json::to_string(&OutboxRowRef {
        server: &row.server, id: &row.id, seq: row.seq, session: &row.session, state: &row.state,
        operation_json: &row.operation_json, draft_json: &row.draft_json, prompt_json: row.prompt_json.as_deref(),
        attachments: &row.attachments, paths_json: &row.paths_json, inbox: row.inbox, why: &row.why,
        after_check: row.after_check.as_deref(), restored: row.restored, durable: row.durable, legacy_json: row.legacy_json.as_deref(),
    }).unwrap_or_else(|_| "{}".into())
}

/// Streams a stored outbox row without a `serde_json::Value` DOM, keeping lenient defaults,
/// last-write-wins duplicate keys, and strict validation (`1e999` / `\uD800`) on skipped fields.
fn outbox_from(text: &str) -> Option<OutboxRow> {
    struct AttachmentItem(Option<OutboxAttachment>);
    impl<'de> serde::de::Deserialize<'de> for AttachmentItem {
        fn deserialize<D: serde::de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            fn build(name: Option<String>, mime: Option<String>, blob: Option<Option<String>>, media: Option<Option<String>>) -> AttachmentItem {
                AttachmentItem(match (name, mime, blob, media) {
                    (Some(name), Some(mime), Some(blob), Some(media)) => Some(OutboxAttachment { name, mime, blob, media }),
                    _ => None,
                })
            }
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                crate::machine::draft_gc::strict_scalars!('de, AttachmentItem, AttachmentItem(None));
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<AttachmentItem, E> { Ok(AttachmentItem(None)) }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<AttachmentItem, A::Error> {
                    let Some(name) = seq.next_element::<StrictVal<'de>>()? else { return Ok(AttachmentItem(None)); };
                    let Some(mime) = seq.next_element::<StrictVal<'de>>()? else { return Ok(AttachmentItem(None)); };
                    let Some(blob) = seq.next_element::<StrictVal<'de>>()? else { return Ok(AttachmentItem(None)); };
                    let Some(media) = seq.next_element::<StrictVal<'de>>()? else { return Ok(AttachmentItem(None)); };
                    let mut extra = false;
                    while seq.next_element::<StrictSkip>()?.is_some() { extra = true; }
                    Ok(if extra { AttachmentItem(None) } else { build(name.into_string(), mime.into_string(), blob.into_opt_string(), media.into_opt_string()) })
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<AttachmentItem, A::Error> {
                    let (mut name, mut mime, mut blob, mut media) = (None, None, Some(None), Some(None));
                    while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
                        match &*k {
                            "name" => name = map.next_value::<StrictVal<'de>>()?.into_string(),
                            "mime" => mime = map.next_value::<StrictVal<'de>>()?.into_string(),
                            "blob" => blob = map.next_value::<StrictVal<'de>>()?.into_opt_string(),
                            "media" => media = map.next_value::<StrictVal<'de>>()?.into_opt_string(),
                            _ => { map.next_value::<StrictSkip>()?; }
                        }
                    }
                    Ok(build(name, mime, blob, media))
                }
            }
            d.deserialize_any(V)
        }
    }
    struct LenientAttachments(Vec<OutboxAttachment>);
    strict_seq!('de, LenientAttachments, LenientAttachments(Vec::new()), |seq| {
        let mut list = Vec::new();
        while let Some(AttachmentItem(item)) = seq.next_element::<AttachmentItem>()? {
            if let Some(a) = item { list.push(a); continue; }
            list.clear();
            while seq.next_element::<StrictSkip>()?.is_some() {}
            break;
        }
        Ok(LenientAttachments(list))
    });
    struct OutboxRowWire(Option<OutboxRow>);
    strict_map!('de, OutboxRowWire, OutboxRowWire(None), |map| {
        let mut row = OutboxRow { durable: true, ..OutboxRow::default() };
        while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
            match &*k {
                "server" => row.server = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "id" => row.id = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "seq" => row.seq = map.next_value::<StrictVal<'de>>()?.as_i64().unwrap_or(0),
                "session" => row.session = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "state" => row.state = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "operation_json" => row.operation_json = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "draft_json" => row.draft_json = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "prompt_json" => row.prompt_json = map.next_value::<StrictVal<'de>>()?.into_string(),
                "attachments" => row.attachments = map.next_value::<LenientAttachments>()?.0,
                "paths_json" => row.paths_json = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "inbox" => row.inbox = map.next_value::<StrictVal<'de>>()?.as_bool().unwrap_or(false),
                "why" => row.why = map.next_value::<StrictVal<'de>>()?.into_string().unwrap_or_default(),
                "after_check" => row.after_check = map.next_value::<StrictVal<'de>>()?.into_string(),
                "restored" => row.restored = map.next_value::<StrictVal<'de>>()?.as_bool().unwrap_or(false),
                "durable" => row.durable = map.next_value::<StrictVal<'de>>()?.as_bool().unwrap_or(true),
                "legacy_json" => row.legacy_json = map.next_value::<StrictVal<'de>>()?.into_string(),
                _ => { map.next_value::<StrictSkip>()?; }
            }
        }
        Ok(OutboxRowWire((!row.server.is_empty() && !row.id.is_empty()).then_some(row)))
    });
    serde_json::from_str::<OutboxRowWire>(text).ok()?.0
}

fn key(server: &str, id: &str) -> JsValue {
    JsValue::from_str(&format!("{server}\n{id}"))
}

fn fail_done(done: Option<Done>, msg: impl Into<String>) {
    if let Some(done) = done {
        done(Err(StorageError(msg.into())));
    }
}

fn detach_watched(reqs: Vec<IdbRequest>) {
    for req in reqs {
        req.set_onerror(None);
    }
}

fn fail_write(
    web: &Rc<RefCell<Web>>,
    tx: &IdbTransaction,
    watched: Vec<IdbRequest>,
    err: &JsValue,
    done: Option<Done>,
) {
    detach_watched(watched);
    let (msg, is_quota) = classify_js_error(err);
    let _ = tx.abort();
    note_connection_error(web, &tx.db(), &msg, is_quota);
    crate::note_write(Some((msg.clone(), is_quota)));
    fail_done(done, msg);
}

fn watch_req_or_abort(
    res: Result<IdbRequest, JsValue>,
    tx: &IdbTransaction,
    track: &TxErrTrack,
    fallback: &'static str,
) -> bool {
    match res {
        Ok(req) => {
            track.watch_req(&req, fallback);
            true
        }
        Err(e) => {
            track.set_if_empty(classify_js_error(&e));
            let _ = tx.abort();
            false
        }
    }
}

pub(crate) fn handle_put(web: &Rc<RefCell<Web>>, put: OutboxPut, done: Option<Done>) {
    let Some(tx) = transaction(
        web,
        &["blobs", "outbox", "documents"],
        IdbTransactionMode::Readwrite,
    ) else {
        return fail_done(done, "IndexedDB is unavailable");
    };
    let (Ok(blobs), Ok(rows), Ok(docs)) = (
        tx.object_store("blobs"),
        tx.object_store("outbox"),
        tx.object_store("documents"),
    ) else {
        let _ = tx.abort();
        return fail_done(done, "IndexedDB outbox stores unavailable");
    };
    let track = TxErrTrack::new();
    let mut watched: Vec<IdbRequest> = Vec::new();
    for (k, _) in &put.clear_documents {
        match docs.delete(&JsValue::from_str(k)) {
            Ok(req) => {
                track.watch_req(&req, "IndexedDB draft clear failed");
                watched.push(req);
            }
            Err(e) => return fail_write(web, &tx, watched, &e, done),
        }
    }
    let now = now_ms();
    for (id, data) in &put.blobs {
        match blobs.put_with_key(
            &js_sys::Uint8Array::from(&**data).into(),
            &JsValue::from_str(id),
        ) {
            Ok(req) => {
                track.watch_req(&req, "IndexedDB outbox blob write failed");
                watched.push(req);
            }
            Err(e) => return fail_write(web, &tx, watched, &e, done),
        }
        match blobs.put_with_key(
            &JsValue::from_f64(now as f64),
            &JsValue::from_str(&blob_meta_key(id)),
        ) {
            Ok(req) => {
                track.watch_req(&req, "IndexedDB outbox blob metadata write failed");
                watched.push(req);
            }
            Err(e) => return fail_write(web, &tx, watched, &e, done),
        }
        web.borrow_mut().touched.insert(id.clone(), now);
    }
    let row_key = key(&put.row.server, &put.row.id);
    let is_claim = put.row.state == "sending";
    let claim_server = is_claim.then(|| put.row.server.clone());
    if is_claim {
        let Ok(check_req) = rows.get(&row_key) else {
            detach_watched(watched);
            let _ = tx.abort();
            return fail_done(done, "IndexedDB outbox claim read failed");
        };
        let payload = outbox_json(&put.row);
        let (t, err_ok, err_read) = (tx.clone(), track.clone(), track.clone());
        wire_req(
            &check_req,
            move |existing| {
                let already_claimed = existing
                    .as_string()
                    .as_deref()
                    .and_then(outbox_from)
                    .is_some_and(|r| {
                        matches!(r.state.as_str(), "sending" | "unconfirmed" | "accepted")
                    });
                if already_claimed {
                    err_ok
                        .set_if_empty(("outbox row already claimed by another tab".into(), false));
                    let _ = t.abort();
                    return;
                }
                watch_req_or_abort(
                    rows.put_with_key(&JsValue::from_str(&payload), &row_key),
                    &t,
                    &err_ok,
                    "IndexedDB outbox put failed",
                );
            },
            move |err| err_read.set_if_empty(err),
        );
    } else {
        match rows.put_with_key(&JsValue::from_str(&outbox_json(&put.row)), &row_key) {
            Ok(req) => {
                track.watch_req(&req, "IndexedDB outbox put failed");
                watched.push(req);
            }
            Err(e) => return fail_write(web, &tx, watched, &e, done),
        }
    }
    settle(web, &tx, track, Written::Put(put.row), claim_server, done);
}

pub(crate) fn handle(web: &Rc<RefCell<Web>>, op: OutboxOp, done: Option<Done>) {
    match op {
        OutboxOp::Put(build) => handle_put(web, build(), done),
        OutboxOp::Update { server, id, update } => {
            let Some(tx) = transaction(web, &["outbox"], IdbTransactionMode::Readwrite) else {
                return fail_done(done, "IndexedDB is unavailable");
            };
            let Ok(rows) = tx.object_store("outbox") else {
                let _ = tx.abort();
                return fail_done(done, "IndexedDB outbox store unavailable");
            };
            let Ok(req) = rows.get(&key(&server, &id)) else {
                let _ = tx.abort();
                return fail_done(done, "IndexedDB outbox read failed");
            };
            let track = TxErrTrack::new();
            let is_claim = update.state == "sending";
            let claim_server = is_claim.then(|| server.clone());
            let (u, k, t, err_ok, err_read) = (
                update.clone(),
                key(&server, &id),
                tx.clone(),
                track.clone(),
                track.clone(),
            );
            wire_req(
                &req,
                move |v| match v.as_string().as_deref().and_then(outbox_from) {
                    Some(mut row) => {
                        if is_claim
                            && matches!(row.state.as_str(), "sending" | "unconfirmed" | "accepted")
                        {
                            err_ok.set_if_empty((
                                "outbox row already claimed by another tab".into(),
                                false,
                            ));
                            let _ = t.abort();
                            return;
                        }
                        row.state = u.state;
                        row.why = u.why;
                        row.after_check = u.after_check;
                        row.restored = u.restored;
                        row.operation_json = u.operation_json;
                        watch_req_or_abort(
                            rows.put_with_key(&JsValue::from_str(&outbox_json(&row)), &k),
                            &t,
                            &err_ok,
                            "IndexedDB outbox update failed",
                        );
                    }
                    None => {
                        err_ok.set_if_empty(("outbox row missing".into(), false));
                        let _ = t.abort();
                    }
                },
                move |err| err_read.set_if_empty(err),
            );
            settle(
                web,
                &tx,
                track,
                Written::Update { server, id, update },
                claim_server,
                done,
            );
        }
        OutboxOp::Delete { server, id } => {
            let Some(tx) = transaction(web, &["outbox"], IdbTransactionMode::Readwrite) else {
                return fail_done(done, "IndexedDB is unavailable");
            };
            let Ok(rows) = tx.object_store("outbox") else {
                let _ = tx.abort();
                return fail_done(done, "IndexedDB outbox store unavailable");
            };
            let track = TxErrTrack::new();
            match rows.delete(&key(&server, &id)) {
                Ok(req) => track.watch_req(&req, "IndexedDB outbox delete failed"),
                Err(e) => {
                    let (msg, _) = classify_js_error(&e);
                    let _ = tx.abort();
                    return fail_done(done, msg);
                }
            }
            settle(web, &tx, track, Written::Delete { server, id }, None, done);
        }
        OutboxOp::Read {
            server,
            adopt,
            done,
        } => read(web, server, adopt, done),
    }
}

/// Once `tx` completes: the rows in memory follow, any deferred pump lease releases, then `done`.
fn settle(
    web: &Rc<RefCell<Web>>,
    tx: &IdbTransaction,
    track: TxErrTrack,
    written: Written,
    claim_server: Option<String>,
    done: Option<Done>,
) {
    if let Some(ref srv) = claim_server {
        note_claim_started(srv);
    }
    let cache = web.borrow().cache.clone();
    wire_tx(web, tx, track, "IndexedDB outbox write failed", move |res| {
        if let Some(ref srv) = claim_server {
            note_claim_finished(srv);
        }
        match res {
            Ok(()) => {
                crate::note_write(None);
                super::cached(&mut lock_cache(&cache).outbox, &written);
                if let Some(done) = done {
                    done(Ok(()));
                }
            }
            Err((msg, is_quota)) => {
                if is_quota {
                    crate::note_write(Some((msg.clone(), true)));
                }
                if let Some(done) = done {
                    done(Err(StorageError(msg)));
                }
            }
        }
    });
}

fn read(web: &Rc<RefCell<Web>>, server: String, adopt: Vec<String>, done: super::OutboxRead) {
    let Some(tx) = transaction(web, &["outbox"], IdbTransactionMode::Readwrite) else {
        return done(Err(StorageError("IndexedDB is unavailable".into())));
    };
    let Ok(store) = tx.object_store("outbox") else {
        let _ = tx.abort();
        return done(Err(StorageError("IndexedDB is unavailable".into())));
    };
    let Ok(req) = store.get_all() else {
        let _ = tx.abort();
        return done(Err(StorageError("IndexedDB is unavailable".into())));
    };
    let found: Rc<RefCell<Vec<OutboxRow>>> = Rc::default();
    let into = found.clone();
    let target = server.clone();
    let track = TxErrTrack::new();
    let (t, err_ok, err_read) = (tx.clone(), track.clone(), track.clone());
    wire_req(
        &req,
        move |all| {
            let rows: Vec<OutboxRow> = js_sys::Array::from(&all)
                .iter()
                .filter_map(|v| v.as_string())
                .filter_map(|t| outbox_from(&t))
                .collect();
            let mut mine: HashSet<String> = rows
                .iter()
                .filter(|r| r.server == target)
                .map(|r| r.id.clone())
                .collect();
            for mut row in rows {
                if row.server != target && adopt.contains(&row.server) {
                    let old_key = key(&row.server, &row.id);
                    if mine.insert(row.id.clone()) {
                        row.server.clone_from(&target);
                        let res = store.put_with_key(
                            &JsValue::from_str(&outbox_json(&row)),
                            &key(&target, &row.id),
                        );
                        if !watch_req_or_abort(
                            res,
                            &t,
                            &err_ok,
                            "IndexedDB outbox adopt write failed",
                        ) {
                            return;
                        }
                    }
                    if !watch_req_or_abort(
                        store.delete(&old_key),
                        &t,
                        &err_ok,
                        "IndexedDB outbox adopt delete failed",
                    ) {
                        return;
                    }
                }
                if row.server == target {
                    into.borrow_mut().push(row);
                }
            }
        },
        move |err| err_read.set_if_empty(err),
    );
    let done_web = web.clone();
    wire_tx(web, &tx, track, "IndexedDB outbox read failed", move |result| {
        if let Err((msg, is_quota)) = result {
            if is_quota {
                crate::note_write(Some((msg.clone(), true)));
            }
            return done(Err(StorageError(msg)));
        }
        let mut rows = std::mem::take(&mut *found.borrow_mut());
        rows.sort_unstable_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.id.cmp(&b.id)));
        with_blobs(&done_web, rows, done);
    });
}

fn prompt_blob_ids(prompt: &str) -> Vec<String> {
    if !prompt.contains("blob:") && !prompt.contains("\\u") { return Vec::new(); }
    struct FileUriBlob(Option<String>);
    strict_map!('de, FileUriBlob, FileUriBlob(None), |map| {
        let mut uri = None;
        while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
            if k.as_ref() == "uri" {
                uri = map.next_value::<StrictVal<'de>>()?.as_str().and_then(|s| s.strip_prefix("blob:")).map(str::to_owned);
            } else { map.next_value::<StrictSkip>()?; }
        }
        Ok(FileUriBlob(uri))
    });
    struct PromptFiles(Vec<String>);
    strict_seq!('de, PromptFiles, PromptFiles(Vec::new()), |seq| {
        let mut ids = Vec::new();
        while let Some(FileUriBlob(id)) = seq.next_element::<FileUriBlob>()? { if let Some(id) = id { ids.push(id); } }
        Ok(PromptFiles(ids))
    });
    struct PromptBlobs(Vec<String>);
    strict_map!('de, PromptBlobs, PromptBlobs(Vec::new()), |map| {
        let mut ids = Vec::new();
        while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
            if k.as_ref() == "files" { ids = map.next_value::<PromptFiles>()?.0; } else { map.next_value::<StrictSkip>()?; }
        }
        Ok(PromptBlobs(ids))
    });
    serde_json::from_str::<PromptBlobs>(prompt).map_or_else(|_| Vec::new(), |p| p.0)
}

fn build_outbox_entries(rows: Vec<(OutboxRow, BTreeSet<String>)>, loaded: &HashMap<String, Arc<[u8]>>) -> Vec<OutboxEntry> {
    rows.into_iter().map(|(row, wanted)| {
        let blobs = if loaded.is_empty() {
            Vec::new()
        } else {
            wanted.into_iter().filter_map(|id| loaded.get(&id).map(|data| (id, Arc::clone(data)))).collect()
        };
        OutboxEntry { row, blobs }
    }).collect()
}

fn with_blobs(web: &Rc<RefCell<Web>>, rows: Vec<OutboxRow>, done: super::OutboxRead) {
    let mut ids: Vec<String> = Vec::new();
    let mut indexed: Vec<(OutboxRow, BTreeSet<String>)> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut wanted: BTreeSet<String> = row.attachments.iter().filter_map(|a| a.blob.clone()).collect();
        if let Some(prompt) = row.prompt_json.as_deref() { wanted.extend(prompt_blob_ids(prompt)); }
        ids.extend(wanted.iter().cloned());
        indexed.push((row, wanted));
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() { return done(Ok(build_outbox_entries(indexed, &HashMap::new()))); }
    let Some(tx) = transaction(web, &["blobs"], IdbTransactionMode::Readonly) else {
        return done(Err(StorageError("IndexedDB is unavailable".into())));
    };
    let Ok(store) = tx.object_store("blobs") else {
        let _ = tx.abort();
        return done(Err(StorageError(
            "IndexedDB blobs store unavailable".into(),
        )));
    };
    let loaded: Rc<RefCell<HashMap<String, Arc<[u8]>>>> = Rc::default();
    let track = TxErrTrack::new();
    for id in ids {
        let req = match store.get(&JsValue::from_str(&id)) {
            Ok(req) => req,
            Err(e) => {
                let (msg, _) = classify_js_error(&e);
                let _ = tx.abort();
                return done(Err(StorageError(msg)));
            }
        };
        let into = loaded.clone();
        let err_read = track.clone();
        wire_req(
            &req,
            move |v| {
                if let Some(b) = bytes(&v) {
                    into.borrow_mut().insert(id, Arc::from(b));
                }
            },
            move |err| err_read.set_if_empty(err),
        );
    }
    wire_tx(
        web,
        &tx,
        track,
        "IndexedDB outbox blob read failed",
        move |res| {
            if let Err((msg, _)) = res {
                return done(Err(StorageError(msg)));
            }
            let entries = build_outbox_entries(indexed, &loaded.borrow());
            done(Ok(entries));
        },
    );
}
