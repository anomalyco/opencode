//! Coalesced `App::deliverer()` waker, `setTimeout` deadline gate, server-origin tracking, and
//! load-eligibility helpers for `#[rune::split("rune_mcp")]`
//! (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::client::DEFAULT_SERVER;
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx, Waker};

use super::super::background_busy_ready;
use crate::jobs::Apply;
use crate::servers::runtime::{same_peer_key, signed_out, with_runtime_listed, with_server_no_snap};
use crate::{App, Route, Source};

/// Maximum number of distinct busy servers tracked while the initial chunk load is pending.
pub(super) const MAX_PARKED_BUSY: usize = 16;

#[derive(Default)]
pub(super) struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

impl WakeGate {
    fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same
            && (self.armed_gen.load(Ordering::Acquire) != 0
                || (self.failed.load(Ordering::Acquire) && !now_past_due))
        {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub(super) fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    fn take_fired(&self, id: u64) -> bool {
        self.armed_gen
            .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

pub(super) fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = Mutex::new(s.deliverer());
    Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
            clear.store(false, Ordering::Release);
            let _polled = on_poll(app, tx);
        });
        match deliver.lock() {
            Ok(send) => send(job),
            Err(poisoned) => (poisoned.into_inner())(job),
        }
    })
}

pub(super) fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
    let Some(due) = due.filter(|d| d.is_finite()) else {
        gate.disarm();
        return;
    };
    if !now.is_finite() {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
    let gate_clone = Arc::clone(gate);
    let schedule = Arc::clone(schedule);
    let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
    let mut scheduled = false;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
            && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
            && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
        {
            scheduled = true;
            return;
        }
        let _resolved = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
    });
    if !scheduled {
        gate.mark_failed(id);
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) {
            schedule();
        }
    });
}

/// Exact server checkout identity and connection generation (`token.upgrade().is_some()`,
/// `Weak::ptr_eq`, and `!signed_out`) without rewriting keys to peer aliases.
pub(super) struct ServerOrigin {
    pub(super) requested: ServerKey,
    pub(super) resolved: ServerKey,
    base: String,
    token: Weak<()>,
}

impl ServerOrigin {
    pub(super) fn capture_active(s: &App) -> Option<Self> {
        let requested = s.checkout.active_untracked().clone();
        let Source::Live { server, .. } = Tracked::untracked(&s.source) else {
            return None;
        };
        if server_signed_out(&requested) {
            return None;
        }
        let resolved = s.checkout.resolve_server(&requested)?;
        if server_signed_out(&resolved)
            || !same_peer_key(&requested, &resolved)
            || requested != resolved
        {
            return None;
        }
        let token = s.server_jobs_token();
        token.upgrade()?;
        Some(Self { requested, resolved, base: server.base.clone(), token })
    }

    fn is_live_and_signed_in(&self) -> bool {
        self.token.upgrade().is_some()
            && !server_signed_out(&self.requested)
            && !server_signed_out(&self.resolved)
            && self.requested == self.resolved
            && same_peer_key(&self.requested, &self.resolved)
    }

    fn matches_active(&self, s: &App) -> bool {
        let cur = s.checkout.active_untracked();
        if !self.is_live_and_signed_in() || server_signed_out(cur) {
            return false;
        }
        let Source::Live { server, .. } = Tracked::untracked(&s.source) else {
            return false;
        };
        server.base.trim_end_matches('/') == self.base.trim_end_matches('/')
            && *cur == self.requested
            && *cur == self.resolved
            && same_peer_key(&self.resolved, cur)
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }

    pub(super) fn matches_shallow(&self, s: &App) -> bool {
        if !self.is_live_and_signed_in() {
            return false;
        }
        let Some(current) = s.checkout.resolve_server(&self.requested) else {
            return false;
        };
        if server_signed_out(&current)
            || current != self.requested
            || current != self.resolved
            || !same_peer_key(&self.requested, &current)
        {
            return false;
        }
        *s.checkout.active_untracked() != current || self.matches_active(s)
    }

    #[inline]
    fn matches_token(&self, key: &ServerKey, token: &Weak<()>) -> bool {
        self.requested == *key && Weak::ptr_eq(&self.token, token)
    }
}

pub(super) fn server_signed_out(key: &ServerKey) -> bool {
    signed_out(key)
        || with_runtime_listed(|entries, _| {
            entries.iter().any(|entry| {
                same_peer_key(&entry.key, key) && (entry.signed_out || signed_out(&entry.key))
            })
        })
}

pub(super) fn has_non_empty_dir(raw: &str) -> bool {
    !path::trim(raw.trim()).is_empty()
}

/// Whether the currently checked-out server is eligible to attach a `name=rune` client-MCP
/// WebSocket (mirrors `sync::mcp_active` plus `!server_signed_out` so `Phase::Unlisted`
/// signed-out halves that preserve `allow_send` do not trigger fetching the chunk).
pub(super) fn active_server_eligible(s: &App) -> bool {
    if crate::launch::waiting(s) || s.fixture_run.stage.is_some() {
        return false;
    }
    let Source::Live { server, allow_send, .. } = Tracked::untracked(&s.source) else {
        return false;
    };
    let active_ok = if crate::headless() {
        crate::flag("--client-mcp") && server.base != DEFAULT_SERVER
    } else {
        *allow_send
    };
    if !active_ok {
        return false;
    }
    !server_signed_out(s.checkout.active_untracked())
}

pub(super) fn has_active_busy_tab(s: &App, active: &ServerKey) -> bool {
    let tabs = Tracked::untracked(&s.tabs);
    if tabs.is_empty() || !background_busy_ready(s) {
        return false;
    }
    let busy_roots = s.busy_roots_untracked();
    tabs.iter().any(|t| {
        if t.is_draft() || t.server != *active || !busy_roots.contains(t.id.as_str()) {
            return false;
        }
        let dir = s
            .session_untracked(t.id.as_str())
            .map_or(t.directory.as_str(), |info| info.directory.as_str());
        has_non_empty_dir(dir)
    })
}

pub(super) fn has_parked_busy_tab(s: &App, key: &ServerKey) -> bool {
    Tracked::untracked(&s.tabs).iter().any(|t| {
        !t.is_draft()
            && t.server == *key
            && s.checkout.snap_busy(&t.server, &t.id)
            && has_non_empty_dir(t.directory.as_str())
    })
}

/// True when an already-eligible active server has at least one non-empty folder on the active
/// route or an actively busy tab on the active server.
pub(super) fn wants_load_for_eligible(s: &App) -> bool {
    let active = s.checkout.active_untracked();
    let tabs = Tracked::untracked(&s.tabs);
    match Tracked::untracked(&s.route) {
        Route::Session { server: route_srv, id }
            if route_srv == active
                && s.session_untracked(id.as_str())
                    .is_some_and(|info| has_non_empty_dir(info.directory.as_str())) =>
        {
            return true;
        }
        Route::Draft(id) => {
            let default_dir = Tracked::untracked(&s.default_dir);
            let dir = tabs
                .iter()
                .find(|t| t.id == *id)
                .map_or(default_dir.as_str(), |t| t.directory.as_str());
            if has_non_empty_dir(dir) {
                return true;
            }
        }
        Route::Session { .. } | Route::Home | Route::Automations => {}
    }
    has_active_busy_tab(s, active)
}

pub(super) fn has_live_parked_busy(s: &App, origins: &[ServerOrigin]) -> bool {
    let active = s.checkout.active_untracked();
    origins.iter().any(|o| {
        o.requested != *active
            && !same_peer_key(&o.resolved, active)
            && o.matches_shallow(s)
            && has_parked_busy_tab(s, &o.requested)
    })
}

pub(super) fn needs_record_active_busy(s: &App, origins: &[ServerOrigin]) -> bool {
    let active = s.checkout.active_untracked();
    let token = s.server_jobs_token();
    if token.upgrade().is_none()
        || origins.iter().any(|o| o.matches_token(active, &token))
        || !has_active_busy_tab(s, active)
    {
        return false;
    }
    s.checkout
        .resolve_server(active)
        .is_some_and(|resolved| resolved == *active && same_peer_key(active, &resolved))
}

pub(super) fn record_origin(list: &mut Vec<ServerOrigin>, origin: ServerOrigin) {
    if let Some(pos) = list.iter().position(|o| {
        o.requested == origin.requested || same_peer_key(&o.resolved, &origin.resolved)
    }) {
        list[pos] = origin;
        return;
    }
    if list.len() >= MAX_PARKED_BUSY {
        let _evicted = list.remove(0);
    }
    list.push(origin);
}

pub(super) fn capture_parked_origin(s: &mut App, key: &ServerKey) -> Option<ServerOrigin> {
    if server_signed_out(key) {
        return None;
    }
    let resolved = s.checkout.resolve_server(key)?;
    if server_signed_out(&resolved) || !same_peer_key(key, &resolved) || *key != resolved {
        return None;
    }
    if *s.checkout.active_untracked() == resolved {
        return ServerOrigin::capture_active(s);
    }
    with_server_no_snap(s, &resolved, |app| {
        (active_server_eligible(app) && has_active_busy_tab(app, &resolved))
            .then(|| ServerOrigin::capture_active(app))
            .flatten()
    })
    .flatten()
}

pub(super) fn seed_parked_busy(s: &mut App, origins: Vec<ServerOrigin>, sync_parked: fn(&mut App)) {
    let mut seeded: Vec<ServerKey> = Vec::new();
    for origin in origins {
        let active = s.checkout.active_untracked();
        if origin.requested == *active
            || same_peer_key(&origin.resolved, active)
            || seeded.iter().any(|k| *k == origin.requested || same_peer_key(k, &origin.resolved))
            || !origin.matches_shallow(s)
            || !has_parked_busy_tab(s, &origin.requested)
        {
            continue;
        }
        let ok = with_server_no_snap(s, &origin.requested, |app| {
            if origin.matches_active(app)
                && active_server_eligible(app)
                && has_active_busy_tab(app, &origin.resolved)
            {
                sync_parked(app);
                true
            } else {
                false
            }
        });
        if ok == Some(true) {
            seeded.push(origin.requested);
        }
    }
}
