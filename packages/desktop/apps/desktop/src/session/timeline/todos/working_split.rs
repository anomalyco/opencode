//! Lazy Wasm split loader (`#[rune::split("stream_motion")]`) for `session_view::working`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds run `working` eagerly with zero hook indirection. `TimelineExtrasFeature`
//! wires [`setup_waker`] before Frame 0 (`apps/web` never calls `scheduler.run_close`). Transient
//! failures retain the waker and retry via `SplitSlot::retry` with bounded exponential backoff
//! (`60–300 s`, up to `8` automatic retries, inner `SplitSlot` retries disabled, then on fresh
//! demand once cooldown elapses); only
//! `Ready` or `SplitError::Stale` permanently settles the slot and releases its wakers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` under split `wasm32`.
#![deny(unsafe_code)]

use std::{cell::{Cell, RefCell}, sync::Arc, time::Duration};

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker, split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot_with}};
use session_view::working::split_bridge::{
    has_request, is_holding_any_turn, is_ready, mark_failed_stale, mark_loading,
    mark_retry_backoff, mark_retryable, register_wake, take_deferred, take_request,
};

use crate::App;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app,
};

/// Unique even ASCII `WakeKey` (`b"strm_mtl"`, LSB `0`, disjoint from odd `cold_pack` keys,
/// dynamic `fetch_add(2)` allocators, and all other split wake keys).
const STREAM_MOTION_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x7374_726d_5f6d_746c);
const MAX_RETRY_ATTEMPTS: u32 = 8;
const RETRY_BASE_SECS: f64 = 60.0;
const RETRY_MAX_SECS: f64 = 300.0;

/// Per-window split slot (`0` new `App` fields; allocated lazily on first active motion demand).
static STREAM_MOTION_SPLIT: Slot<StreamMotionSplit> = Slot::new_untracked_mut();
thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static SETTLED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy)]
pub(super) struct StreamMotionModule { install_hooks: fn() }

mod loader {
    use session_view::working::split_bridge::install_hooks;
    use super::StreamMotionModule;
    use crate::App;

    fn build_module() -> StreamMotionModule { StreamMotionModule { install_hooks: install_hooks::<App> } }
    #[rune::split("stream_motion")]
    pub(super) async fn load_stream_motion_module() -> StreamMotionModule { build_module() }
}

struct StreamMotionSplit {
    slot: SplitSlot<StreamMotionModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    stale_waker_set: bool,
    wake_gate: Arc<WakeGate>,
    pending_retry: bool,
    retry_after: Option<f64>,
    retry_attempt: u32,
}

impl Default for StreamMotionSplit {
    fn default() -> Self {
        Self {
            slot: slot_with(DEFAULT_SPLIT_SLOT_OPTIONS.with_max_retries(0), loader::load_stream_motion_module).with_wake_key(STREAM_MOTION_SPLIT_WAKE_KEY),
            phase: LoadPhase::Idle, schedule_poll: None, stale_waker_set: false,
            wake_gate: Arc::default(), pending_retry: false, retry_after: None, retry_attempt: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool }, Ready(StreamMotionModule) }

fn slot_ref(s: &App) -> Option<&StreamMotionSplit> { s.kernel.slots.try_untracked(&STREAM_MOTION_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut StreamMotionSplit> { s.kernel.slots.try_get_mut_untracked(&STREAM_MOTION_SPLIT) }
fn slot_init(s: &mut App) -> &mut StreamMotionSplit { s.kernel.slots.get_or_default_mut_untracked(&STREAM_MOTION_SPLIT) }
fn has_running(s: &App) -> bool { !Tracked::untracked(&s.running).is_empty() }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
fn is_stale(st: &StreamMotionSplit) -> bool { matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) }
fn retry_due(st: &StreamMotionSplit, now: f64) -> bool { matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending_retry && is_due(st.retry_after, now) }

fn next_wake(st: &StreamMotionSplit) -> Option<f64> {
    if (st.slot.is_loading() && !st.slot.is_waiting_retry()) || (st.phase.is_requested() && st.slot.is_waiting_retry()) {
        return st.slot.next_wake_at();
    }
    (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending_retry).then_some(st.retry_after).flatten()
}

fn wake_from_session_view() { if let Some(wake) = HOST_WAKE.with(|c| c.borrow().clone()) { wake(); } }

fn new_poll_waker(s: &App) -> Waker {
    let built = build_poll_waker(s, poll);
    HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&built)));
    built
}

fn attach_waker(st: &mut StreamMotionSplit, schedule: Waker) {
    st.wake_gate.disarm();
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn settle(s: &mut App, tx: &mut Tx) {
    SETTLED.set(true);
    HOST_WAKE.with(|c| *c.borrow_mut() = None);
    if let Some(st) = slot_mut(s) { st.wake_gate.disarm(); st.schedule_poll = None; st.slot.clear_waker(); }
    tx.cancel_wake(STREAM_MOTION_SPLIT_WAKE_KEY);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    match valid { Some(d) => tx.wake_at_key(STREAM_MOTION_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(STREAM_MOTION_SPLIT_WAKE_KEY) }
}

fn ensure_waker(s: &mut App) {
    register_wake(wake_from_session_view);
    let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll { return; }
    let existing = HOST_WAKE.with(|c| c.borrow().clone());
    let schedule = existing.unwrap_or_else(|| new_poll_waker(s));
    attach_waker(slot_init(s), schedule);
}

/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    if SETTLED.get() || is_ready() { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = new_poll_waker(s);
    register_wake(wake_from_session_view);
    let pending_slot = slot_mut(s).is_some_and(|st| {
        st.stale_waker_set = true;
        attach_waker(st, Arc::clone(&schedule));
        st.phase != LoadPhase::Initialized
            && (is_stale(st) || st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
                || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some() || st.pending_retry)
    });
    if pending_slot || has_request() || has_running(s) { schedule(); }
}

fn needs_poll_step(st: &StreamMotionSplit, load_req: bool, now: f64) -> bool {
    let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
    let recorded = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
    let want_start = !waiting && ((load_req && st.phase == LoadPhase::Idle) || retry_due(st, now)
        || (st.phase.is_requested() && (st.slot.is_idle() || failed_stale == Some(false))));
    want_start || (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now))
        || (failed_stale.is_some() && failed_stale != recorded) || st.slot.value().is_some()
}

fn record_failure(st: &mut StreamMotionSplit, stale: bool, now: f64) -> Outcome {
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

fn step_slot(st: &mut StreamMotionSplit, load_req: bool, now: f64, tx: &mut Tx) -> Outcome {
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

fn release_hold_if_dropped(s: &App, tx: &mut Tx, was_holding: bool) -> bool {
    if !was_holding || is_holding_any_turn() { return false; }
    tx.invalidate_memos_by_prefix("");
    Tracked::touch(&s.timeline_fx.working);
    tx.wake_after(Duration::ZERO);
    wake_app(s);
    true
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if SETTLED.get() || is_ready() { return false; }
    let was_holding = is_holding_any_turn();
    let load_req = take_request() || (slot_ref(s).is_none_or(|st| st.phase == LoadPhase::Idle) && has_running(s));
    let now = tx.clock();
    if load_req && let Some(st) = slot_mut(s) && matches!(st.phase, LoadPhase::Failed { stale: false }) && !st.pending_retry {
        st.pending_retry = true;
        if !is_due(st.retry_after, now) { mark_retry_backoff(); }
    }
    match slot_ref(s) {
        None if !load_req => return release_hold_if_dropped(s, tx, was_holding),
        Some(st) if st.phase == LoadPhase::Initialized => { settle(s, tx); return release_hold_if_dropped(s, tx, was_holding); }
        Some(st) if is_stale(st) => { mark_failed_stale(); settle(s, tx); return release_hold_if_dropped(s, tx, was_holding); }
        Some(st) if !needs_poll_step(st, load_req, now) => { sync_wake(s, tx, next_wake(st), now); return release_hold_if_dropped(s, tx, was_holding); }
        _ => {}
    }
    ensure_waker(s);
    match step_slot(slot_init(s), load_req, now, tx) {
        Outcome::Pending | Outcome::Failed { stale: false } => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); release_hold_if_dropped(s, tx, was_holding) }
        Outcome::Failed { stale: true } => { mark_failed_stale(); settle(s, tx); release_hold_if_dropped(s, tx, was_holding) }
        Outcome::Ready(module) => {
            settle(s, tx);
            (module.install_hooks)();
            let (deferred_render, deferred_sync) = take_deferred(s);
            let synced = (deferred_sync || has_running(s)) && session_view::working::sync(s, tx);
            if synced && let Some(sid) = s.active_session_id().map(str::to_owned) { s.tail_moves(&sid); }
            if deferred_render { tx.invalidate_memos_by_prefix(""); }
            if deferred_render || synced { Tracked::touch(&s.timeline_fx.working); tx.wake_after(Duration::ZERO); wake_app(s); }
            true
        }
    }
}
