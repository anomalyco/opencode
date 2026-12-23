//! Lazy Wasm split loader (`#[rune::split("cold_pack")]`) for `opencode-feature-cold-pack`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop runs
//! eagerly; unsplit `wasm32` calls `super::install_eager`. `BackgroundNoticeFeature::register`
//! wires [`setup_waker`] before Frame 0 (`apps/web` never calls `scheduler.run_close`). Transient
//! failures retain the waker and retry via `SplitSlot::retry` after bounded exponential backoff
//! (`60–300 s`, up to `8` automatic retries, then on fresh demand once cooldown elapses); only
//! `Ready` or `SplitError::Stale` permanently settles the slot and releases its wakers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` under split `wasm32`.
#![deny(unsafe_code)]

use std::{cell::{Cell, RefCell}, sync::Arc, time::Duration};

use opencode_feature_cold_pack::split::{
    has_request, mark_failed_stale, mark_loading, mark_retry_backoff, mark_retryable,
    register_wake, take_request,
};
use opencode_kernel::{KernelBuilder, Slot};
use rune::{Tracked, Tx, WakeKey, Waker, split::{SplitSlot, slot}};

use super::super::poll::ColdPackProbe;
use crate::App;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app,
};

/// Unique even ASCII `WakeKey` (`b"coldpckp"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1` keys).
const COLD_PACK_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x636f_6c64_7063_6b70);
const MAX_RETRY_ATTEMPTS: u32 = 8;
const RETRY_BASE_SECS: f64 = 60.0;
const RETRY_MAX_SECS: f64 = 300.0;

/// Per-window split slot (`0` new `App` fields; allocated lazily on first pack/unpack demand).
static COLD_PACK_SPLIT: Slot<ColdPackSplit> = Slot::new_untracked_mut();
thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static SETTLED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy)]
pub(super) struct ColdPackModule { install_hooks: fn() }

mod loader {
    use opencode_feature_cold_pack::split::install_hooks;
    use super::ColdPackModule;

    fn build_module() -> ColdPackModule { ColdPackModule { install_hooks } }
    #[rune::split("cold_pack")]
    pub(super) async fn load_cold_pack_module() -> ColdPackModule { build_module() }
}

struct ColdPackSplit {
    slot: SplitSlot<ColdPackModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    stale_waker_set: bool,
    wake_gate: Arc<WakeGate>,
    pending_retry: bool,
    retry_after: Option<f64>,
    retry_attempt: u32,
}

impl Default for ColdPackSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_cold_pack_module).with_wake_key(COLD_PACK_SPLIT_WAKE_KEY),
            phase: LoadPhase::Idle, schedule_poll: None, stale_waker_set: false,
            wake_gate: Arc::default(), pending_retry: false, retry_after: None, retry_attempt: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool }, Ready(ColdPackModule) }

fn slot_ref(s: &App) -> Option<&ColdPackSplit> { s.kernel.slots.try_untracked(&COLD_PACK_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut ColdPackSplit> { s.kernel.slots.try_get_mut_untracked(&COLD_PACK_SPLIT) }
fn slot_init(s: &mut App) -> &mut ColdPackSplit { s.kernel.slots.get_or_default_mut_untracked(&COLD_PACK_SPLIT) }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
fn is_stale(st: &ColdPackSplit) -> bool { matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) }
fn retry_due(st: &ColdPackSplit, now: f64) -> bool { matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending_retry && is_due(st.retry_after, now) }

fn next_wake(st: &ColdPackSplit) -> Option<f64> {
    if (st.slot.is_loading() && !st.slot.is_waiting_retry()) || (st.phase.is_requested() && st.slot.is_waiting_retry()) {
        return st.slot.next_wake_at();
    }
    (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending_retry).then_some(st.retry_after).flatten()
}

fn wake_from_cold_pack() { if let Some(wake) = HOST_WAKE.with(|c| c.borrow().clone()) { wake(); } }

fn settle(s: &mut App, tx: &mut Tx) {
    SETTLED.set(true);
    HOST_WAKE.with(|c| *c.borrow_mut() = None);
    if let Some(st) = slot_mut(s) {
        st.wake_gate.disarm();
        st.schedule_poll = None;
        st.slot.clear_waker();
    }
    tx.cancel_wake(COLD_PACK_SPLIT_WAKE_KEY);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    match valid { Some(d) => tx.wake_at_key(COLD_PACK_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(COLD_PACK_SPLIT_WAKE_KEY) }
}

fn ensure_waker(s: &mut App) {
    register_wake(wake_from_cold_pack);
    let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll { return; }
    let schedule = HOST_WAKE.with(|c| c.borrow().clone()).unwrap_or_else(|| {
        let built = build_poll_waker(s, poll);
        HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&built)));
        built
    });
    let st = slot_init(s);
    st.wake_gate.disarm();
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

/// Registers the one-time window setup hook wiring `cold_pack` load requests onto `App::deliverer()`.
pub(crate) fn register(builder: &mut KernelBuilder<App>) { builder.add_setup("cold_pack.waker", setup_waker); }

fn setup_waker(s: &mut App, waker: Waker) {
    if SETTLED.get() { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = build_poll_waker(s, poll);
    HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&schedule)));
    register_wake(wake_from_cold_pack);
    let pending_slot = slot_mut(s).is_some_and(|st| {
        st.wake_gate.disarm();
        (st.stale_waker_set, st.schedule_poll) = (true, Some(Arc::clone(&schedule)));
        st.slot.set_waker(Arc::clone(&schedule));
        st.phase != LoadPhase::Initialized
            && (is_stale(st) || st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
                || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some() || st.pending_retry)
    });
    if pending_slot || has_request() { schedule(); }
}

fn needs_poll_step(st: &ColdPackSplit, load_req: bool, now: f64) -> bool {
    let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
    let recorded = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
    let want_start = !waiting && ((load_req && st.phase == LoadPhase::Idle) || retry_due(st, now)
        || (st.phase.is_requested() && (st.slot.is_idle() || failed_stale == Some(false))));
    want_start || (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now))
        || (failed_stale.is_some() && failed_stale != recorded) || st.slot.value().is_some()
}

fn record_failure(st: &mut ColdPackSplit, stale: bool, now: f64) -> Outcome {
    st.phase = LoadPhase::Failed { stale };
    st.wake_gate.disarm();
    if stale {
        (st.pending_retry, st.retry_after) = (false, None);
    } else if !now.is_finite() || st.retry_attempt >= MAX_RETRY_ATTEMPTS {
        (st.pending_retry, st.retry_attempt) = (false, 0);
        st.retry_after = now.is_finite().then(|| now + RETRY_MAX_SECS).filter(|d| d.is_finite());
        mark_retryable();
    } else {
        let delay = (RETRY_BASE_SECS * f64::from(1u32 << st.retry_attempt.min(3))).min(RETRY_MAX_SECS);
        st.retry_after = Some(now + delay).filter(|d| d.is_finite());
        st.pending_retry = st.retry_after.is_some();
        st.retry_attempt = st.retry_attempt.saturating_add(1);
        if st.pending_retry { mark_retry_backoff(); } else { mark_retryable(); }
    }
    Outcome::Failed { stale }
}

fn step_slot(st: &mut ColdPackSplit, load_req: bool, now: f64, tx: &mut Tx) -> Outcome {
    if is_stale(st) { return record_failure(st, true, now); }
    if st.phase == LoadPhase::Idle && load_req {
        st.phase = LoadPhase::Requested { retry: false };
        mark_loading();
    } else if retry_due(st, now) {
        (st.pending_retry, st.retry_after, st.phase) = (false, None, LoadPhase::Requested { retry: true });
        st.wake_gate.disarm();
        mark_loading();
    }
    let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
    let drove = match (st.phase, waiting) {
        (LoadPhase::Requested { .. }, false) if st.slot.is_idle() => { st.phase = LoadPhase::Requested { retry: false }; st.slot.load(tx) }
        (LoadPhase::Requested { retry: true }, false) if failed_stale == Some(false) => { st.phase = LoadPhase::Requested { retry: false }; st.slot.retry(tx) }
        _ => false,
    };
    let waiting_now = st.slot.is_waiting_retry();
    if !drove && ((!waiting_now && st.slot.is_loading()) || (waiting_now && is_due(st.slot.next_wake_at(), now)) || st.slot.value().is_some()) {
        let _polled = st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() {
        (st.phase, st.pending_retry, st.retry_after, st.retry_attempt) = (LoadPhase::Initialized, false, None, 0);
        return Outcome::Ready(module);
    }
    slot_failed_stale(&st.slot).map_or(Outcome::Pending, |stale| record_failure(st, stale, tx.clock()))
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if SETTLED.get() { return false; }
    let (load_req, now) = (take_request(), tx.clock());
    if load_req && let Some(st) = slot_mut(s) && matches!(st.phase, LoadPhase::Failed { stale: false }) && !st.pending_retry {
        st.pending_retry = true;
        mark_retry_backoff();
    }
    match slot_ref(s) {
        None if !load_req => return false,
        Some(st) if st.phase == LoadPhase::Initialized => { settle(s, tx); return false; }
        Some(st) if is_stale(st) => { mark_failed_stale(); settle(s, tx); return false; }
        Some(st) if !needs_poll_step(st, load_req, now) => { sync_wake(s, tx, next_wake(st), now); return false; }
        _ => {}
    }
    ensure_waker(s);
    match step_slot(slot_init(s), load_req, now, tx) {
        Outcome::Pending | Outcome::Failed { stale: false } => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        Outcome::Failed { stale: true } => { mark_failed_stale(); settle(s, tx); false }
        Outcome::Ready(module) => {
            settle(s, tx);
            (module.install_hooks)();
            Tracked::untracked(&s.pages).cold_pack_probe.set(ColdPackProbe::Unknown);
            let mut has_parked = false;
            s.checkout.for_each_parked(|_, pages, _, _| { has_parked = true; pages.cold_pack_probe.set(ColdPackProbe::Unknown); });
            if has_parked { crate::tick::note_bg_server_stream_backlog(s, tx); }
            tx.wake_after(Duration::ZERO);
            wake_app(s);
            true
        }
    }
}
