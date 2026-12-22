//! Lazy WebAssembly code-splitting boundary (`#[rune::split("status_toasts")]`) for
//! `opencode_ui::toast` stack rendering, pulse easing, timer polling, and keyboard handlers.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds run `opencode_ui::toast` eagerly. `FreeLimitFeature::register` installs
//! [`setup_waker`] before Frame 0 with no new scheduled poll system. Idle Frame-0 windows never
//! allocate [`STATUS_TOASTS_SPLIT`] or trigger a chunk fetch; queued toasts remain in `s.toast`
//! and wake one coalesced `App::deliverer()` poll, download `status_toasts`, install the `Copy`
//! hook table, arm `TOAST_WAKE_KEY` for queued toasts, and touch `s.toast` to render immediately.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::{cell::RefCell, sync::Arc};

use opencode_kernel::Slot;
use opencode_ui::toast::split::{
    LoadState, has_request, install, is_ready, register_reload, register_wake, set_load_state,
    take_deferred_rendered, take_requests,
};
use rune::{Tracked, Tx, WakeKey, Waker, split::{SplitSlot, slot}};

use crate::App;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, reload_browser_page, slot_failed_stale,
    wake_app,
};

/// Unique even ASCII `WakeKey` (`b"ui_tstsp"`, LSB `0`, disjoint from odd `cold_pack` keys,
/// dynamic `fetch_add(2)` allocators, and all other split wake keys).
const TOAST_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x7569_5f74_7374_7370);

/// Per-window split slot (`0` new `App` fields; populated lazily on first toast).
static STATUS_TOASTS_SPLIT: Slot<StatusToastsSplit> = Slot::new_untracked_mut();
thread_local! { static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) }; }

#[derive(Clone, Copy)]
pub(super) struct StatusToastsModule { install_hooks: fn(&mut App, f64) }

fn build_module() -> StatusToastsModule { StatusToastsModule { install_hooks: install::<App> } }

mod loader {
    use super::{StatusToastsModule, build_module};
    #[rune::split("status_toasts")]
    pub(super) async fn load_status_toasts_module() -> StatusToastsModule { build_module() }
}

struct StatusToastsSplit {
    slot: SplitSlot<StatusToastsModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker_set: bool,
}

impl Default for StatusToastsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_status_toasts_module).with_wake_key(TOAST_SPLIT_WAKE_KEY),
            phase: LoadPhase::Idle, schedule_poll: None,
            wake_gate: Arc::default(), stale_waker_set: false,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool }, Ready(StatusToastsModule) }

fn slot_ref(s: &App) -> Option<&StatusToastsSplit> { s.kernel.slots.try_untracked(&STATUS_TOASTS_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut StatusToastsSplit> { s.kernel.slots.try_get_mut_untracked(&STATUS_TOASTS_SPLIT) }
fn slot_init(s: &mut App) -> &mut StatusToastsSplit { s.kernel.slots.get_or_default_mut_untracked(&STATUS_TOASTS_SPLIT) }
fn has_toasts(s: &App) -> bool { !Tracked::untracked(&s.toast).stack.entries().is_empty() }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }

fn wake_from_toast() {
    if let Some(wake) = HOST_WAKE.with(|cell| cell.borrow().clone()) { wake(); }
}

fn reload_page() {
    let _reloaded = reload_browser_page();
}

fn new_poll_waker(s: &App) -> Waker {
    let built = build_poll_waker(s, poll);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&built)));
    built
}

fn attach_waker(st: &mut StatusToastsSplit, schedule: Waker) {
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn clear_waker(s: &mut App) {
    HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
    if let Some(st) = slot_mut(s) { st.schedule_poll = None; st.slot.clear_waker(); }
}

/// Wires the `App::deliverer()` waker before Frame 0 with no scheduled poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    if is_ready() || slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = new_poll_waker(s);
    register_wake(wake_from_toast);
    register_reload(reload_page);
    let pending = slot_mut(s).is_some_and(|st| {
        st.stale_waker_set = true;
        attach_waker(st, Arc::clone(&schedule));
        if !has_request() && let LoadPhase::Failed { stale } = st.phase { set_load_state(LoadState::Failed { stale }); }
        st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
            || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some()
    });
    if pending || has_toasts(s) || has_request() { schedule(); }
}

fn ensure_waker(s: &mut App) {
    register_wake(wake_from_toast);
    register_reload(reload_page);
    let (needs_poll, needs_stale) =
        slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll { return; }
    let existing = HOST_WAKE.with(|cell| cell.borrow().clone());
    let schedule = existing.unwrap_or_else(|| new_poll_waker(s));
    attach_waker(slot_init(s), schedule);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    match valid { Some(d) => tx.wake_at_key(TOAST_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(TOAST_SPLIT_WAKE_KEY) }
}

fn record_failure(st: &mut StatusToastsSplit, stale: bool, changed: bool) -> (bool, Outcome) {
    let transitioned = st.phase != LoadPhase::Failed { stale };
    st.phase = LoadPhase::Failed { stale };
    st.wake_gate.disarm();
    set_load_state(LoadState::Failed { stale });
    (changed || transitioned, Outcome::Failed { stale })
}

fn step_slot(s: &mut App, load_req: bool, retry_req: bool, tx: &mut Tx) -> (bool, Outcome) {
    let st = slot_init(s);
    if matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) {
        return record_failure(st, true, false);
    }
    let mut changed = false;
    if st.phase == LoadPhase::Idle && load_req {
        (st.phase, changed) = (LoadPhase::Requested { retry: false }, true);
        set_load_state(LoadState::Loading);
    } else if retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }) {
        (st.phase, changed) = (LoadPhase::Requested { retry: true }, true);
        st.wake_gate.disarm();
        set_load_state(LoadState::Loading);
    }
    let waiting = st.slot.is_waiting_retry();
    let drove = match (st.phase, waiting) {
        (LoadPhase::Requested { .. }, false) if st.slot.is_idle() => { st.phase = LoadPhase::Requested { retry: false }; st.slot.load(tx) }
        (LoadPhase::Requested { retry: true }, false) if slot_failed_stale(&st.slot) == Some(false) => { st.phase = LoadPhase::Requested { retry: false }; st.slot.retry(tx) }
        _ => false,
    };
    changed |= drove;
    let poll_now = (!waiting && st.slot.is_loading())
        || (waiting && is_due(st.slot.next_wake_at(), tx.clock())) || st.slot.value().is_some();
    if !drove && poll_now { changed |= st.slot.poll(tx); }
    if let Some(module) = st.slot.value().copied() {
        st.phase = LoadPhase::Initialized;
        st.wake_gate.disarm();
        return (true, Outcome::Ready(module));
    }
    if let Some(stale) = slot_failed_stale(&st.slot) { return record_failure(st, stale, changed); }
    (changed, Outcome::Pending)
}

fn needs_poll_step(st: Option<&StatusToastsSplit>, load_req: bool, retry_req: bool, now: f64) -> bool {
    let Some(st) = st else { return load_req || retry_req };
    if st.phase == LoadPhase::Initialized { return false; }
    let waiting = st.slot.is_waiting_retry();
    let failed_stale = slot_failed_stale(&st.slot);
    let recorded = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
    let needs_drive = !waiting && ((load_req && st.phase == LoadPhase::Idle)
        || (retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }))
        || (st.phase.is_requested() && (st.slot.is_idle() || failed_stale == Some(false))));
    needs_drive || (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now))
        || (failed_stale.is_some() && failed_stale != recorded) || st.slot.value().is_some()
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if is_ready() || slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { return false; }
    let (load_req, retry_req) = take_requests();
    let want_load = load_req || (slot_ref(s).is_none_or(|st| st.phase == LoadPhase::Idle) && has_toasts(s));
    let now = tx.clock();
    if !needs_poll_step(slot_ref(s), want_load, retry_req, now) {
        if let Some(st) = slot_ref(s) {
            sync_wake(s, tx, st.slot.is_waiting_retry().then(|| st.slot.next_wake_at()).flatten(), now);
        }
        return false;
    }
    ensure_waker(s);
    let (changed, outcome) = step_slot(s, want_load, retry_req, tx);
    match outcome {
        Outcome::Ready(module) => {
            let done_now = tx.clock();
            (module.install_hooks)(s, done_now);
            sync_wake(s, tx, None, done_now);
            clear_waker(s);
            let deferred = take_deferred_rendered();
            let polled = crate::status_toast::poll(s, done_now, tx);
            if deferred || polled || has_toasts(s) {
                Tracked::touch(&s.toast);
                tx.invalidate_memos_by_prefix("");
                wake_app(s);
            }
            true
        }
        Outcome::Failed { stale } => {
            sync_wake(s, tx, None, tx.clock());
            if stale { clear_waker(s); }
            if changed {
                if take_deferred_rendered() || has_toasts(s) {
                    Tracked::touch(&s.toast);
                    tx.invalidate_memos_by_prefix("");
                }
                wake_app(s);
            }
            changed
        }
        Outcome::Pending => {
            let due = slot_ref(s).filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry()).and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            if changed { wake_app(s); }
            changed
        }
    }
}
