//! Coalesced `App::deliverer()` waker, `setTimeout` deadline gate, server-stamped replay origin,
//! keyed wake constant, and retry backoff for `#[rune::split("narrow")]`
//! (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::{Tx, WakeKey, Waker};

use crate::App;
use crate::jobs::Apply;
use crate::surfaces::split::ActionOrigin;

/// Unique even ASCII `WakeKey` (`b"narrow\0\0"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1`
/// hashed keys, dynamic `0x0100_...`/`0x0200_...` allocators, and all other split wake keys).
pub(super) const NARROW_WAKE_KEY: WakeKey = WakeKey::new(0x6e61_7272_6f77_0000);
const RETRY_BASE_SECS: f64 = 5.0;
const RETRY_MAX_SECS: f64 = 60.0;

pub(super) fn backoff_secs(attempt: u32) -> f64 {
    (RETRY_BASE_SECS * f64::from(1u32 << attempt.min(4))).min(RETRY_MAX_SECS)
}

pub(super) fn schedule_later(s: &App, run: fn(&mut App, &mut Tx)) {
    let _paused = Paused::new();
    s.later(Box::new(run));
}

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
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

pub(super) fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = {
        let _paused = Paused::new();
        Mutex::new(s.deliverer())
    };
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
    let (gate_clone, schedule) = (Arc::clone(gate), Arc::clone(schedule));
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

/// `ActionOrigin` paired with the exact active `ServerKey` and live `ServerJobs` `Weak<()>` token
/// so deferred replay verifies `Weak::ptr_eq` against the current server generation rather than
/// relying solely on token liveness, base URL, and `same_peer_key`.
pub(super) struct StampedOrigin {
    origin: ActionOrigin,
    server: ServerKey,
    token: Weak<()>,
}

impl StampedOrigin {
    pub(super) fn capture(s: &App) -> Self {
        Self::capture_for_session(s, None)
    }

    pub(super) fn capture_for_session(s: &App, target_sid: Option<&str>) -> Self {
        Self {
            origin: ActionOrigin::capture_for_session(s, target_sid),
            server: s.checkout.active_untracked().clone(),
            token: s.server_jobs_token(),
        }
    }

    fn matches_server(&self, s: &App) -> bool {
        self.origin.matches_server(s)
            && *s.checkout.active_untracked() == self.server
            && self.token.upgrade().is_some()
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }

    pub(super) fn matches_target_session(&self, s: &App, sid: &str) -> bool {
        self.matches_server(s) && self.origin.matches_target_session(s, sid)
    }

    pub(super) fn matches_foreground(&self, s: &App) -> bool {
        self.matches_server(s) && self.origin.matches_foreground(s)
    }
}
