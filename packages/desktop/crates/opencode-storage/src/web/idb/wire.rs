//! Non-generic IndexedDB request/transaction wiring, deferred closure cleanup, and
//! transaction setup helpers outlined from `web::idb`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{IdbRequest, IdbTransaction, IdbTransactionMode};

use crate::StorageError;

use super::super::{Web, later};

pub(super) type TxDone = Box<dyn FnOnce(Result<(), (String, bool)>)>;
pub(super) type ReqOk = Box<dyn FnOnce(JsValue)>;
pub(super) type ReqErr = Box<dyn FnOnce((String, bool))>;
pub(super) type TxClosures = Vec<Closure<dyn FnMut(JsValue)>>;
type TxState = (Option<TxDone>, TxClosures);
type ReqState = (Option<ReqOk>, Option<ReqErr>, TxClosures);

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

fn js_error_prop(target: &JsValue, fallback: &str) -> (String, bool) {
    match js_sys::Reflect::get(target, &JsValue::from_str("error")) {
        Ok(err) if !err.is_null() && !err.is_undefined() => super::classify_js_error(&err),
        _ => (fallback.to_owned(), false),
    }
}

/// Drops detached `wasm_bindgen` closures on a subsequent macrotask so a handler never frees
/// itself while still executing on the stack.
#[inline(never)]
pub(super) fn drop_closures_later(closures: TxClosures) {
    if !closures.is_empty() {
        later(0, move || drop(closures));
    }
}

fn settle_tx(
    tx: &IdbTransaction,
    state: &Rc<RefCell<TxState>>,
    track: &TxErrTrack,
    res: Result<(), (String, bool)>,
) {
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
    drop_closures_later(closures);
}

#[inline(never)]
pub(super) fn wire_tx_boxed(
    tx: &IdbTransaction,
    track: TxErrTrack,
    fallback_msg: &'static str,
    on_done: TxDone,
) {
    let state: Rc<RefCell<TxState>> = Rc::new(RefCell::new((Some(on_done), Vec::with_capacity(3))));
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

#[inline(never)]
pub(super) fn wire_req_boxed(req: &IdbRequest, on_ok: ReqOk, on_err: Option<ReqErr>) {
    let state: Rc<RefCell<ReqState>> =
        Rc::new(RefCell::new((Some(on_ok), on_err, Vec::with_capacity(2))));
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
        drop_closures_later(closures);
    });
    let err_req = req.clone();
    let err_state = state.clone();
    let cb_err = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        err_req.set_onsuccess(None);
        err_req.set_onerror(None);
        let (cb, closures) = {
            let mut g = err_state.borrow_mut();
            g.0 = None;
            (g.1.take(), std::mem::take(&mut g.2))
        };
        if let Some(cb) = cb {
            cb(js_error_prop(err_req.as_ref(), "IndexedDB request failed"));
        }
        drop_closures_later(closures);
    });
    req.set_onsuccess(Some(cb_ok.as_ref().unchecked_ref()));
    req.set_onerror(Some(cb_err.as_ref().unchecked_ref()));
    state.borrow_mut().2.extend([cb_ok, cb_err]);
}

pub(super) enum BatchStart {
    Ready(IdbTransaction, TxErrTrack),
    Failed(&'static str),
    EnqueueErr((String, bool)),
}

#[inline(never)]
pub(super) fn start_batch(
    web: &Rc<RefCell<Web>>,
    store_name: &str,
    entries: &mut [(String, Option<JsValue>)],
) -> BatchStart {
    entries.sort_by_key(|(_, v)| u8::from(v.is_some()));
    let Some(tx) = super::transaction(web, &[store_name], IdbTransactionMode::Readwrite) else {
        return BatchStart::Failed("IndexedDB is unavailable");
    };
    let Ok(s) = tx.object_store(store_name) else {
        drop(tx.abort());
        return BatchStart::Failed("IndexedDB store unavailable");
    };
    let track = TxErrTrack::new();
    for (k, v) in &*entries {
        let key = JsValue::from_str(k);
        let req = match v {
            Some(val) => s.put_with_key(val, &key),
            None => s.delete(&key),
        };
        match req {
            Ok(req) => track.watch_req(&req, "IndexedDB batch item failed"),
            Err(e) => {
                let err = super::classify_js_error(&e);
                drop(tx.abort());
                drop(track.drain_reqs());
                return BatchStart::EnqueueErr(err);
            }
        }
    }
    BatchStart::Ready(tx, track)
}

#[inline(never)]
pub(super) fn start_put(
    web: &Rc<RefCell<Web>>,
    name: &str,
    key: &str,
    value: Option<&JsValue>,
) -> Result<(IdbTransaction, TxErrTrack), StorageError> {
    let Some(tx) = super::transaction(web, &[name], IdbTransactionMode::Readwrite) else {
        return Err(StorageError("IndexedDB is unavailable".into()));
    };
    let Ok(s) = tx.object_store(name) else {
        drop(tx.abort());
        return Err(StorageError("IndexedDB store unavailable".into()));
    };
    let key = JsValue::from_str(key);
    let req = match value {
        Some(v) => s.put_with_key(v, &key),
        None => s.delete(&key),
    };
    let req = match req {
        Ok(r) => r,
        Err(e) => {
            let (msg, _) = super::classify_js_error(&e);
            drop(tx.abort());
            return Err(StorageError(msg));
        }
    };
    let track = TxErrTrack::new();
    track.watch_req(&req, "IndexedDB write failed");
    Ok((tx, track))
}

#[inline(never)]
pub(super) fn start_get(
    web: &Rc<RefCell<Web>>,
    name: &str,
    key: &str,
) -> Option<(IdbTransaction, TxErrTrack, Rc<RefCell<JsValue>>)> {
    let tx = super::transaction(web, &[name], IdbTransactionMode::Readonly)?;
    let req = tx.object_store(name).ok()?.get(&JsValue::from_str(key)).ok()?;
    let val = Rc::new(RefCell::new(JsValue::UNDEFINED));
    let val_ok = val.clone();
    let track = TxErrTrack::new();
    let err_track = track.clone();
    wire_req_boxed(
        &req,
        Box::new(move |v: JsValue| *val_ok.borrow_mut() = v),
        Some(Box::new(move |err: (String, bool)| err_track.set_if_empty(err))),
    );
    Some((tx, track, val))
}

#[inline(never)]
pub(super) fn take_get_result(ok: bool, val: &RefCell<JsValue>) -> JsValue {
    if ok {
        std::mem::replace(&mut *val.borrow_mut(), JsValue::UNDEFINED)
    } else {
        JsValue::UNDEFINED
    }
}
