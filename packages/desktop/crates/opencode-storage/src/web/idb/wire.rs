//! Non-generic IndexedDB request/transaction wiring and transaction setup helpers outlined from
//! `web::idb`. Event dispatch runs in a compact `inline_js` bridge so each operation crosses Wasm
//! with a single self-freeing `Closure::once_into_js` and no deferred `setTimeout(0)` drop task.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{IdbDatabase, IdbOpenDbRequest, IdbRequest, IdbTransaction, IdbTransactionMode};

use crate::StorageError;

use super::super::Web;

pub(super) type TxDone = Box<dyn FnOnce(Result<(), (String, bool)>)>;
pub(super) type ReqOk = Box<dyn FnOnce(JsValue)>;
pub(super) type ReqErr = Box<dyn FnOnce((String, bool))>;
pub(super) type OpenDbDone = Box<dyn FnOnce(JsValue, bool)>;
pub(super) type BatchGetDone = Box<dyn FnOnce(Vec<String>, Option<js_sys::Array>)>;

#[wasm_bindgen(inline_js = r#"
function reqError(req, ev) {
  try {
    return req.error ?? ev?.target?.error ?? null;
  } catch {
    return ev?.target?.error ?? null;
  }
}

export function scheduleOnce(win, ms, onFire) {
  try {
    win.setTimeout(() => onFire(true), ms);
  } catch {
    onFire(false);
  }
}

export function newErrSlot() {
  return { has: false, err: null, fallback: null, reqs: [] };
}

export function slotHasError(state) {
  return !!state.has;
}

export function takeSlotError(state) {
  if (!state.has) return undefined;
  const pair = [state.err, state.fallback];
  state.has = false;
  state.err = null;
  state.fallback = null;
  return pair;
}

export function clearReqs(state) {
  for (let i = 0; i < state.reqs.length; i++) {
    state.reqs[i].onerror = null;
  }
  state.reqs.length = 0;
}

export function watchReq(state, req, fallback) {
  state.reqs.push(req);
  req.onerror = (ev) => {
    req.onerror = null;
    const e = reqError(req, ev);
    if (!state.has || (state.err?.name === 'AbortError' && e && e.name !== 'AbortError')) {
      state.has = true;
      state.err = e;
      state.fallback = fallback;
    }
  };
}

export function attachTx(tx, slot, onDone) {
  let settled = false;
  let hasErr = false;
  let firstErr = null;
  const cleanup = () => {
    tx.oncomplete = null;
    tx.onerror = null;
    tx.onabort = null;
    if (slot) {
      slot.has = false;
      slot.err = null;
      slot.fallback = null;
      clearReqs(slot);
    }
  };
  tx.oncomplete = () => {
    if (settled) return;
    settled = true;
    cleanup();
    onDone(true, undefined, undefined);
  };
  tx.onerror = (ev) => {
    const e = ev?.target?.error ?? tx.error ?? null;
    if (slot) {
      if (!slot.has) {
        slot.has = true;
        slot.err = e;
      }
    } else if (!hasErr) {
      hasErr = true;
      firstErr = e;
    }
  };
  tx.onabort = () => {
    if (settled) return;
    settled = true;
    const captured = slot && slot.has ? slot.err : (hasErr ? firstErr : null);
    const txErr = tx.error ?? null;
    // Aborting a transaction fires AbortError on pending requests before tx.onabort;
    // prefer a more specific tx.error (such as UnknownError or QuotaExceededError).
    const err = (!captured || (captured.name === 'AbortError' && txErr && txErr.name !== 'AbortError'))
      ? (txErr ?? captured)
      : captured;
    const fb = slot && slot.has ? slot.fallback : null;
    cleanup();
    onDone(false, err, fb);
  };
}

export function attachReq(req, onDone) {
  let settled = false;
  const finish = (ok, payload) => {
    if (settled) return;
    settled = true;
    req.onsuccess = null;
    req.onerror = null;
    onDone(ok, payload);
  };
  req.onsuccess = () => {
    let val;
    try {
      val = req.result;
    } catch {
      val = undefined;
    }
    finish(true, val);
  };
  req.onerror = (ev) => finish(false, reqError(req, ev));
}

export function attachGet(tx, req, onDone) {
  let settled = false;
  let val = undefined;
  const finish = (ok) => {
    if (settled) return;
    settled = true;
    req.onsuccess = null;
    req.onerror = null;
    tx.oncomplete = null;
    tx.onerror = null;
    tx.onabort = null;
    onDone(ok ? val : undefined);
  };
  req.onsuccess = () => {
    req.onsuccess = null;
    req.onerror = null;
    try {
      val = req.result;
    } catch {
      val = undefined;
    }
  };
  req.onerror = () => {
    req.onsuccess = null;
    req.onerror = null;
  };
  tx.oncomplete = () => finish(true);
  tx.onabort = () => finish(false);
}

export function attachGetMany(tx, reqs, onDone) {
  let settled = false;
  const len = reqs.length;
  const vals = new Array(len).fill(undefined);
  const finish = (ok) => {
    if (settled) return;
    settled = true;
    for (let i = 0; i < len; i++) {
      reqs[i].onsuccess = null;
      reqs[i].onerror = null;
    }
    tx.oncomplete = null;
    tx.onerror = null;
    tx.onabort = null;
    onDone(ok ? vals : undefined);
  };
  for (let i = 0; i < len; i++) {
    const req = reqs[i];
    req.onsuccess = () => {
      req.onsuccess = null;
      req.onerror = null;
      try {
        vals[i] = req.result;
      } catch {
        vals[i] = undefined;
      }
    };
    req.onerror = () => {
      req.onsuccess = null;
      req.onerror = null;
    };
  }
  tx.oncomplete = () => finish(true);
  tx.onabort = () => finish(false);
}

export function attachDbLifecycle(db, onEnd) {
  let settled = false;
  const finish = (versionChange) => {
    if (settled) return;
    settled = true;
    db.onversionchange = null;
    db.onclose = null;
    onEnd(versionChange);
  };
  db.onversionchange = () => finish(true);
  db.onclose = () => finish(false);
}

export function detachDbLifecycle(db) {
  const onClose = db.onclose;
  db.onversionchange = null;
  db.onclose = null;
  // Release the one-shot Wasm closure when closing a handle ourselves; the state machine has
  // already moved off this handle, so the fenced callback is a no-op.
  if (typeof onClose === 'function') {
    onClose();
  }
}

export function attachOpenDb(req, stores, onDone) {
  let settled = false;
  const finish = (db, permanent) => {
    if (settled) return;
    settled = true;
    req.onupgradeneeded = null;
    req.onblocked = null;
    req.onerror = null;
    req.onsuccess = null;
    onDone(db, permanent);
  };
  req.onupgradeneeded = () => {
    try {
      const db = req.result;
      if (!db) return;
      for (let i = 0; i < stores.length; i++) {
        const name = stores[i];
        if (!db.objectStoreNames.contains(name)) {
          try {
            db.createObjectStore(name);
          } catch {}
        }
      }
    } catch {}
  };
  req.onblocked = () => {
    if (!settled) {
      console.warn('opencode-storage: IndexedDB open blocked by another tab');
    }
  };
  req.onerror = (ev) => {
    const name = reqError(req, ev)?.name;
    finish(undefined, name === 'VersionError' || name === 'SecurityError');
  };
  req.onsuccess = () => {
    let db;
    try {
      db = req.result;
    } catch {
      db = undefined;
    }
    finish(db, false);
  };
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = scheduleOnce)]
    fn schedule_once_js(win: &JsValue, ms: i32, on_fire: &js_sys::Function);
    #[wasm_bindgen(js_name = newErrSlot)]
    fn new_err_slot() -> JsValue;
    #[wasm_bindgen(js_name = slotHasError)]
    fn slot_has_error(state: &JsValue) -> bool;
    #[wasm_bindgen(js_name = takeSlotError)]
    fn take_slot_error(state: &JsValue) -> JsValue;
    #[wasm_bindgen(js_name = clearReqs)]
    fn clear_reqs_js(state: &JsValue);
    #[wasm_bindgen(js_name = watchReq)]
    fn watch_req_js(state: &JsValue, req: &JsValue, fallback: &str);
    #[wasm_bindgen(js_name = attachTx)]
    fn attach_tx(tx: &JsValue, slot: &JsValue, on_done: &js_sys::Function);
    #[wasm_bindgen(js_name = attachReq)]
    fn attach_req(req: &JsValue, on_done: &js_sys::Function);
    #[wasm_bindgen(js_name = attachGet)]
    fn attach_get(tx: &JsValue, req: &JsValue, on_done: &js_sys::Function);
    #[wasm_bindgen(js_name = attachGetMany)]
    fn attach_get_many(tx: &JsValue, reqs: &JsValue, on_done: &js_sys::Function);
    #[wasm_bindgen(js_name = attachDbLifecycle)]
    fn attach_db_lifecycle_js(db: &JsValue, on_end: &js_sys::Function);
    #[wasm_bindgen(js_name = detachDbLifecycle)]
    fn detach_db_lifecycle_js(db: &JsValue);
    #[wasm_bindgen(js_name = attachOpenDb)]
    fn attach_open_db_js(req: &JsValue, stores: &JsValue, on_done: &js_sys::Function);
}

#[inline(never)]
pub(super) fn schedule_once(win: &JsValue, ms: i32, on_fire: &js_sys::Function) {
    schedule_once_js(win, ms, on_fire);
}

/// Tracks the first request/transaction error using a JS-only request listener slot (zero Wasm
/// closures per watched request) so `wire_tx` detaches every handler on settlement with zero leaks.
#[derive(Clone, Default)]
pub(crate) struct TxErrTrack {
    first: Rc<RefCell<Option<(String, bool)>>>,
    js: Rc<RefCell<Option<JsValue>>>,
}

impl TxErrTrack {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_if_empty(&self, err: (String, bool)) {
        let mut g = self.first.borrow_mut();
        if g.is_none() && !self.js.borrow().as_ref().is_some_and(slot_has_error) {
            *g = Some(err);
        }
    }

    pub(crate) fn take(&self) -> Option<(String, bool)> {
        if let Some(err) = self.first.borrow_mut().take() {
            return Some(err);
        }
        let raw = self.js.borrow().as_ref().map(take_slot_error)?;
        if raw.is_undefined() {
            return None;
        }
        let pair = js_sys::Array::from(&raw);
        let err = pair.get(0);
        if !err.is_null() && !err.is_undefined() {
            Some(super::classify_js_error(&err))
        } else {
            let fb = pair.get(1).as_string().unwrap_or_else(|| "IndexedDB request failed".to_owned());
            Some((fb, false))
        }
    }

    pub(crate) fn watch_req(&self, req: &IdbRequest, fallback: &'static str) {
        let mut g = self.js.borrow_mut();
        let slot = g.get_or_insert_with(new_err_slot);
        watch_req_js(slot, req.as_ref(), fallback);
    }

    fn attach_slot(&self) -> Option<JsValue> {
        let mut g = self.js.borrow_mut();
        if let Some(slot) = g.as_ref() {
            return Some(slot.clone());
        }
        (Rc::strong_count(&self.js) > 1).then(|| {
            let slot = new_err_slot();
            *g = Some(slot.clone());
            slot
        })
    }

    fn clear_reqs(&self) {
        if let Some(slot) = self.js.borrow().as_ref() {
            clear_reqs_js(slot);
        }
    }
}

fn classify_or_fallback(err: &JsValue, fallback: &str) -> (String, bool) {
    if !err.is_null() && !err.is_undefined() {
        super::classify_js_error(err)
    } else {
        (fallback.to_owned(), false)
    }
}

#[inline(never)]
pub(super) fn wire_tx_boxed(
    web: &Rc<RefCell<Web>>,
    tx: &IdbTransaction,
    track: TxErrTrack,
    fallback_msg: &'static str,
    on_done: TxDone,
) {
    let slot = track.attach_slot();
    let err_web = Rc::downgrade(web);
    let db = tx.db();
    let cb = Closure::once_into_js(move |ok: bool, err: JsValue, fb: JsValue| {
        let res = if ok {
            Ok(())
        } else {
            let classified = track.take().unwrap_or_else(|| {
                if !err.is_null() && !err.is_undefined() {
                    super::classify_js_error(&err)
                } else {
                    (fb.as_string().unwrap_or_else(|| fallback_msg.to_owned()), false)
                }
            });
            if let Some(web) = err_web.upgrade() {
                super::note_connection_error(&web, &db, &classified.0, classified.1);
            }
            Err(classified)
        };
        on_done(res);
    });
    attach_tx(tx.as_ref(), slot.as_ref().unwrap_or(&JsValue::UNDEFINED), cb.unchecked_ref());
}

#[inline(never)]
pub(super) fn wire_req_boxed(req: &IdbRequest, on_ok: ReqOk, on_err: Option<ReqErr>) {
    let cb = Closure::once_into_js(move |ok: bool, payload: JsValue| {
        if ok {
            on_ok(payload);
        } else if let Some(on_err) = on_err {
            on_err(classify_or_fallback(&payload, "IndexedDB request failed"));
        }
    });
    attach_req(req.as_ref(), cb.unchecked_ref());
}

#[inline(never)]
pub(super) fn attach_db_lifecycle(db: &IdbDatabase, on_end: Box<dyn FnOnce(bool)>) {
    let cb = Closure::once_into_js(move |version_change: bool| {
        on_end(version_change);
    });
    attach_db_lifecycle_js(db.as_ref(), cb.unchecked_ref());
}

#[inline(never)]
pub(super) fn detach_db_lifecycle(db: &IdbDatabase) {
    detach_db_lifecycle_js(db.as_ref());
}

#[inline(never)]
pub(super) fn attach_open_db(req: &IdbOpenDbRequest, stores: &[&str], on_done: OpenDbDone) {
    let names: js_sys::Array = stores.iter().map(|s| JsValue::from_str(s)).collect();
    let cb = Closure::once_into_js(move |db: JsValue, permanent: bool| {
        on_done(db, permanent);
    });
    attach_open_db_js(req.as_ref(), names.as_ref(), cb.unchecked_ref());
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
                track.clear_reqs();
                super::note_connection_error(web, &tx.db(), &err.0, err.1);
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
            let (msg, is_quota) = super::classify_js_error(&e);
            drop(tx.abort());
            super::note_connection_error(web, &tx.db(), &msg, is_quota);
            return Err(StorageError(msg));
        }
    };
    let track = TxErrTrack::new();
    track.watch_req(&req, "IndexedDB write failed");
    Ok((tx, track))
}

#[inline(never)]
pub(super) fn get_boxed(web: &Rc<RefCell<Web>>, name: &str, key: &str, on_done: ReqOk) {
    let Some(tx) = super::transaction(web, &[name], IdbTransactionMode::Readonly) else {
        on_done(JsValue::UNDEFINED);
        return;
    };
    let Ok(store) = tx.object_store(name) else {
        drop(tx.abort());
        on_done(JsValue::UNDEFINED);
        return;
    };
    let Ok(req) = store.get(&JsValue::from_str(key)) else {
        drop(tx.abort());
        on_done(JsValue::UNDEFINED);
        return;
    };
    let cb = Closure::once_into_js(move |val: JsValue| {
        on_done(val);
    });
    attach_get(tx.as_ref(), req.as_ref(), cb.unchecked_ref());
}

#[inline(never)]
pub(super) fn get_batch_boxed(
    web: &Rc<RefCell<Web>>,
    name: &str,
    keys: Vec<String>,
    on_done: BatchGetDone,
) {
    if keys.is_empty() {
        on_done(keys, Some(js_sys::Array::new()));
        return;
    }
    let Some(tx) = super::transaction(web, &[name], IdbTransactionMode::Readonly) else {
        on_done(keys, None);
        return;
    };
    let Ok(store) = tx.object_store(name) else {
        drop(tx.abort());
        on_done(keys, None);
        return;
    };
    let reqs = js_sys::Array::new();
    for key in &keys {
        match store.get(&JsValue::from_str(key)) {
            Ok(req) => {
                reqs.push(req.as_ref());
            }
            Err(_) => {
                drop(tx.abort());
                on_done(keys, None);
                return;
            }
        }
    }
    let cb = Closure::once_into_js(move |vals: JsValue| {
        on_done(keys, vals.dyn_into::<js_sys::Array>().ok());
    });
    attach_get_many(tx.as_ref(), reqs.as_ref(), cb.unchecked_ref());
}
