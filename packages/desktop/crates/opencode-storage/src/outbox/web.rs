//! The outbox in IndexedDB (`outbox`, `blobs`) and per-server cross-tab pump lease coordination
//! (`navigator.locks` with an atomic IndexedDB fencing-token lease fallback). Every `"sending"`
//! claim revalidates durable row eligibility inside the IndexedDB `Readwrite` transaction so
//! duplicate tabs can never double-send, and leases release immediately once claim transactions
//! settle (never held across slow network I/O, disconnects, or unconfirmed rows).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{IdbTransaction, IdbTransactionMode};

use super::{OutboxEntry, OutboxLease, OutboxOp, OutboxPut, Written};
use crate::cache::OutboxCache;
use crate::web::idb::{
    OUTBOX_LEASE_PREFIX, TxErrTrack, blob_meta_key, bytes, classify_js_error, on_success, store,
    transaction, wire_tx,
};
use crate::web::{Web, fnv1a_64, lock_cache, now_ms};
use crate::{Done, Loaded, OutboxRow, StorageError};

const LEASE_TTL_MS: i64 = 15_000;

#[wasm_bindgen(inline_js = "export function hasWebLocks() {\n  return typeof navigator !== 'undefined' && !!navigator.locks && typeof navigator.locks.request === 'function';\n}\nexport function requestWebLock(name, onGranted, onFailed) {\n  if (!hasWebLocks()) { onFailed(); return; }\n  try {\n    navigator.locks.request(name, () => new Promise(resolve => {\n      onGranted(resolve);\n    })).catch(() => onFailed());\n  } catch {\n    onFailed();\n  }\n}\n")]
extern "C" {
    #[wasm_bindgen(js_name = hasWebLocks)]
    fn has_web_locks() -> bool;
    #[wasm_bindgen(js_name = requestWebLock)]
    fn request_web_lock(name: &str, on_granted: &js_sys::Function, on_failed: &js_sys::Function);
}

/// Explicit per-server cross-tab pump lease state machine.
enum LeaseState {
    Released,
    AcquiringLock {
        token: u64,
        wakers: Vec<Box<dyn FnOnce() + Send>>,
    },
    AcquiringIdb {
        token: u64,
        wakers: Vec<Box<dyn FnOnce() + Send>>,
    },
    HeldLock {
        token: u64,
        release: js_sys::Function,
    },
    HeldIdb {
        fence: u64,
        expires_ms: i64,
    },
}

enum LeaseEvent {
    Acquire { wake: Option<Box<dyn FnOnce() + Send>>, now: i64, web_locks: bool },
    LockGranted { token: u64, release: js_sys::Function },
    LockFailed { token: u64 },
    IdbClaimed { token: u64, fence: u64, expires_ms: i64 },
    IdbContended { token: u64 },
    Release,
}

enum LeaseEffect {
    None,
    RequestLock { token: u64 },
    RequestIdbLease { token: u64, owner: String, now: i64 },
    ReleaseLock(js_sys::Function),
    ReleaseIdbLease { owner: String, fence: u64 },
    Wake(Vec<Box<dyn FnOnce() + Send>>),
}

struct LeaseSlot {
    state: LeaseState,
}

impl Default for LeaseSlot {
    fn default() -> Self {
        Self { state: LeaseState::Released }
    }
}

thread_local! {
    static ACTIVE_WEB: RefCell<Weak<RefCell<Web>>> = const { RefCell::new(Weak::new()) };
    static LEASES: RefCell<HashMap<String, LeaseSlot>> = RefCell::new(HashMap::new());
    static IN_FLIGHT_CLAIMS: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
    static DEFERRED_RELEASE: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
    static WEB_LOCKS_BROKEN: Cell<bool> = const { Cell::new(false) };
    static TAB_OWNER: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn attach_web(web: &Rc<RefCell<Web>>) {
    ACTIVE_WEB.with(|slot| *slot.borrow_mut() = Rc::downgrade(web));
}

fn active_web() -> Option<Rc<RefCell<Web>>> {
    ACTIVE_WEB.with(|slot| slot.borrow().upgrade())
}

fn tab_owner() -> String {
    TAB_OWNER.with(|slot| {
        let mut g = slot.borrow_mut();
        if let Some(id) = g.as_ref() {
            return id.clone();
        }
        let id = format!("{:x}-{:016x}", now_ms(), js_sys::Math::random().to_bits());
        *g = Some(id.clone());
        id
    })
}

fn next_token() -> u64 {
    NEXT_TOKEN.with(|c| {
        let t = c.get();
        c.set(t.wrapping_add(1).max(1));
        t
    })
}

fn lock_name(server: &str) -> String {
    format!("opencode-outbox:{:016x}", fnv1a_64(server.trim_end_matches('/').as_bytes()))
}

fn idb_lease_key(server: &str) -> JsValue {
    JsValue::from_str(&[OUTBOX_LEASE_PREFIX, server.trim_end_matches('/')].concat())
}

fn step_lease(state: &mut LeaseState, event: LeaseEvent) -> (OutboxLease, LeaseEffect) {
    match (std::mem::replace(state, LeaseState::Released), event) {
        (LeaseState::HeldLock { token, release }, LeaseEvent::Acquire { .. }) => {
            *state = LeaseState::HeldLock { token, release };
            (OutboxLease::Held, LeaseEffect::None)
        }
        (LeaseState::HeldIdb { fence, expires_ms }, LeaseEvent::Acquire { now, .. }) if now < expires_ms => {
            *state = LeaseState::HeldIdb { fence, expires_ms };
            (OutboxLease::Held, LeaseEffect::None)
        }
        (LeaseState::AcquiringLock { token, mut wakers }, LeaseEvent::Acquire { wake, .. }) => {
            if let Some(w) = wake {
                wakers.clear();
                wakers.push(w);
            }
            *state = LeaseState::AcquiringLock { token, wakers };
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (LeaseState::AcquiringIdb { token, mut wakers }, LeaseEvent::Acquire { wake, .. }) => {
            if let Some(w) = wake {
                wakers.clear();
                wakers.push(w);
            }
            *state = LeaseState::AcquiringIdb { token, wakers };
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (LeaseState::Released | LeaseState::HeldIdb { .. }, LeaseEvent::Acquire { wake, now, web_locks }) => {
            let token = next_token();
            let mut wakers = Vec::new();
            if let Some(w) = wake {
                wakers.push(w);
            }
            if web_locks {
                *state = LeaseState::AcquiringLock { token, wakers };
                (OutboxLease::Contended, LeaseEffect::RequestLock { token })
            } else {
                *state = LeaseState::AcquiringIdb { token, wakers };
                (OutboxLease::Contended, LeaseEffect::RequestIdbLease { token, owner: tab_owner(), now })
            }
        }
        (LeaseState::AcquiringLock { token: expected, wakers }, LeaseEvent::LockGranted { token, release }) if token == expected => {
            *state = LeaseState::HeldLock { token, release };
            (OutboxLease::Held, LeaseEffect::Wake(wakers))
        }
        (other, LeaseEvent::LockGranted { release, .. }) => {
            *state = other;
            (OutboxLease::Contended, LeaseEffect::ReleaseLock(release))
        }
        (LeaseState::AcquiringLock { token: expected, wakers }, LeaseEvent::LockFailed { token }) if token == expected => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::Wake(wakers))
        }
        (LeaseState::AcquiringIdb { token: expected, wakers }, LeaseEvent::IdbClaimed { token, fence, expires_ms }) if token == expected => {
            *state = LeaseState::HeldIdb { fence, expires_ms };
            (OutboxLease::Held, LeaseEffect::Wake(wakers))
        }
        (other, LeaseEvent::IdbClaimed { fence, .. }) => {
            *state = other;
            (OutboxLease::Contended, LeaseEffect::ReleaseIdbLease { owner: tab_owner(), fence })
        }
        (LeaseState::AcquiringIdb { token: expected, .. }, LeaseEvent::IdbContended { token }) if token == expected => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (LeaseState::HeldLock { release, .. }, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::ReleaseLock(release))
        }
        (LeaseState::HeldIdb { fence, .. }, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::ReleaseIdbLease { owner: tab_owner(), fence })
        }
        (LeaseState::AcquiringLock { .. } | LeaseState::AcquiringIdb { .. } | LeaseState::Released, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (other, _) => {
            let status = if matches!(other, LeaseState::HeldLock { .. } | LeaseState::HeldIdb { .. }) {
                OutboxLease::Held
            } else {
                OutboxLease::Contended
            };
            *state = other;
            (status, LeaseEffect::None)
        }
    }
}

/// Atomically claims or renews the server's lease inside a single IndexedDB `Readwrite` transaction
/// with a monotonic fencing token (used when `navigator.locks` is unavailable).
fn claim_idb_lease(server: String, token: u64, owner: String, now: i64) {
    let finish_contended = |srv: String| {
        let (_, eff) = LEASES.with(|map| {
            let mut g = map.borrow_mut();
            let slot = g.entry(srv.clone()).or_default();
            step_lease(&mut slot.state, LeaseEvent::IdbContended { token })
        });
        run_post_effect(&srv, eff);
    };
    let Some(web) = active_web() else {
        finish_contended(server.clone());
        return;
    };
    let Some(tx) = transaction(&web, &["outbox"], IdbTransactionMode::Readwrite) else {
        finish_contended(server.clone());
        return;
    };
    let Ok(rows) = tx.object_store("outbox") else {
        let _ = tx.abort();
        finish_contended(server.clone());
        return;
    };
    let lease_key = idb_lease_key(&server);
    let Ok(req) = rows.get(&lease_key) else {
        let _ = tx.abort();
        finish_contended(server.clone());
        return;
    };
    let claimed: Rc<Cell<Option<(u64, i64)>>> = Rc::new(Cell::new(None));
    let cl_ok = claimed.clone();
    let tx_c = tx.clone();
    let key_c = lease_key;
    on_success(&req, move |v| {
        let (cur_owner, cur_fence, cur_exp) = v
            .as_string()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .map(|j| {
                (
                    j["owner"].as_str().unwrap_or_default().to_owned(),
                    j["fence"].as_u64().unwrap_or(0),
                    j["expires"].as_i64().unwrap_or(0),
                )
            })
            .unwrap_or_default();
        if !cur_owner.is_empty() && cur_owner != owner && cur_exp > now {
            return;
        }
        let next_fence = cur_fence.saturating_add(1);
        let expires_ms = now + LEASE_TTL_MS;
        let payload = serde_json::json!({ "owner": owner, "fence": next_fence, "expires": expires_ms }).to_string();
        if rows.put_with_key(&JsValue::from_str(&payload), &key_c).is_ok() {
            cl_ok.set(Some((next_fence, expires_ms)));
        } else {
            let _ = tx_c.abort();
        }
    });
    let track = TxErrTrack::new();
    track.watch_req(&req, "IndexedDB lease read failed");
    let srv_done = server.clone();
    wire_tx(&tx, track, "IndexedDB lease claim failed", move |res| {
        let ev = match (res, claimed.get()) {
            (Ok(()), Some((fence, expires_ms))) => LeaseEvent::IdbClaimed { token, fence, expires_ms },
            _ => LeaseEvent::IdbContended { token },
        };
        let (_, eff) = LEASES.with(|map| {
            let mut g = map.borrow_mut();
            let slot = g.entry(srv_done.clone()).or_default();
            step_lease(&mut slot.state, ev)
        });
        run_post_effect(&srv_done, eff);
    });
}

/// Atomically releases an IndexedDB fallback lease only if its stored `(owner, fence)` still matches.
fn drop_idb_lease(server: &str, owner: String, fence: u64) {
    let Some(web) = active_web() else { return };
    let Some(tx) = transaction(&web, &["outbox"], IdbTransactionMode::Readwrite) else { return };
    let Ok(rows) = tx.object_store("outbox") else {
        let _ = tx.abort();
        return;
    };
    let lease_key = idb_lease_key(server);
    let Ok(req) = rows.get(&lease_key) else {
        let _ = tx.abort();
        return;
    };
    on_success(&req, move |v| {
        if let Some(j) = v.as_string().and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            && j["owner"].as_str() == Some(owner.as_str())
            && j["fence"].as_u64() == Some(fence)
        {
            let _ = rows.delete(&lease_key);
        }
    });
}

fn note_claim_started(server: &str) {
    IN_FLIGHT_CLAIMS.with(|m| {
        *m.borrow_mut().entry(server.to_owned()).or_insert(0) += 1;
    });
}

fn note_claim_finished(server: &str) {
    let should_release = IN_FLIGHT_CLAIMS.with(|m| {
        let mut g = m.borrow_mut();
        if let Some(n) = g.get_mut(server) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                g.remove(server);
                return DEFERRED_RELEASE.with(|d| d.borrow_mut().remove(server));
            }
        }
        false
    });
    if should_release {
        release_lease_now(server);
    }
}

pub(super) fn acquire_lease(server: &str, wake: Option<Box<dyn FnOnce() + Send>>) -> OutboxLease {
    DEFERRED_RELEASE.with(|d| d.borrow_mut().remove(server));
    let now = now_ms();
    let web_locks = !WEB_LOCKS_BROKEN.with(Cell::get) && has_web_locks();
    let (status, effect) = LEASES.with(|map| {
        let mut g = map.borrow_mut();
        let slot = g.entry(server.to_owned()).or_default();
        step_lease(&mut slot.state, LeaseEvent::Acquire { wake, now, web_locks })
    });
    match effect {
        LeaseEffect::None => {}
        LeaseEffect::RequestLock { token } => {
            let srv_ok = server.to_owned();
            let srv_err = server.to_owned();
            let on_granted = Closure::once_into_js(move |release: JsValue| {
                let Ok(release) = release.dyn_into::<js_sys::Function>() else { return };
                let (_, eff) = LEASES.with(|map| {
                    let mut g = map.borrow_mut();
                    let slot = g.entry(srv_ok.clone()).or_default();
                    step_lease(&mut slot.state, LeaseEvent::LockGranted { token, release })
                });
                run_post_effect(&srv_ok, eff);
            });
            let on_failed = Closure::once_into_js(move || {
                WEB_LOCKS_BROKEN.with(|c| c.set(true));
                let (_, eff) = LEASES.with(|map| {
                    let mut g = map.borrow_mut();
                    let slot = g.entry(srv_err.clone()).or_default();
                    step_lease(&mut slot.state, LeaseEvent::LockFailed { token })
                });
                run_post_effect(&srv_err, eff);
            });
            request_web_lock(&lock_name(server), on_granted.unchecked_ref(), on_failed.unchecked_ref());
        }
        LeaseEffect::RequestIdbLease { token, owner, now } => {
            claim_idb_lease(server.to_owned(), token, owner, now);
        }
        other => run_post_effect(server, other),
    }
    status
}

/// Releases `server`'s pump lease once all in-flight `"sending"` claim IDB transactions for
/// `server` settle (or immediately if none are in flight).
pub(super) fn release_lease(server: &str) {
    let busy = IN_FLIGHT_CLAIMS.with(|m| m.borrow().get(server).copied().unwrap_or(0) > 0);
    if busy {
        DEFERRED_RELEASE.with(|d| d.borrow_mut().insert(server.to_owned()));
        return;
    }
    release_lease_now(server);
}

fn release_lease_now(server: &str) {
    DEFERRED_RELEASE.with(|d| d.borrow_mut().remove(server));
    let effect = LEASES.with(|map| {
        let mut g = map.borrow_mut();
        let Some(slot) = g.get_mut(server) else { return LeaseEffect::None };
        let (_, eff) = step_lease(&mut slot.state, LeaseEvent::Release);
        eff
    });
    run_post_effect(server, effect);
}

pub(crate) fn release_all_leases() {
    IN_FLIGHT_CLAIMS.with(|m| m.borrow_mut().clear());
    DEFERRED_RELEASE.with(|d| d.borrow_mut().clear());
    let servers: Vec<String> = LEASES.with(|map| map.borrow().keys().cloned().collect());
    for server in servers {
        release_lease_now(&server);
    }
}

fn run_post_effect(server: &str, effect: LeaseEffect) {
    match effect {
        LeaseEffect::ReleaseLock(release) => {
            let _ = release.call0(&JsValue::UNDEFINED);
        }
        LeaseEffect::ReleaseIdbLease { owner, fence } => drop_idb_lease(server, owner, fence),
        LeaseEffect::Wake(wakers) => {
            for w in wakers {
                w();
            }
        }
        _ => {}
    }
}

pub(crate) fn load_outbox(web: &Rc<RefCell<Web>>, done: Option<Loaded>) {
    let cache = web.borrow().cache.clone();
    let req = store(web, "outbox", IdbTransactionMode::Readonly).and_then(|s| s.get_all().ok());
    let finish = move |all: JsValue| {
        let mut rows: BTreeMap<String, Vec<OutboxRow>> = BTreeMap::new();
        for v in js_sys::Array::from(&all).iter().filter_map(|v| v.as_string()) {
            if let Some(row) = outbox_from(&v) {
                rows.entry(row.server.clone()).or_default().push(row);
            }
        }
        rows.values_mut().for_each(|l| l.sort_by_key(|r| r.seq));
        let mut c = lock_cache(&cache);
        if matches!(c.outbox, OutboxCache::Unloaded) {
            c.outbox = OutboxCache::Loaded(rows);
        }
        drop(c);
        if let Some(done) = done {
            done();
        }
    };
    match req {
        Some(req) => on_success(&req, finish),
        None => finish(JsValue::UNDEFINED),
    }
}

fn outbox_json(row: &OutboxRow) -> String {
    serde_json::json!({
        "server": row.server, "id": row.id, "seq": row.seq, "session": row.session, "state": row.state,
        "operation_json": row.operation_json, "draft_json": row.draft_json, "prompt_json": row.prompt_json,
        "attachments": row.attachments, "paths_json": row.paths_json, "inbox": row.inbox, "why": row.why,
        "after_check": row.after_check, "restored": row.restored, "durable": row.durable, "legacy_json": row.legacy_json,
    })
    .to_string()
}

fn outbox_from(text: &str) -> Option<OutboxRow> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let server = v.get("server")?.as_str()?;
    let id = v.get("id")?.as_str()?;
    if server.is_empty() || id.is_empty() {
        return None;
    }
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let opt = |k: &str| v[k].as_str().map(str::to_owned);
    let flag = |k: &str, default: bool| v[k].as_bool().unwrap_or(default);
    Some(OutboxRow {
        server: server.to_owned(), id: id.to_owned(), seq: v["seq"].as_i64().unwrap_or(0), session: s("session"), state: s("state"),
        operation_json: s("operation_json"), draft_json: s("draft_json"), prompt_json: opt("prompt_json"),
        attachments: serde_json::from_value(v["attachments"].clone()).unwrap_or_default(), paths_json: s("paths_json"),
        inbox: flag("inbox", false), why: s("why"), after_check: opt("after_check"), restored: flag("restored", false),
        durable: flag("durable", true), legacy_json: opt("legacy_json"),
    })
}

fn key(server: &str, id: &str) -> JsValue {
    JsValue::from_str(&format!("{server}\n{id}"))
}

fn fail_done(done: Option<Done>, msg: impl Into<String>) {
    if let Some(done) = done {
        done(Err(StorageError(msg.into())));
    }
}

pub(crate) fn handle_put(web: &Rc<RefCell<Web>>, put: OutboxPut, done: Option<Done>) {
    let Some(tx) = transaction(web, &["blobs", "outbox", "documents"], IdbTransactionMode::Readwrite) else {
        return fail_done(done, "IndexedDB is unavailable");
    };
    let (Ok(blobs), Ok(rows), Ok(docs)) = (tx.object_store("blobs"), tx.object_store("outbox"), tx.object_store("documents")) else {
        let _ = tx.abort();
        return fail_done(done, "IndexedDB outbox stores unavailable");
    };
    let track = TxErrTrack::new();
    for (k, _) in &put.clear_documents {
        match docs.delete(&JsValue::from_str(k)) {
            Ok(req) => track.watch_req(&req, "IndexedDB draft clear failed"),
            Err(e) => {
                let (msg, is_quota) = classify_js_error(&e);
                let _ = tx.abort();
                crate::note_write(Some((msg.clone(), is_quota)));
                return fail_done(done, msg);
            }
        }
    }
    let now = now_ms();
    for (id, data) in &put.blobs {
        match blobs.put_with_key(&js_sys::Uint8Array::from(&**data).into(), &JsValue::from_str(id)) {
            Ok(req) => track.watch_req(&req, "IndexedDB outbox blob write failed"),
            Err(e) => {
                let (msg, is_quota) = classify_js_error(&e);
                let _ = tx.abort();
                crate::note_write(Some((msg.clone(), is_quota)));
                return fail_done(done, msg);
            }
        }
        match blobs.put_with_key(&JsValue::from_f64(now as f64), &JsValue::from_str(&blob_meta_key(id))) {
            Ok(req) => track.watch_req(&req, "IndexedDB outbox blob metadata write failed"),
            Err(e) => {
                let (msg, is_quota) = classify_js_error(&e);
                let _ = tx.abort();
                crate::note_write(Some((msg.clone(), is_quota)));
                return fail_done(done, msg);
            }
        }
        web.borrow_mut().touched.insert(id.clone(), now);
    }
    let row_key = key(&put.row.server, &put.row.id);
    let is_claim = put.row.state == "sending";
    let claim_server = is_claim.then(|| put.row.server.clone());
    if is_claim {
        let Ok(check_req) = rows.get(&row_key) else {
            let _ = tx.abort();
            return fail_done(done, "IndexedDB outbox claim read failed");
        };
        track.watch_req(&check_req, "IndexedDB outbox claim read failed");
        let payload = outbox_json(&put.row);
        let t = tx.clone();
        let err_track = track.clone();
        on_success(&check_req, move |existing| {
            let already_claimed = existing
                .as_string()
                .as_deref()
                .and_then(outbox_from)
                .is_some_and(|r| matches!(r.state.as_str(), "sending" | "unconfirmed" | "accepted"));
            if already_claimed {
                err_track.set_if_empty(("outbox row already claimed by another tab".into(), false));
                let _ = t.abort();
                return;
            }
            match rows.put_with_key(&JsValue::from_str(&payload), &row_key) {
                Ok(req) => err_track.watch_req(&req, "IndexedDB outbox put failed"),
                Err(e) => {
                    err_track.set_if_empty(classify_js_error(&e));
                    let _ = t.abort();
                }
            }
        });
    } else {
        match rows.put_with_key(&JsValue::from_str(&outbox_json(&put.row)), &row_key) {
            Ok(req) => track.watch_req(&req, "IndexedDB outbox put failed"),
            Err(e) => {
                let (msg, is_quota) = classify_js_error(&e);
                let _ = tx.abort();
                crate::note_write(Some((msg.clone(), is_quota)));
                return fail_done(done, msg);
            }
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
            track.watch_req(&req, "IndexedDB outbox read failed");
            let is_claim = update.state == "sending";
            let claim_server = is_claim.then(|| server.clone());
            let (u, k, t, err_track) = (update.clone(), key(&server, &id), tx.clone(), track.clone());
            on_success(&req, move |v| match v.as_string().as_deref().and_then(outbox_from) {
                Some(mut row) => {
                    if is_claim && matches!(row.state.as_str(), "sending" | "unconfirmed" | "accepted") {
                        err_track.set_if_empty(("outbox row already claimed by another tab".into(), false));
                        let _ = t.abort();
                        return;
                    }
                    row.state = u.state;
                    row.why = u.why;
                    row.after_check = u.after_check;
                    row.restored = u.restored;
                    row.operation_json = u.operation_json;
                    match rows.put_with_key(&JsValue::from_str(&outbox_json(&row)), &k) {
                        Ok(put_req) => err_track.watch_req(&put_req, "IndexedDB outbox update failed"),
                        Err(e) => {
                            err_track.set_if_empty(classify_js_error(&e));
                            let _ = t.abort();
                        }
                    }
                }
                None => {
                    err_track.set_if_empty(("outbox row missing".into(), false));
                    let _ = t.abort();
                }
            });
            settle(web, &tx, track, Written::Update { server, id, update }, claim_server, done);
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
        OutboxOp::Read { server, adopt, done } => read(web, server, adopt, done),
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
    wire_tx(tx, track, "IndexedDB outbox write failed", move |res| {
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
    track.watch_req(&req, "IndexedDB outbox read failed");
    on_success(&req, move |all| {
        let rows: Vec<OutboxRow> = js_sys::Array::from(&all).iter().filter_map(|v| v.as_string()).filter_map(|t| outbox_from(&t)).collect();
        let mine: Vec<String> = rows.iter().filter(|r| r.server == target).map(|r| r.id.clone()).collect();
        for mut row in rows {
            if adopt.contains(&row.server) {
                store.delete(&key(&row.server, &row.id)).ok();
                if mine.contains(&row.id) {
                    continue;
                }
                row.server.clone_from(&target);
                store.put_with_key(&JsValue::from_str(&outbox_json(&row)), &key(&target, &row.id)).ok();
            }
            if row.server == target {
                into.borrow_mut().push(row);
            }
        }
    });
    let web = web.clone();
    wire_tx(&tx, track, "IndexedDB outbox read failed", move |result| {
        if let Err((msg, _)) = result {
            return done(Err(StorageError(msg)));
        }
        let mut rows = std::mem::take(&mut *found.borrow_mut());
        rows.sort_unstable_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.id.cmp(&b.id)));
        with_blobs(&web, rows, done);
    });
}

fn with_blobs(web: &Rc<RefCell<Web>>, rows: Vec<OutboxRow>, done: super::OutboxRead) {
    let mut ids: Vec<String> = Vec::new();
    for row in &rows {
        ids.extend(row.attachments.iter().filter_map(|a| a.blob.clone()));
        if let Some(p) = row.prompt_json.as_deref().and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok()) {
            ids.extend(p["files"].as_array().into_iter().flatten().filter_map(|f| f["uri"].as_str()?.strip_prefix("blob:").map(str::to_owned)));
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let finish = move |loaded: Vec<(String, Arc<[u8]>)>| {
        let entries = rows
            .into_iter()
            .map(|row| {
                let blobs = loaded
                    .iter()
                    .filter(|(id, _)| {
                        row.attachments.iter().any(|a| a.blob.as_deref() == Some(id))
                            || row.prompt_json.as_deref().is_some_and(|p| p.contains(&format!("blob:{id}")))
                    })
                    .cloned()
                    .collect();
                OutboxEntry { row, blobs }
            })
            .collect();
        done(Ok(entries));
    };
    if ids.is_empty() {
        return finish(Vec::new());
    }
    let Some(tx) = transaction(web, &["blobs"], IdbTransactionMode::Readonly) else { return finish(Vec::new()) };
    let Ok(store) = tx.object_store("blobs") else { return finish(Vec::new()) };
    let loaded: Rc<RefCell<Vec<(String, Arc<[u8]>)>>> = Rc::default();
    let track = TxErrTrack::new();
    for id in ids {
        let Ok(req) = store.get(&JsValue::from_str(&id)) else { continue };
        let into = loaded.clone();
        on_success(&req, move |v| {
            if let Some(b) = bytes(&v) {
                into.borrow_mut().push((id, Arc::from(b)));
            }
        });
    }
    wire_tx(&tx, track, "IndexedDB outbox blob read failed", move |_| {
        finish(std::mem::take(&mut *loaded.borrow_mut()));
    });
}
