//! IndexedDB connection lifecycle, zero-leak request/transaction wiring, isolated batch writes,
//! and single-transaction `Readwrite` atomic `DraftGc` collection for the `wasm32` storage backend.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use rune_core::machine::Attempt;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{IdbDatabase, IdbKeyRange, IdbObjectStore, IdbRequest, IdbTransaction, IdbTransactionMode};

use crate::cache::{Doc, DocsIndex};
use crate::machine::draft_gc::{BLOB_GRACE_MS, DraftGcEvent, extract_doc_blob_refs, extract_outbox_blob_refs};
use crate::machine::write_behind as wb;
use crate::{Cmd, Done, StorageError};

use super::coalesce::{
    DocValue, close_idb_buffers, handle_batch_failure, settle_closed_caches, settle_closed_docs,
    settle_closed_previews, write_caches_batch, write_docs_batch, write_previews_batch,
};
use super::{Web, gc_event, idb_cmd, later, lock_cache, now_ms, offline};

const DB: &str = "opencode-rune-storage";
const STORES: [&str; 5] = ["documents", "blobs", "outbox", "previews", "caches"];
/// Prefix inside `"blobs"` for persisted `touched_at` metadata (never collides with 64-hex SHA-256 IDs).
const BLOB_META_PREFIX: &str = "meta:";
const BLOB_META_UPPER: &str = "meta;";
/// Reserved key prefix inside `"outbox"` for atomic cross-tab fallback leases.
pub(crate) const OUTBOX_LEASE_PREFIX: &str = "__lease__\n";

/// Operations queued while IndexedDB is opening, replayed in FIFO order once `Idb::Open`.
pub(super) enum QueuedIdb {
    Cmd(Cmd),
    Docs(Attempt, IndexMap<String, DocValue>),
    Previews(Attempt, IndexMap<String, Option<(i64, Arc<[u8]>)>>),
    Caches(Attempt, IndexMap<String, Option<(i64, Arc<[u8]>)>>),
}

/// Explicit IndexedDB connection lifecycle state machine.
pub(crate) enum Idb {
    Opening(Vec<QueuedIdb>),
    Open(IdbDatabase),
    /// Another tab requested a version upgrade (`onversionchange`); connection closed cleanly.
    Closing,
    /// Permanently unavailable (Private Browsing, open error, or unexpected `onclose`).
    Failed,
}

enum IdbEvent {
    Opened(IdbDatabase),
    OpenFailed,
    Blocked,
    VersionChange,
    Closed,
}

enum IdbEffect {
    None,
    ReplayOpen(Vec<QueuedIdb>),
    DrainOffline(Vec<QueuedIdb>),
    CloseDb(IdbDatabase),
    MarkUnavailable,
    WarnBlocked,
}

fn step_idb(state: &mut Idb, event: IdbEvent) -> IdbEffect {
    match (std::mem::replace(state, Idb::Failed), event) {
        (Idb::Opening(queued), IdbEvent::Opened(db)) => {
            *state = Idb::Open(db);
            IdbEffect::ReplayOpen(queued)
        }
        (Idb::Opening(queued), IdbEvent::OpenFailed) => {
            *state = Idb::Failed;
            IdbEffect::DrainOffline(queued)
        }
        (Idb::Opening(queued), IdbEvent::Blocked) => {
            *state = Idb::Opening(queued);
            IdbEffect::WarnBlocked
        }
        (Idb::Open(db), IdbEvent::VersionChange) => {
            *state = Idb::Closing;
            IdbEffect::CloseDb(db)
        }
        (Idb::Open(_), IdbEvent::Closed) | (Idb::Closing, IdbEvent::Closed) => {
            *state = Idb::Failed;
            IdbEffect::MarkUnavailable
        }
        (other, _) => {
            *state = other;
            IdbEffect::None
        }
    }
}

fn dispatch_idb(web: &Rc<RefCell<Web>>, event: IdbEvent) {
    let effect = step_idb(&mut web.borrow_mut().idb, event);
    match effect {
        IdbEffect::None => {}
        IdbEffect::WarnBlocked => {
            web_sys::console::warn_1(&"opencode-storage: IndexedDB open blocked by another tab".into());
        }
        IdbEffect::CloseDb(db) => {
            db.close();
            mark_docs_index_ready(web);
            close_idb_buffers(web);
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
        c.docs.retain(|_, v| !matches!(v, Doc::Absent));
        c.docs_index = DocsIndex::Ready;
    }
    for wake in waiters {
        wake();
    }
}

type TxDone = Box<dyn FnOnce(Result<(), (String, bool)>)>;
type TxClosures = Vec<Closure<dyn FnMut(JsValue)>>;
type TxState = (Option<TxDone>, TxClosures);

/// Tracks the first request/transaction error and retains attached request-error closures so
/// `wire_tx` detaches and drops every closure on transaction settlement with zero leaks.
#[derive(Clone, Default)]
pub(crate) struct TxErrTrack {
    first: Rc<RefCell<Option<(String, bool)>>>,
    reqs: Rc<RefCell<Vec<(IdbRequest, Closure<dyn FnMut(JsValue)>)>>>,
}

impl TxErrTrack {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_if_empty(&self, err: (String, bool)) {
        let mut g = self.first.borrow_mut();
        if g.is_none() {
            *g = Some(err);
        }
    }

    pub(crate) fn take(&self) -> Option<(String, bool)> {
        self.first.borrow_mut().take()
    }

    pub(crate) fn watch_req(&self, req: &IdbRequest, fallback: &'static str) {
        let req_c = req.clone();
        let first = self.first.clone();
        let cb = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            req_c.set_onerror(None);
            let mut g = first.borrow_mut();
            if g.is_none() {
                *g = Some(js_error_prop(req_c.as_ref(), fallback));
            }
        });
        req.set_onerror(Some(cb.as_ref().unchecked_ref()));
        self.reqs.borrow_mut().push((req.clone(), cb));
    }

    fn drain_reqs(&self) -> TxClosures {
        let pairs = std::mem::take(&mut *self.reqs.borrow_mut());
        pairs
            .into_iter()
            .map(|(r, c)| {
                r.set_onerror(None);
                c
            })
            .collect()
    }
}

fn settle_tx(tx: &IdbTransaction, state: &Rc<RefCell<TxState>>, track: &TxErrTrack, res: Result<(), (String, bool)>) {
    tx.set_oncomplete(None);
    tx.set_onerror(None);
    tx.set_onabort(None);
    let mut closures = track.drain_reqs();
    let cb = {
        let mut g = state.borrow_mut();
        closures.extend(std::mem::take(&mut g.1));
        g.0.take()
    };
    if let Some(cb) = cb {
        cb(res);
    }
    if !closures.is_empty() {
        later(0, move || drop(closures));
    }
}

/// Wires `oncomplete`, `onerror`, and `onabort` on `tx` without leaking unfired closures.
/// Captures the first error from `track` or `tx.error` and settles `on_done` exactly once.
pub(crate) fn wire_tx(
    tx: &IdbTransaction,
    track: TxErrTrack,
    fallback_msg: &'static str,
    on_done: impl FnOnce(Result<(), (String, bool)>) + 'static,
) {
    let state: Rc<RefCell<TxState>> = Rc::new(RefCell::new((Some(Box::new(on_done)), Vec::with_capacity(3))));
    let (ok_tx, ok_state, ok_track) = (tx.clone(), state.clone(), track.clone());
    let on_complete = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        settle_tx(&ok_tx, &ok_state, &ok_track, Ok(()));
    });
    let (err_tx, err_track) = (tx.clone(), track.clone());
    let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        err_track.set_if_empty(js_error_prop(err_tx.as_ref(), fallback_msg));
    });
    let (ab_tx, ab_state, ab_track) = (tx.clone(), state.clone(), track);
    let on_abort = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        let err = ab_track.take().unwrap_or_else(|| js_error_prop(ab_tx.as_ref(), fallback_msg));
        settle_tx(&ab_tx, &ab_state, &ab_track, Err(err));
    });
    tx.set_oncomplete(Some(on_complete.as_ref().unchecked_ref()));
    tx.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    tx.set_onabort(Some(on_abort.as_ref().unchecked_ref()));
    state.borrow_mut().1.extend([on_complete, on_error, on_abort]);
}

/// Wires a request's `onsuccess` and `onerror` without leaking closures.
pub(crate) fn wire_req(req: &IdbRequest, on_ok: impl FnOnce(JsValue) + 'static, on_err: impl FnOnce((String, bool)) + 'static) {
    type ReqState = (Option<Box<dyn FnOnce(JsValue)>>, Option<Box<dyn FnOnce((String, bool))>>, Vec<Closure<dyn FnMut(JsValue)>>);
    let state: Rc<RefCell<ReqState>> = Rc::new(RefCell::new((Some(Box::new(on_ok)), Some(Box::new(on_err)), Vec::with_capacity(2))));
    let ok_req = req.clone();
    let ok_state = state.clone();
    let cb_ok = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        ok_req.set_onsuccess(None);
        ok_req.set_onerror(None);
        let val = ok_req.result().unwrap_or(JsValue::UNDEFINED);
        let (cb, closures) = {
            let mut g = ok_state.borrow_mut();
            g.1 = None;
            (g.0.take(), std::mem::take(&mut g.2))
        };
        if let Some(cb) = cb {
            cb(val);
        }
        if !closures.is_empty() {
            later(0, move || drop(closures));
        }
    });
    let err_req = req.clone();
    let err_state = state.clone();
    let cb_err = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        err_req.set_onsuccess(None);
        err_req.set_onerror(None);
        let err = js_error_prop(err_req.as_ref(), "IndexedDB request failed");
        let (cb, closures) = {
            let mut g = err_state.borrow_mut();
            g.0 = None;
            (g.1.take(), std::mem::take(&mut g.2))
        };
        if let Some(cb) = cb {
            cb(err);
        }
        if !closures.is_empty() {
            later(0, move || drop(closures));
        }
    });
    req.set_onsuccess(Some(cb_ok.as_ref().unchecked_ref()));
    req.set_onerror(Some(cb_err.as_ref().unchecked_ref()));
    state.borrow_mut().2.extend([cb_ok, cb_err]);
}

pub(crate) fn on_success(req: &IdbRequest, f: impl FnOnce(JsValue) + 'static) {
    wire_req(req, f, |_| {});
}

fn attach_db_lifecycle(web: &Rc<RefCell<Web>>) {
    let db = {
        let w = web.borrow();
        let Idb::Open(db) = &w.idb else { return };
        db.clone()
    };
    let closures: Rc<RefCell<Vec<Closure<dyn FnMut(JsValue)>>>> = Rc::new(RefCell::new(Vec::with_capacity(2)));
    let vc_db = db.clone();
    let vc_web = web.clone();
    let vc_cl = closures.clone();
    let on_vc = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        vc_db.set_onversionchange(None);
        vc_db.set_onclose(None);
        let owned = std::mem::take(&mut *vc_cl.borrow_mut());
        dispatch_idb(&vc_web, IdbEvent::VersionChange);
        if !owned.is_empty() {
            later(0, move || drop(owned));
        }
    });
    let cl_db = db.clone();
    let cl_web = web.clone();
    let cl_cl = closures.clone();
    let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        cl_db.set_onversionchange(None);
        cl_db.set_onclose(None);
        let owned = std::mem::take(&mut *cl_cl.borrow_mut());
        dispatch_idb(&cl_web, IdbEvent::Closed);
        if !owned.is_empty() {
            later(0, move || drop(owned));
        }
    });
    db.set_onversionchange(Some(on_vc.as_ref().unchecked_ref()));
    db.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    closures.borrow_mut().extend([on_vc, on_close]);
}

pub(super) fn open_idb(web: &Rc<RefCell<Web>>) {
    let opening = web_sys::window()
        .and_then(|w| w.indexed_db().ok().flatten())
        .and_then(|factory| factory.open_with_u32(DB, 1).ok());
    let Some(req) = opening else {
        dispatch_idb(web, IdbEvent::OpenFailed);
        return;
    };
    let closures: Rc<RefCell<TxClosures>> = Rc::new(RefCell::new(Vec::with_capacity(4)));
    fn cleanup(req: &web_sys::IdbOpenDbRequest, closures: &Rc<RefCell<TxClosures>>) {
        req.set_onupgradeneeded(None);
        req.set_onblocked(None);
        req.set_onerror(None);
        req.set_onsuccess(None);
        let owned = std::mem::take(&mut *closures.borrow_mut());
        if !owned.is_empty() {
            later(0, move || drop(owned));
        }
    }
    let up_req = req.clone();
    let on_upgrade = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        let Ok(db) = up_req.result().and_then(|r| r.dyn_into::<IdbDatabase>()) else { return };
        for store in STORES {
            if !db.object_store_names().contains(store) {
                db.create_object_store(store).ok();
            }
        }
    });
    let blk_web = web.clone();
    let on_blocked = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        dispatch_idb(&blk_web, IdbEvent::Blocked);
    });
    let err_req = req.clone();
    let err_web = web.clone();
    let err_cl = closures.clone();
    let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        cleanup(&err_req, &err_cl);
        dispatch_idb(&err_web, IdbEvent::OpenFailed);
    });
    let ok_req = req.clone();
    let ok_web = web.clone();
    let ok_cl = closures.clone();
    let on_ok = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        let res = ok_req.result().and_then(|r| r.dyn_into::<IdbDatabase>());
        cleanup(&ok_req, &ok_cl);
        match res {
            Ok(db) => dispatch_idb(&ok_web, IdbEvent::Opened(db)),
            Err(_) => dispatch_idb(&ok_web, IdbEvent::OpenFailed),
        }
    });
    req.set_onupgradeneeded(Some(on_upgrade.as_ref().unchecked_ref()));
    req.set_onblocked(Some(on_blocked.as_ref().unchecked_ref()));
    req.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    req.set_onsuccess(Some(on_ok.as_ref().unchecked_ref()));
    closures.borrow_mut().extend([on_upgrade, on_blocked, on_error, on_ok]);
}

/// The document keys, so a lookup of one that isn't stored answers at once without resurrecting
/// any `Doc::Absent` deletion tombstones recorded while `DocsIndex::Loading`.
fn index_documents(web: &Rc<RefCell<Web>>) {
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
    let w = web.borrow();
    let Idb::Open(db) = &w.idb else { return None };
    let names: js_sys::Array = stores.iter().map(|s| JsValue::from_str(s)).collect();
    db.transaction_with_str_sequence_and_mode(&names, mode).ok()
}

pub(crate) fn store(web: &Rc<RefCell<Web>>, name: &str, mode: IdbTransactionMode) -> Option<IdbObjectStore> {
    let w = web.borrow();
    let Idb::Open(db) = &w.idb else { return None };
    db.transaction_with_str_and_mode(name, mode).ok()?.object_store(name).ok()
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

fn js_error_prop(target: &JsValue, fallback: &str) -> (String, bool) {
    match js_sys::Reflect::get(target, &JsValue::from_str("error")) {
        Ok(err) if !err.is_null() && !err.is_undefined() => classify_js_error(&err),
        _ => (fallback.to_owned(), false),
    }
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
            web_sys::console::warn_1(&format!("opencode-storage: blob {id} enqueue failed: {}", err.0).into());
            crate::note_write(Some(err));
            return;
        }
    };
    let track = TxErrTrack::new();
    track.watch_req(&r1, "IndexedDB blob write failed");
    track.watch_req(&r2, "IndexedDB blob metadata write failed");
    let blob_id = id.to_owned();
    wire_tx(&tx, track, "IndexedDB blob write failed", move |res| match res {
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
pub(super) fn write_batch_isolated(
    web: &Rc<RefCell<Web>>,
    store_name: &'static str,
    mut entries: Vec<(String, Option<JsValue>)>,
    on_done: impl FnOnce(BatchOutcome) + 'static,
) {
    entries.sort_by_key(|(_, v)| u8::from(v.is_some()));
    let Some(tx) = transaction(web, &[store_name], IdbTransactionMode::Readwrite) else {
        on_done(BatchOutcome::Failed("IndexedDB is unavailable".into()));
        return;
    };
    let Ok(s) = tx.object_store(store_name) else {
        let _ = tx.abort();
        on_done(BatchOutcome::Failed("IndexedDB store unavailable".into()));
        return;
    };
    let track = TxErrTrack::new();
    for (k, v) in &entries {
        let key = JsValue::from_str(k);
        let req = match v {
            Some(val) => s.put_with_key(val, &key),
            None => s.delete(&key),
        };
        match req {
            Ok(req) => track.watch_req(&req, "IndexedDB batch item failed"),
            Err(e) => {
                let err = classify_js_error(&e);
                let _ = tx.abort();
                drop(track.drain_reqs());
                handle_batch_failure(web, store_name, err, entries, on_done);
                return;
            }
        }
    }
    let done_web = web.clone();
    wire_tx(&tx, track, "IndexedDB batch write failed", move |res| match res {
        Ok(()) => {
            crate::note_write(None);
            on_done(BatchOutcome::Committed);
        }
        Err(err) => handle_batch_failure(&done_web, store_name, err, entries, on_done),
    });
}

pub(super) fn put(web: &Rc<RefCell<Web>>, name: &str, key: &str, value: Option<&JsValue>, done: Option<Done>) {
    let Some(tx) = transaction(web, &[name], IdbTransactionMode::Readwrite) else {
        if let Some(done) = done {
            done(Err(StorageError("IndexedDB is unavailable".into())));
        }
        return;
    };
    let Ok(s) = tx.object_store(name) else {
        let _ = tx.abort();
        if let Some(done) = done {
            done(Err(StorageError("IndexedDB store unavailable".into())));
        }
        return;
    };
    let req = match value {
        Some(v) => s.put_with_key(v, &JsValue::from_str(key)),
        None => s.delete(&JsValue::from_str(key)),
    };
    let req = match req {
        Ok(r) => r,
        Err(e) => {
            let (msg, _) = classify_js_error(&e);
            let _ = tx.abort();
            if let Some(done) = done {
                done(Err(StorageError(msg)));
            }
            return;
        }
    };
    if let Some(done) = done {
        let track = TxErrTrack::new();
        track.watch_req(&req, "IndexedDB write failed");
        wire_tx(&tx, track, "IndexedDB write failed", move |res| {
            done(res.map_err(|(msg, _)| StorageError(msg)));
        });
    }
}

pub(super) fn get(web: &Rc<RefCell<Web>>, name: &str, key: &str, f: impl FnOnce(JsValue) + 'static) {
    let tx = transaction(web, &[name], IdbTransactionMode::Readonly);
    let req = tx
        .as_ref()
        .and_then(|tx| tx.object_store(name).ok())
        .and_then(|s| s.get(&JsValue::from_str(key)).ok());
    let (Some(tx), Some(req)) = (tx, req) else {
        f(JsValue::UNDEFINED);
        return;
    };
    let val: Rc<RefCell<JsValue>> = Rc::new(RefCell::new(JsValue::UNDEFINED));
    let val_ok = val.clone();
    let track = TxErrTrack::new();
    let err_track = track.clone();
    wire_req(&req, move |v| *val_ok.borrow_mut() = v, move |err| err_track.set_if_empty(err));
    wire_tx(&tx, track, "IndexedDB get failed", move |res| {
        f(if res.is_ok() { std::mem::replace(&mut *val.borrow_mut(), JsValue::UNDEFINED) } else { JsValue::UNDEFINED });
    });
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
    wire_tx(&tx, track, "IndexedDB sweep failed", move |res| match res {
        Ok(()) => {
            done_web.borrow_mut().touched.retain(|_, t| *t >= now_ms() - BLOB_GRACE_MS);
            gc_event(&done_web, DraftGcEvent::CollectSucceeded { attempt, at_ms, oldest_orphan_ms: result_oldest.get() });
        }
        Err((error, _)) => {
            gc_event(&done_web, DraftGcEvent::CollectFailed { attempt, at_ms, error });
        }
    });
}
