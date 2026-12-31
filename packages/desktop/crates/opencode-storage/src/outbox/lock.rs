//! Cross-tab outbox pump lease coordination (`navigator.locks` with an `AbortController`
//! for BFCache safety and an atomic IndexedDB fencing-token fallback).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use serde::Serialize;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::IdbTransactionMode;

use super::watch_req_or_abort;
use crate::machine::draft_gc::{KeyStr, StrictSkip, strict_map};
use crate::outbox::OutboxLease;
use crate::web::idb::{
    OUTBOX_LEASE_PREFIX, TxErrTrack, on_success, transaction, wire_req, wire_tx,
};
use crate::web::{Web, fnv1a_64, now_ms};

const LEASE_TTL_MS: i64 = 15_000;

#[wasm_bindgen(
    inline_js = "export function hasWebLocks() {\n  try {\n    return typeof navigator !== 'undefined' && !!navigator.locks && typeof navigator.locks.request === 'function';\n  } catch {\n    return false;\n  }\n}\nexport function newAbortController() {\n  try {\n    return typeof AbortController === 'function' ? new AbortController() : undefined;\n  } catch {\n    return undefined;\n  }\n}\nexport function abortController(ac) {\n  try {\n    if (ac && typeof ac.abort === 'function') ac.abort();\n  } catch {}\n}\nexport function requestWebLock(name, ac, onSettled) {\n  let settled = false;\n  const settle = (granted, release, aborted) => {\n    if (settled) return;\n    settled = true;\n    onSettled(granted, release, aborted);\n  };\n  const isAborted = (err) => {\n    try {\n      if (ac && ac.signal && ac.signal.aborted) return true;\n    } catch {}\n    try {\n      return !!(err && err.name === 'AbortError');\n    } catch {\n      return false;\n    }\n  };\n  try {\n    if (!hasWebLocks()) {\n      settle(false, undefined, false);\n      return;\n    }\n    const signal = ac && ac.signal;\n    const opts = signal ? { signal } : {};\n    navigator.locks.request(name, opts, () => new Promise(resolve => {\n      settle(true, resolve, false);\n    })).catch(err => {\n      settle(false, undefined, isAborted(err));\n    });\n  } catch (err) {\n    settle(false, undefined, isAborted(err));\n  }\n}\n"
)]
extern "C" {
    #[wasm_bindgen(js_name = hasWebLocks)]
    fn has_web_locks() -> bool;
    #[wasm_bindgen(js_name = newAbortController)]
    fn new_abort_controller() -> JsValue;
    #[wasm_bindgen(js_name = abortController)]
    fn abort_controller(ac: &JsValue);
    #[wasm_bindgen(js_name = requestWebLock)]
    fn request_web_lock(name: &str, ac: &JsValue, on_settled: &js_sys::Function);
}

/// Explicit per-server cross-tab pump lease state machine.
enum LeaseState {
    Released,
    AcquiringLock {
        token: u64,
        abort: Option<JsValue>,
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
    Acquire {
        wake: Option<Box<dyn FnOnce() + Send>>,
        now: i64,
        web_locks: bool,
    },
    LockController {
        token: u64,
        controller: JsValue,
    },
    LockGranted {
        token: u64,
        release: js_sys::Function,
    },
    LockFailed {
        token: u64,
    },
    IdbClaimed {
        token: u64,
        fence: u64,
        expires_ms: i64,
    },
    IdbContended {
        token: u64,
    },
    Release,
}

enum LeaseEffect {
    None,
    RequestLock { token: u64 },
    RequestIdbLease { token: u64, owner: String, now: i64 },
    AbortLock(JsValue),
    ReleaseLock(js_sys::Function),
    ReleaseIdbLease { owner: String, fence: u64 },
    Wake(Vec<Box<dyn FnOnce() + Send>>),
}

struct LeaseSlot {
    state: LeaseState,
}

impl Default for LeaseSlot {
    fn default() -> Self {
        Self {
            state: LeaseState::Released,
        }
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
    format!(
        "opencode-outbox:{:016x}",
        fnv1a_64(server.trim_end_matches('/').as_bytes())
    )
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
        (LeaseState::HeldIdb { fence, expires_ms }, LeaseEvent::Acquire { now, .. })
            if now < expires_ms =>
        {
            *state = LeaseState::HeldIdb { fence, expires_ms };
            (OutboxLease::Held, LeaseEffect::None)
        }
        (
            LeaseState::AcquiringLock {
                token,
                abort,
                mut wakers,
            },
            LeaseEvent::Acquire { wake, .. },
        ) => {
            if let Some(w) = wake {
                wakers.clear();
                wakers.push(w);
            }
            *state = LeaseState::AcquiringLock {
                token,
                abort,
                wakers,
            };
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
        (
            LeaseState::Released | LeaseState::HeldIdb { .. },
            LeaseEvent::Acquire {
                wake,
                now,
                web_locks,
            },
        ) => {
            let token = next_token();
            let mut wakers = Vec::new();
            if let Some(w) = wake {
                wakers.push(w);
            }
            if web_locks {
                *state = LeaseState::AcquiringLock {
                    token,
                    abort: None,
                    wakers,
                };
                (OutboxLease::Contended, LeaseEffect::RequestLock { token })
            } else {
                *state = LeaseState::AcquiringIdb { token, wakers };
                (
                    OutboxLease::Contended,
                    LeaseEffect::RequestIdbLease {
                        token,
                        owner: tab_owner(),
                        now,
                    },
                )
            }
        }
        (
            LeaseState::AcquiringLock {
                token: expected,
                wakers,
                ..
            },
            LeaseEvent::LockController { token, controller },
        ) if token == expected => {
            *state = LeaseState::AcquiringLock {
                token: expected,
                abort: Some(controller),
                wakers,
            };
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (
            LeaseState::AcquiringLock {
                token: expected,
                wakers,
                ..
            },
            LeaseEvent::LockGranted { token, release },
        ) if token == expected => {
            *state = LeaseState::HeldLock { token, release };
            (OutboxLease::Held, LeaseEffect::Wake(wakers))
        }
        (other, LeaseEvent::LockGranted { release, .. }) => {
            *state = other;
            (OutboxLease::Contended, LeaseEffect::ReleaseLock(release))
        }
        (
            LeaseState::AcquiringLock {
                token: expected,
                wakers,
                ..
            },
            LeaseEvent::LockFailed { token },
        ) if token == expected => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::Wake(wakers))
        }
        (
            LeaseState::AcquiringIdb {
                token: expected,
                wakers,
            },
            LeaseEvent::IdbClaimed {
                token,
                fence,
                expires_ms,
            },
        ) if token == expected => {
            *state = LeaseState::HeldIdb { fence, expires_ms };
            (OutboxLease::Held, LeaseEffect::Wake(wakers))
        }
        (other, LeaseEvent::IdbClaimed { fence, .. }) => {
            *state = other;
            (
                OutboxLease::Contended,
                LeaseEffect::ReleaseIdbLease {
                    owner: tab_owner(),
                    fence,
                },
            )
        }
        (
            LeaseState::AcquiringIdb {
                token: expected, ..
            },
            LeaseEvent::IdbContended { token },
        ) if token == expected => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (LeaseState::HeldLock { release, .. }, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::ReleaseLock(release))
        }
        (LeaseState::HeldIdb { fence, .. }, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (
                OutboxLease::Contended,
                LeaseEffect::ReleaseIdbLease {
                    owner: tab_owner(),
                    fence,
                },
            )
        }
        (LeaseState::AcquiringLock { abort, .. }, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (
                OutboxLease::Contended,
                abort.map_or(LeaseEffect::None, LeaseEffect::AbortLock),
            )
        }
        (LeaseState::AcquiringIdb { .. } | LeaseState::Released, LeaseEvent::Release) => {
            *state = LeaseState::Released;
            (OutboxLease::Contended, LeaseEffect::None)
        }
        (other, _) => {
            let status = if matches!(
                other,
                LeaseState::HeldLock { .. } | LeaseState::HeldIdb { .. }
            ) {
                OutboxLease::Held
            } else {
                OutboxLease::Contended
            };
            *state = other;
            (status, LeaseEffect::None)
        }
    }
}

/// Shared lenient scalar for outbox/lease streaming decoders (drains containers via [`StrictSkip`]).
pub(super) enum StrictVal<'de> { Other, Null, Bool(bool), I64(i64), U64(u64), Str(Cow<'de, str>) }
impl<'de> StrictVal<'de> {
    pub(super) fn as_str(&self) -> Option<&str> { match self { Self::Str(s) => Some(s.as_ref()), _ => None } }
    fn into_cow(self) -> Option<Cow<'de, str>> { match self { Self::Str(s) => Some(s), _ => None } }
    pub(super) fn into_string(self) -> Option<String> { self.into_cow().map(Cow::into_owned) }
    pub(super) fn into_opt_string(self) -> Option<Option<String>> { match self { Self::Null => Some(None), Self::Str(s) => Some(Some(s.into_owned())), _ => None } }
    pub(super) fn as_bool(&self) -> Option<bool> { match *self { Self::Bool(b) => Some(b), _ => None } }
    pub(super) fn as_i64(&self) -> Option<i64> { match *self { Self::I64(i) => Some(i), Self::U64(u) => i64::try_from(u).ok(), _ => None } }
    fn as_u64(&self) -> Option<u64> { match *self { Self::U64(u) => Some(u), Self::I64(i) => u64::try_from(i).ok(), _ => None } }
}
impl<'de> serde::de::Deserialize<'de> for StrictVal<'de> {
    fn deserialize<D: serde::de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Deserializer, Error, MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictVal<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_bool<E: Error>(self, v: bool) -> Result<Self::Value, E> { Ok(StrictVal::Bool(v)) }
            fn visit_i64<E: Error>(self, v: i64) -> Result<Self::Value, E> { Ok(StrictVal::I64(v)) }
            fn visit_u64<E: Error>(self, v: u64) -> Result<Self::Value, E> { Ok(StrictVal::U64(v)) }
            fn visit_f64<E: Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictVal::Other) }
            fn visit_borrowed_str<E: Error>(self, v: &'de str) -> Result<Self::Value, E> { Ok(StrictVal::Str(Cow::Borrowed(v))) }
            fn visit_str<E: Error>(self, v: &str) -> Result<Self::Value, E> { Ok(StrictVal::Str(Cow::Owned(v.to_owned()))) }
            fn visit_string<E: Error>(self, v: String) -> Result<Self::Value, E> { Ok(StrictVal::Str(Cow::Owned(v))) }
            fn visit_unit<E: Error>(self) -> Result<Self::Value, E> { Ok(StrictVal::Null) }
            fn visit_none<E: Error>(self) -> Result<Self::Value, E> { Ok(StrictVal::Null) }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> { d.deserialize_any(self) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> { while seq.next_element::<StrictSkip>()?.is_some() {} Ok(StrictVal::Other) }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> { while map.next_entry::<StrictSkip, StrictSkip>()?.is_some() {} Ok(StrictVal::Other) }
        }
        d.deserialize_any(V)
    }
}
#[derive(Serialize)]
struct IdbLease<'a> { owner: Cow<'a, str>, fence: u64, expires: i64 }
#[derive(Default)]
struct IdbLeaseRead<'a> { owner: Option<Cow<'a, str>>, fence: Option<u64>, expires: Option<i64> }
strict_map!('de, IdbLeaseRead<'de>, IdbLeaseRead::default(), |map| {
    let mut cur = IdbLeaseRead::default();
    while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "owner" => cur.owner = map.next_value::<StrictVal<'de>>()?.into_cow(),
            "fence" => cur.fence = map.next_value::<StrictVal<'de>>()?.as_u64(),
            "expires" => cur.expires = map.next_value::<StrictVal<'de>>()?.as_i64(),
            _ => { map.next_value::<StrictSkip>()?; }
        }
    }
    Ok(cur)
});
fn parse_idb_lease(raw: &str) -> Option<IdbLeaseRead<'_>> { serde_json::from_str(raw).ok() }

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
    let track = TxErrTrack::new();
    let (err_read, err_put) = (track.clone(), track.clone());
    wire_req(
        &req,
        move |v| {
            let raw = v.as_string();
            let cur = raw.as_deref().and_then(parse_idb_lease).unwrap_or_default();
            if cur.owner.as_deref().is_some_and(|o| !o.is_empty() && o != owner.as_str()) && cur.expires.unwrap_or(0) > now {
                return;
            }
            let next_fence = cur.fence.unwrap_or(0).saturating_add(1);
            let expires_ms = now + LEASE_TTL_MS;
            let payload = serde_json::to_string(&IdbLease { owner: Cow::Borrowed(&owner), fence: next_fence, expires: expires_ms }).unwrap_or_else(|_| "{}".into());
            if watch_req_or_abort(
                rows.put_with_key(&JsValue::from_str(&payload), &key_c),
                &tx_c,
                &err_put,
                "IndexedDB lease write failed",
            ) {
                cl_ok.set(Some((next_fence, expires_ms)));
            }
        },
        move |err| err_read.set_if_empty(err),
    );
    let srv_done = server.clone();
    wire_tx(&web, &tx, track, "IndexedDB lease claim failed", move |res| {
        let ev = match (res, claimed.get()) {
            (Ok(()), Some((fence, expires_ms))) => LeaseEvent::IdbClaimed {
                token,
                fence,
                expires_ms,
            },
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
    let Some(tx) = transaction(&web, &["outbox"], IdbTransactionMode::Readwrite) else {
        return;
    };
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
        if let Some(raw) = v.as_string()
            && let Some(cur) = parse_idb_lease(&raw)
            && cur.owner.as_deref() == Some(owner.as_str())
            && cur.fence == Some(fence)
        {
            let _ = rows.delete(&lease_key);
        }
    });
}

pub(super) fn note_claim_started(server: &str) {
    IN_FLIGHT_CLAIMS.with(|m| {
        *m.borrow_mut().entry(server.to_owned()).or_insert(0) += 1;
    });
}

pub(super) fn note_claim_finished(server: &str) {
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

pub(crate) fn acquire_lease(server: &str, wake: Option<Box<dyn FnOnce() + Send>>) -> OutboxLease {
    DEFERRED_RELEASE.with(|d| d.borrow_mut().remove(server));
    let now = now_ms();
    let web_locks = !WEB_LOCKS_BROKEN.with(Cell::get) && has_web_locks();
    let (status, effect) = LEASES.with(|map| {
        let mut g = map.borrow_mut();
        let slot = g.entry(server.to_owned()).or_default();
        step_lease(
            &mut slot.state,
            LeaseEvent::Acquire {
                wake,
                now,
                web_locks,
            },
        )
    });
    match effect {
        LeaseEffect::None => {}
        LeaseEffect::RequestLock { token } => {
            let controller = new_abort_controller();
            if !controller.is_undefined() {
                LEASES.with(|map| {
                    let mut g = map.borrow_mut();
                    if let Some(slot) = g.get_mut(server) {
                        let _ = step_lease(
                            &mut slot.state,
                            LeaseEvent::LockController {
                                token,
                                controller: controller.clone(),
                            },
                        );
                    }
                });
            }
            let srv = server.to_owned();
            let on_settled =
                Closure::once_into_js(move |granted: bool, release: JsValue, aborted: bool| {
                    let event = if granted {
                        match release.dyn_into::<js_sys::Function>() {
                            Ok(release) => LeaseEvent::LockGranted { token, release },
                            Err(_) => LeaseEvent::LockFailed { token },
                        }
                    } else {
                        if !aborted {
                            WEB_LOCKS_BROKEN.with(|c| c.set(true));
                        }
                        LeaseEvent::LockFailed { token }
                    };
                    let (_, eff) = LEASES.with(|map| {
                        let mut g = map.borrow_mut();
                        let slot = g.entry(srv.clone()).or_default();
                        step_lease(&mut slot.state, event)
                    });
                    run_post_effect(&srv, eff);
                });
            request_web_lock(&lock_name(server), &controller, on_settled.unchecked_ref());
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
pub(crate) fn release_lease(server: &str) {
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
        let Some(slot) = g.get_mut(server) else {
            return LeaseEffect::None;
        };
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
        LeaseEffect::AbortLock(controller) => abort_controller(&controller),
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
