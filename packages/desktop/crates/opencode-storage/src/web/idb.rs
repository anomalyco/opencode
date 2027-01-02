//! IndexedDB connection lifecycle, zero-leak request/transaction wiring, isolated batch writes,
//! and single-transaction `Readwrite` atomic `DraftGc` collection for the `wasm32` storage backend.

mod wire;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use rune_core::machine::Attempt;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{IdbDatabase, IdbKeyRange, IdbObjectStore, IdbRequest, IdbTransaction, IdbTransactionMode};

use crate::cache::{Doc, DocsIndex};
use crate::machine::draft_gc::{BLOB_GRACE_MS, DraftGcEvent, extract_doc_blob_refs, extract_outbox_blob_refs};
use crate::machine::write_behind as wb;
use crate::{Cmd, StorageError};

use super::coalesce::{
    DocValue, close_idb_buffers, fail_inflight_idb_buffers, fail_queued_caches, fail_queued_docs,
    fail_queued_previews, handle_batch_failure, settle_closed_caches, settle_closed_docs,
    settle_closed_previews, write_caches_batch, write_docs_batch, write_previews_batch,
};
use super::{Web, gc_event, idb_cmd, lock_cache, now_ms, offline};

pub(crate) use self::wire::TxErrTrack;

const DB: &str = "opencode-rune-storage";
const STORES: [&str; 5] = ["documents", "blobs", "outbox", "previews", "caches"];
/// Prefix inside `"blobs"` for persisted `touched_at` metadata (never collides with 64-hex SHA-256 IDs).
const BLOB_META_PREFIX: &str = "meta:";
const BLOB_META_UPPER: &str = "meta;";
/// Reserved key prefix inside `"outbox"` for atomic cross-tab fallback leases.
pub(crate) const OUTBOX_LEASE_PREFIX: &str = "__lease__\n";

/// Operations queued while IndexedDB is opening, replayed in FIFO order once `Idb::Open`.
pub(crate) enum QueuedIdb {
    Cmd(Cmd),
    Docs(Attempt, IndexMap<String, DocValue>),
    Previews(Attempt, IndexMap<String, Option<(i64, Arc<[u8]>)>>),
    Caches(Attempt, IndexMap<String, Option<(i64, Arc<[u8]>)>>),
}

/// Explicit IndexedDB connection lifecycle state machine.
pub(crate) enum Idb {
    /// Initial open at startup; failure is permanent (for example, Private Browsing) so
    /// write-behind retry timers do not spin.
    Opening(Vec<QueuedIdb>),
    /// Reopening after a previously open connection closed abnormally or failed with a
    /// connection-level error (for example, iOS Safari suspending the tab in the background).
    Reopening(Vec<QueuedIdb>),
    Open(IdbDatabase),
    /// Previously open connection was dropped; reopened lazily on the next operation so retries
    /// follow caller backoff instead of spinning while the tab is still suspended.
    Disconnected,
    /// Another tab requested a version upgrade (`onversionchange`); connection closed cleanly.
    Closing,
    /// Permanently unavailable (initial open error, `VersionError`, or `SecurityError`).
    Failed,
}

pub(super) enum IdbGate<T> {
    Ready(T),
    Queued,
    Closed(T),
}

enum IdbEvent {
    Opened(IdbDatabase),
    OpenFailed { permanent: bool },
    ReopenRequested,
    VersionChange(IdbDatabase),
    Closed(IdbDatabase),
    ConnectionLost(IdbDatabase),
}

enum IdbEffect {
    None,
    StartOpen,
    ReplayOpen(Vec<QueuedIdb>),
    DrainOffline(Vec<QueuedIdb>),
    DrainRetry(Vec<QueuedIdb>),
    CloseDb(IdbDatabase),
    DropDb(IdbDatabase),
    MarkUnavailable,
}

fn step_idb(state: &mut Idb, event: IdbEvent) -> IdbEffect {
    match (std::mem::replace(state, Idb::Failed), event) {
        (Idb::Opening(queued) | Idb::Reopening(queued), IdbEvent::Opened(db)) => {
            *state = Idb::Open(db);
            IdbEffect::ReplayOpen(queued)
        }
        (Idb::Opening(queued), IdbEvent::OpenFailed { .. })
        | (Idb::Reopening(queued), IdbEvent::OpenFailed { permanent: true }) => {
            *state = Idb::Failed;
            IdbEffect::DrainOffline(queued)
        }
        (Idb::Reopening(queued), IdbEvent::OpenFailed { permanent: false }) => {
            *state = Idb::Disconnected;
            IdbEffect::DrainRetry(queued)
        }
        (Idb::Disconnected, IdbEvent::ReopenRequested) => {
            *state = Idb::Reopening(Vec::new());
            IdbEffect::StartOpen
        }
        (Idb::Open(cur), IdbEvent::VersionChange(db)) if cur == db => {
            *state = Idb::Closing;
            IdbEffect::CloseDb(cur)
        }
        (Idb::Open(cur), IdbEvent::Closed(db) | IdbEvent::ConnectionLost(db)) if cur == db => {
            *state = Idb::Disconnected;
            IdbEffect::DropDb(cur)
        }
        (Idb::Closing, IdbEvent::Closed(_)) => {
            *state = Idb::Failed;
            IdbEffect::MarkUnavailable
        }
        (other, _) => {
            *state = other;
            IdbEffect::None
        }
    }
}

/// Checks whether an IndexedDB operation can run now, queueing it while opening or starting a
/// lazy reopen when a previously open connection was dropped.
#[inline]
pub(super) fn gate_op<T>(
    web: &Rc<RefCell<Web>>,
    item: T,
    wrap: impl FnOnce(T) -> QueuedIdb,
) -> IdbGate<T> {
    let effect = {
        let mut w = web.borrow_mut();
        match &mut w.idb {
            Idb::Open(_) => return IdbGate::Ready(item),
            Idb::Opening(q) | Idb::Reopening(q) => {
                q.push(wrap(item));
                IdbEffect::None
            }
            Idb::Disconnected => {
                let effect = step_idb(&mut w.idb, IdbEvent::ReopenRequested);
                if let Idb::Reopening(q) = &mut w.idb {
                    q.push(wrap(item));
                }
                effect
            }
            Idb::Failed | Idb::Closing => return IdbGate::Closed(item),
        }
    };
    run_idb_effect(web, effect);
    IdbGate::Queued
}

fn dispatch_idb(web: &Rc<RefCell<Web>>, event: IdbEvent) {
    let effect = step_idb(&mut web.borrow_mut().idb, event);
    run_idb_effect(web, effect);
}

#[inline(never)]
fn run_idb_effect(web: &Rc<RefCell<Web>>, effect: IdbEffect) {
    match effect {
        IdbEffect::None => {}
        IdbEffect::StartOpen => open_idb(web),
        IdbEffect::CloseDb(db) => {
            wire::detach_db_lifecycle(&db);
            db.close();
            mark_docs_index_ready(web);
            close_idb_buffers(web);
        }
        IdbEffect::DropDb(db) => {
            wire::detach_db_lifecycle(&db);
            db.close();
            web_sys::console::warn_1(
                &"opencode-storage: IndexedDB connection lost; will reopen on next operation".into(),
            );
            fail_inflight_idb_buffers(web);
        }
        IdbEffect::MarkUnavailable => {
            mark_docs_index_ready(web);
            close_idb_buffers(web);
        }
        IdbEffect::DrainOffline(queued) => {
            mark_docs_index_ready(web);
            close_idb_buffers(web);
            for item in queued {
                match item {
                    QueuedIdb::Cmd(cmd) => offline(cmd),
                    QueuedIdb::Docs(attempt, _) => settle_closed_docs(web, attempt),
                    QueuedIdb::Previews(attempt, _) => settle_closed_previews(web, attempt),
                    QueuedIdb::Caches(attempt, _) => settle_closed_caches(web, attempt),
                }
            }
        }
        IdbEffect::DrainRetry(queued) => {
            mark_docs_index_ready(web);
            for item in queued {
                match item {
                    QueuedIdb::Cmd(cmd) => offline(cmd),
                    QueuedIdb::Docs(attempt, _) => fail_queued_docs(web, attempt),
                    QueuedIdb::Previews(attempt, _) => fail_queued_previews(web, attempt),
                    QueuedIdb::Caches(attempt, _) => fail_queued_caches(web, attempt),
                }
            }
        }
        IdbEffect::ReplayOpen(queued) => {
            attach_db_lifecycle(web);
            index_documents(web);
            for item in queued {
                match item {
                    QueuedIdb::Cmd(cmd) => idb_cmd(web, cmd),
                    QueuedIdb::Docs(attempt, batch) => write_docs_batch(web, attempt, batch),
                    QueuedIdb::Previews(attempt, batch) => write_previews_batch(web, attempt, batch),
                    QueuedIdb::Caches(attempt, batch) => write_caches_batch(web, attempt, batch),
                }
            }
        }
    }
}

fn mark_docs_index_ready(web: &Rc<RefCell<Web>>) {
    let (cache, waiters) = {
        let mut w = web.borrow_mut();
        (w.cache.clone(), std::mem::take(&mut w.docs_index_waiters))
    };
    {
        let mut c = lock_cache(&cache);
        if c.docs_index != DocsIndex::Ready {
            c.docs.retain(|_, v| !matches!(v, Doc::Absent));
            c.docs_index = DocsIndex::Ready;
        }
    }
    for wake in waiters {
        wake();
    }
}

/// Wires `oncomplete`, `onerror`, and `onabort` on `tx` without leaking unfired closures.
/// Captures the first error from `track` or `tx.error`, drops the cached connection on
/// connection-level errors, and settles `on_done` exactly once.
#[inline]
pub(crate) fn wire_tx(
    web: &Rc<RefCell<Web>>,
    tx: &IdbTransaction,
    track: TxErrTrack,
    fallback_msg: &'static str,
    on_done: impl FnOnce(Result<(), (String, bool)>) + 'static,
) {
    wire::wire_tx_boxed(web, tx, track, fallback_msg, Box::new(on_done));
}

/// Wires a request's `onsuccess` and `onerror` without leaking closures.
#[inline]
pub(crate) fn wire_req(req: &IdbRequest, on_ok: impl FnOnce(JsValue) + 'static, on_err: impl FnOnce((String, bool)) + 'static) {
    wire::wire_req_boxed(req, Box::new(on_ok), Some(Box::new(on_err)));
}

#[inline]
pub(crate) fn on_success(req: &IdbRequest, f: impl FnOnce(JsValue) + 'static) {
    wire::wire_req_boxed(req, Box::new(f), None);
}

#[inline]
pub(super) fn schedule_once(win: &web_sys::Window, ms: i32, on_fire: &js_sys::Function) {
    wire::schedule_once(win.as_ref(), ms, on_fire);
}

fn attach_db_lifecycle(web: &Rc<RefCell<Web>>) {
    let db = {
        let w = web.borrow();
        let Idb::Open(db) = &w.idb else { return };
        db.clone()
    };
    let end_web = web.clone();
    let end_db = db.clone();
    wire::attach_db_lifecycle(
        &db,
        Box::new(move |version_change| {
            let ev = if version_change {
                IdbEvent::VersionChange(end_db)
            } else {
                IdbEvent::Closed(end_db)
            };
            dispatch_idb(&end_web, ev);
        }),
    );
}

fn is_permanent_open_error(err: &JsValue) -> bool {
    let name = js_sys::Reflect::get(err, &JsValue::from_str("name"))
        .ok()
        .and_then(|v| v.as_string());
    matches!(name.as_deref(), Some("VersionError" | "SecurityError"))
}

pub(super) fn open_idb(web: &Rc<RefCell<Web>>) {
    let Some(factory) = web_sys::window().and_then(|w| w.indexed_db().ok().flatten()) else {
        dispatch_idb(web, IdbEvent::OpenFailed { permanent: true });
        return;
    };
    let req = match factory.open_with_u32(DB, 1) {
        Ok(req) => req,
        Err(e) => {
            dispatch_idb(web, IdbEvent::OpenFailed { permanent: is_permanent_open_error(&e) });
            return;
        }
    };
    let done_web = web.clone();
    wire::attach_open_db(
        &req,
        &STORES,
        Box::new(move |res, permanent| match res.dyn_into::<IdbDatabase>() {
            Ok(db) => dispatch_idb(&done_web, IdbEvent::Opened(db)),
            Err(_) => dispatch_idb(&done_web, IdbEvent::OpenFailed { permanent }),
        }),
    );
}

/// The document keys, so a lookup of one that isn't stored answers at once without resurrecting
/// any `Doc::Absent` deletion tombstones recorded while `DocsIndex::Loading`. Skipped on reopen
/// once `DocsIndex::Ready` so unflushed deletes are never resurrected as `Doc::Stored`.
fn index_documents(web: &Rc<RefCell<Web>>) {
    let cache = web.borrow().cache.clone();
    if lock_cache(&cache).docs_index == DocsIndex::Ready {
        return;
    }
    let Some(store) = store(web, "documents", IdbTransactionMode::Readonly) else {
        mark_docs_index_ready(web);
        return;
    };
    let Ok(req) = store.get_all_keys() else {
        mark_docs_index_ready(web);
        return;
    };
    let ok_web = web.clone();
    let err_web = web.clone();
    wire_req(
        &req,
        move |keys| {
            let cache = ok_web.borrow().cache.clone();
            {
                let mut c = lock_cache(&cache);
                if c.docs_index == DocsIndex::Ready {
                    return;
                }
                for k in js_sys::Array::from(&keys).iter().filter_map(|k| k.as_string()) {
                    c.docs.entry(k).or_insert(Doc::Stored);
                }
            }
            mark_docs_index_ready(&ok_web);
        },
        move |_| mark_docs_index_ready(&err_web),
    );
}

pub(crate) fn bytes(v: &JsValue) -> Option<Vec<u8>> {
    v.dyn_ref::<js_sys::Uint8Array>().map(js_sys::Uint8Array::to_vec)
}

pub(crate) fn transaction(web: &Rc<RefCell<Web>>, stores: &[&str], mode: IdbTransactionMode) -> Option<IdbTransaction> {
    let (db, reopen) = {
        let w = web.borrow();
        match &w.idb {
            Idb::Open(db) => (Some(db.clone()), false),
            Idb::Disconnected => (None, true),
            Idb::Opening(_) | Idb::Reopening(_) | Idb::Closing | Idb::Failed => (None, false),
        }
    };
    let Some(db) = db else {
        if reopen {
            dispatch_idb(web, IdbEvent::ReopenRequested);
        }
        return None;
    };
    let res = if let [only] = stores {
        db.transaction_with_str_and_mode(only, mode)
    } else {
        let names: js_sys::Array = stores.iter().map(|s| JsValue::from_str(s)).collect();
        db.transaction_with_str_sequence_and_mode(&names, mode)
    };
    match res {
        Ok(tx) => Some(tx),
        Err(e) => {
            let (msg, is_quota) = classify_js_error(&e);
            note_connection_error(web, &db, &msg, is_quota);
            None
        }
    }
}

pub(crate) fn store(web: &Rc<RefCell<Web>>, name: &str, mode: IdbTransactionMode) -> Option<IdbObjectStore> {
    transaction(web, &[name], mode)?.object_store(name).ok()
}

/// Drops `db` when a classified IndexedDB error indicates a closed or wedged backing connection
/// (for example, iOS Safari/WebKit aborting transactions after suspending a backgrounded tab).
#[cold]
#[inline(never)]
pub(crate) fn note_connection_error(web: &Rc<RefCell<Web>>, db: &IdbDatabase, msg: &str, is_quota: bool) {
    if is_quota {
        return;
    }
    let name = msg.split_once(':').map_or(msg, |(n, _)| n);
    if matches!(name, "InvalidStateError" | "UnknownError" | "AbortError" | "TransactionInactiveError") {
        dispatch_idb(web, IdbEvent::ConnectionLost(db.clone()));
    }
}

/// Inspects a JS error value (such as `localStorage` exception or `IdbTransaction.error`) and
/// returns `(message, is_quota_exceeded)`.
pub(crate) fn classify_js_error(err: &JsValue) -> (String, bool) {
    let prop = |k: &str| js_sys::Reflect::get(err, &JsValue::from_str(k)).ok().and_then(|v| v.as_string()).unwrap_or_default();
    let (name, message) = (prop("name"), prop("message"));
    let raw = match (name.is_empty(), message.is_empty()) {
        (false, false) => format!("{name}: {message}"),
        (false, true) => name.clone(),
        (true, false) => message,
        (true, true) => format!("{err:?}"),
    };
    let is_quota = name == "QuotaExceededError"
        || name == "NS_ERROR_DOM_QUOTA_REACHED"
        || raw.to_ascii_lowercase().contains("quota");
    (raw, is_quota)
}

pub(crate) fn blob_meta_key(id: &str) -> String {
    [BLOB_META_PREFIX, id].concat()
}

/// Atomically stores a binary blob and its persisted `touched_at` metadata in one `"blobs"` tx.
/// Aborts and reports `note_write` if either request fails synchronously or asynchronously.
pub(super) fn put_blob_with_meta(web: &Rc<RefCell<Web>>, id: &str, data: &[u8], now: i64) {
    let Some(tx) = transaction(web, &["blobs"], IdbTransactionMode::Readwrite) else {
        crate::note_write(Some(("IndexedDB is unavailable".into(), false)));
        return;
    };
    let Ok(blobs) = tx.object_store("blobs") else {
        let _ = tx.abort();
        crate::note_write(Some(("IndexedDB blobs store unavailable".into(), false)));
        return;
    };
    let (r1, r2) = match (
        blobs.put_with_key(&js_sys::Uint8Array::from(data).into(), &JsValue::from_str(id)),
        blobs.put_with_key(&JsValue::from_f64(now as f64), &JsValue::from_str(&blob_meta_key(id))),
    ) {
        (Ok(r1), Ok(r2)) => (r1, r2),
        (Err(e), _) | (_, Err(e)) => {
            let err = classify_js_error(&e);
            let _ = tx.abort();
            note_connection_error(web, &tx.db(), &err.0, err.1);
            web_sys::console::warn_1(&format!("opencode-storage: blob {id} enqueue failed: {}", err.0).into());
            crate::note_write(Some(err));
            return;
        }
    };
    let track = TxErrTrack::new();
    track.watch_req(&r1, "IndexedDB blob write failed");
    track.watch_req(&r2, "IndexedDB blob metadata write failed");
    let blob_id = id.to_owned();
    wire_tx(web, &tx, track, "IndexedDB blob write failed", move |res| match res {
        Ok(()) => crate::note_write(None),
        Err((msg, is_quota)) => {
            web_sys::console::warn_1(&format!("opencode-storage: blob {blob_id} write failed: {msg}").into());
            crate::note_write(Some((msg, is_quota)));
        }
    });
}

/// Outcome of an isolated IndexedDB batch write.
pub(super) enum BatchOutcome {
    Committed,
    IsolatedQuota { committed: HashSet<String> },
    Failed(String),
}

/// Writes `entries` to `store_name` in one `Readwrite` transaction (deletes first). Captures
/// synchronous enqueue errors and the first failing request error so `QuotaExceededError` is
/// isolated per key without looping `WriteBehind`.
#[inline]
pub(super) fn write_batch_isolated(
    web: &Rc<RefCell<Web>>,
    store_name: &'static str,
    mut entries: Vec<(String, Option<JsValue>)>,
    on_done: impl FnOnce(BatchOutcome) + 'static,
) {
    let (tx, track) = match wire::start_batch(web, store_name, &mut entries) {
        wire::BatchStart::Ready(tx, track) => (tx, track),
        wire::BatchStart::Failed(msg) => {
            on_done(BatchOutcome::Failed(msg.into()));
            return;
        }
        wire::BatchStart::EnqueueErr(err) => {
            handle_batch_failure(web, store_name, err, entries, on_done);
            return;
        }
    };
    let done_web = web.clone();
    let tx_db = tx.db();
    wire_tx(web, &tx, track, "IndexedDB batch write failed", move |res| {
        let superseded = match &done_web.borrow().idb {
            Idb::Open(cur) => *cur != tx_db,
            Idb::Reopening(_) => true,
            _ => false,
        };
        match res {
            Ok(()) => {
                if !superseded {
                    crate::note_write(None);
                }
                on_done(BatchOutcome::Committed);
            }
            Err((msg, _)) if superseded => on_done(BatchOutcome::Failed(msg)),
            Err(err) => handle_batch_failure(&done_web, store_name, err, entries, on_done),
        }
    });
}

#[inline]
pub(super) fn put(
    web: &Rc<RefCell<Web>>,
    name: &str,
    key: &str,
    value: Option<&JsValue>,
    done: impl FnOnce(Result<(), StorageError>) + 'static,
) {
    match wire::start_put(web, name, key, value) {
        Ok((tx, track)) => wire_tx(web, &tx, track, "IndexedDB write failed", move |res| done(res.map_err(|(msg, _)| StorageError(msg)))),
        Err(err) => done(Err(err)),
    }
}

#[inline]
pub(super) fn get(web: &Rc<RefCell<Web>>, name: &str, key: &str, f: impl FnOnce(JsValue) + 'static) {
    wire::get_boxed(web, name, key, Box::new(f));
}

#[inline]
pub(super) fn get_batch(
    web: &Rc<RefCell<Web>>,
    name: &str,
    keys: Vec<String>,
    f: impl FnOnce(Vec<String>, Option<js_sys::Array>) + 'static,
) {
    wire::get_batch_boxed(web, name, keys, Box::new(f));
}

#[derive(Default)]
struct CollectSnap {
    refs: HashSet<String>,
    blob_ids: Vec<String>,
    meta_keys: Vec<String>,
    meta_vals: Vec<i64>,
}

/// Single-transaction atomic `Readwrite` `DraftGc::collect()` spanning `["documents", "outbox",
/// "blobs"]`: extracts blob references per row into a `HashSet`, samples buffered in-memory doc
/// references at delete time, enqueues stale blob deletes on the SAME transaction, and reports
/// `DraftGcEvent::CollectSucceeded` only after `tx.oncomplete`.
pub(super) fn collect(web: &Rc<RefCell<Web>>, attempt: Attempt, at_ms: i64, before_ms: i64) {
    let Some(tx) = transaction(web, &["documents", "outbox", "blobs"], IdbTransactionMode::Readwrite) else {
        gc_event(web, DraftGcEvent::CollectFailed { attempt, at_ms, error: "IndexedDB is unavailable".into() });
        return;
    };
    let setup = (|| -> Option<(IdbObjectStore, IdbRequest, IdbRequest, IdbRequest, IdbRequest, IdbRequest)> {
        let docs = tx.object_store("documents").ok()?.get_all().ok()?;
        let outbox = tx.object_store("outbox").ok()?.get_all().ok()?;
        let blobs = tx.object_store("blobs").ok()?;
        let all_keys = blobs.get_all_keys().ok()?;
        let range = IdbKeyRange::bound_with_lower_open_and_upper_open(
            &JsValue::from_str(BLOB_META_PREFIX),
            &JsValue::from_str(BLOB_META_UPPER),
            false,
            true,
        )
        .ok()?;
        let meta_keys = blobs.get_all_keys_with_key(range.as_ref()).ok()?;
        let meta_vals = blobs.get_all_with_key(range.as_ref()).ok()?;
        Some((blobs, docs, outbox, all_keys, meta_keys, meta_vals))
    })();
    let Some((blobs_store, docs_req, outbox_req, all_keys_req, meta_keys_req, meta_vals_req)) = setup else {
        let _ = tx.abort();
        gc_event(web, DraftGcEvent::CollectFailed { attempt, at_ms, error: "IndexedDB sweep setup failed".into() });
        return;
    };
    let snap = Rc::new(RefCell::new(CollectSnap::default()));
    let result_oldest: Rc<Cell<Option<i64>>> = Rc::new(Cell::new(None));
    let track = TxErrTrack::new();
    for r in [&docs_req, &outbox_req, &all_keys_req, &meta_keys_req, &meta_vals_req] {
        track.watch_req(r, "IndexedDB sweep read failed");
    }

    let s_docs = snap.clone();
    on_success(&docs_req, move |all| {
        let mut g = s_docs.borrow_mut();
        for row in js_sys::Array::from(&all).iter().filter_map(|v| v.as_string()) {
            extract_doc_blob_refs(&row, &mut g.refs);
        }
    });
    let s_outbox = snap.clone();
    on_success(&outbox_req, move |all| {
        let mut g = s_outbox.borrow_mut();
        for row in js_sys::Array::from(&all).iter().filter_map(|v| v.as_string()) {
            extract_outbox_blob_refs(&row, &mut g.refs);
        }
    });
    let s_keys = snap.clone();
    on_success(&all_keys_req, move |keys| {
        let mut g = s_keys.borrow_mut();
        for k in js_sys::Array::from(&keys).iter().filter_map(|k| k.as_string()) {
            if !k.starts_with(BLOB_META_PREFIX) {
                g.blob_ids.push(k);
            }
        }
    });
    let s_mkeys = snap.clone();
    on_success(&meta_keys_req, move |keys| {
        let mut g = s_mkeys.borrow_mut();
        g.meta_keys = js_sys::Array::from(&keys).iter().filter_map(|k| k.as_string()).collect();
    });
    // Last request in FIFO transaction order: sample buffered in-memory docs right here at delete
    // time and enqueue deletes on this SAME `Readwrite` transaction.
    let del_web = web.clone();
    let del_tx = tx.clone();
    let del_oldest = result_oldest.clone();
    let del_track = track.clone();
    on_success(&meta_vals_req, move |vals| {
        let mut s = std::mem::take(&mut *snap.borrow_mut());
        s.meta_vals = js_sys::Array::from(&vals).iter().map(|v| v.as_f64().unwrap_or(0.0) as i64).collect();
        // Sample any unflushed/in-flight coalesced documents right before deleting.
        wb::visit_values(&del_web.borrow().docs, |(val, _)| {
            if let Some(text) = val {
                extract_doc_blob_refs(text, &mut s.refs);
            }
        });
        let blob_set: HashSet<&str> = s.blob_ids.iter().map(String::as_str).collect();
        let mut persisted_touched: HashMap<String, i64> = HashMap::with_capacity(s.meta_keys.len());
        let mut orphan_meta: Vec<String> = Vec::new();
        for (mk, ts) in s.meta_keys.into_iter().zip(s.meta_vals) {
            if let Some(id) = mk.strip_prefix(BLOB_META_PREFIX) {
                if blob_set.contains(id) {
                    persisted_touched.insert(id.to_owned(), ts);
                } else {
                    orphan_meta.push(mk);
                }
            }
        }
        let (stale, oldest) = {
            let w = del_web.borrow();
            let mut oldest: Option<i64> = None;
            let mut stale: Vec<String> = Vec::new();
            for id in &s.blob_ids {
                if s.refs.contains(id) {
                    continue;
                }
                let touched_at = match (persisted_touched.get(id).copied(), w.touched.get(id).copied()) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                match touched_at {
                    Some(t) if t >= before_ms => {
                        oldest = Some(oldest.map_or(t, |o| o.min(t)));
                    }
                    _ => stale.push(id.clone()),
                }
            }
            (stale, oldest)
        };
        del_oldest.set(oldest);
        let del_keys = stale.iter().flat_map(|id| [id.clone(), blob_meta_key(id)]).chain(orphan_meta);
        for key in del_keys {
            if let Err(e) = blobs_store.delete(&JsValue::from_str(&key)) {
                del_track.set_if_empty(classify_js_error(&e));
                let _ = del_tx.abort();
                return;
            }
        }
    });

    let done_web = web.clone();
    wire_tx(web, &tx, track, "IndexedDB sweep failed", move |res| match res {
        Ok(()) => {
            done_web.borrow_mut().touched.retain(|_, t| *t >= now_ms() - BLOB_GRACE_MS);
            gc_event(&done_web, DraftGcEvent::CollectSucceeded { attempt, at_ms, oldest_orphan_ms: result_oldest.get() });
        }
        Err((error, _)) => {
            gc_event(&done_web, DraftGcEvent::CollectFailed { attempt, at_ms, error });
        }
    });
}
