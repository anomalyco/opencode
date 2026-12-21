//! Lazy WebAssembly code-splitting boundary (`#[rune::split("cold_pack")]`) for
//! `opencode-feature-cold-pack`'s active cooldown packing, `ColdPackInspector` eligibility
//! evaluation, and cold-chunk unpacking/compression paths.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop runs
//! eagerly and unsplit `wasm32` installs hooks synchronously via `super::install_eager`.
//! `BackgroundNoticeFeature::register` wires [`setup_waker`] before Frame 0 (`apps/web` never
//! calls `scheduler.run_close`). Idle Frame-0 views and cooling tabs never allocate
//! [`COLD_PACK_SPLIT`] or fetch a chunk; the first due cooldown or cold-chunk/inspector demand
//! queues one coalesced `App::deliverer()` pass, downloads `cold_pack`, installs the `Copy`
//! function-pointer hook table, clears `cold_pack_probe`, and schedules an immediate wake.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use opencode_feature_cold_pack::split::{
    has_request, mark_failed, mark_loading, register_wake, take_request,
};
use opencode_kernel::{KernelBuilder, Slot};
use rune::split::{SplitSlot, slot};
use rune::{Tracked, Tx, WakeKey, Waker};

use super::super::poll::ColdPackProbe;
use crate::App;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app,
};

/// Unique even ASCII `WakeKey` (`b"coldpckp"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1`
/// hashed server keys, dynamic `fetch_add(2)` allocators, and all other split wake keys).
const COLD_PACK_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x636f_6c64_7063_6b70);

/// Per-window split slot (`0` new `App` fields; allocated lazily on first pack/unpack demand).
static COLD_PACK_SPLIT: Slot<ColdPackSplit> = Slot::new_untracked_mut();

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static SETTLED: Cell<bool> = const { Cell::new(false) };
}

/// `Copy` vtable returned across `#[rune::split("cold_pack")]`.
#[derive(Clone, Copy)]
pub(super) struct ColdPackModule {
    install_hooks: fn(),
}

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
}

impl Default for ColdPackSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_cold_pack_module).with_wake_key(COLD_PACK_SPLIT_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            stale_waker_set: false,
            wake_gate: Arc::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Failed, Ready(ColdPackModule) }

fn slot_ref(s: &App) -> Option<&ColdPackSplit> { s.kernel.slots.try_untracked(&COLD_PACK_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut ColdPackSplit> { s.kernel.slots.try_get_mut_untracked(&COLD_PACK_SPLIT) }
fn slot_init(s: &mut App) -> &mut ColdPackSplit { s.kernel.slots.get_or_default_mut_untracked(&COLD_PACK_SPLIT) }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }

fn wake_from_cold_pack() {
    if let Some(wake) = HOST_WAKE.with(|cell| cell.borrow().clone()) { wake(); }
}

fn settle(s: &mut App, tx: &mut Tx) {
    SETTLED.set(true);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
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
    match valid {
        Some(d) => tx.wake_at_key(COLD_PACK_SPLIT_WAKE_KEY, d),
        None => tx.cancel_wake(COLD_PACK_SPLIT_WAKE_KEY),
    }
}

fn ensure_waker(s: &mut App) {
    register_wake(wake_from_cold_pack);
    let (needs_poll, needs_stale) =
        slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll { return; }
    let schedule = HOST_WAKE.with(|cell| cell.borrow().clone()).unwrap_or_else(|| {
        let built = build_poll_waker(s, poll);
        HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&built)));
        built
    });
    let st = slot_init(s);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

/// Registers the one-time window setup hook wiring `cold_pack` load requests onto `App::deliverer()`.
pub(crate) fn register(builder: &mut KernelBuilder<App>) {
    builder.add_setup("cold_pack.waker", setup_waker);
}

fn setup_waker(s: &mut App, waker: Waker) {
    if SETTLED.get() { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = build_poll_waker(s, poll);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&schedule)));
    register_wake(wake_from_cold_pack);
    let pending_slot = slot_mut(s).is_some_and(|st| {
        st.stale_waker_set = true;
        st.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(Arc::clone(&schedule));
        st.phase.is_requested()
            || st.slot.is_loading()
            || st.slot.is_waiting_retry()
            || st.slot.value().is_some()
            || st.slot.is_failed()
    });
    if pending_slot || has_request() { schedule(); }
}

fn needs_poll_step(st: &ColdPackSplit, load_req: bool, now: f64) -> bool {
    let waiting_retry = st.slot.is_waiting_retry();
    let active_load = st.slot.is_loading() && !waiting_retry;
    let backoff_due = waiting_retry && is_due(st.slot.next_wake_at(), now);
    let want_start = (load_req && st.phase == LoadPhase::Idle)
        || (st.phase.is_requested() && st.slot.is_idle());
    want_start || active_load || backoff_due || st.slot.value().is_some() || st.slot.is_failed()
}

fn step_slot(st: &mut ColdPackSplit, load_req: bool, tx: &mut Tx) -> Outcome {
    if st.phase == LoadPhase::Idle && load_req {
        st.phase = LoadPhase::Requested { retry: false };
        mark_loading();
    }
    let drove = st.phase.is_requested() && st.slot.is_idle() && st.slot.load(tx);
    let waiting_retry = st.slot.is_waiting_retry();
    let should_poll = (!waiting_retry && st.slot.is_loading())
        || (waiting_retry && is_due(st.slot.next_wake_at(), tx.clock()))
        || st.slot.value().is_some();
    if !drove && should_poll {
        let _polled = st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() {
        st.phase = LoadPhase::Initialized;
        return Outcome::Ready(module);
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.phase = LoadPhase::Failed { stale };
        return Outcome::Failed;
    }
    Outcome::Pending
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if SETTLED.get() { return false; }
    let load_req = take_request();
    let now = tx.clock();
    match slot_ref(s) {
        None if !load_req => return false,
        Some(st) if st.phase == LoadPhase::Initialized || st.phase.is_failed() => {
            settle(s, tx);
            return false;
        }
        Some(st) if !needs_poll_step(st, load_req, now) => {
            let rearm = st.slot.is_waiting_retry().then(|| st.slot.next_wake_at()).flatten();
            sync_wake(s, tx, rearm, now);
            return false;
        }
        _ => {}
    }
    ensure_waker(s);
    match step_slot(slot_init(s), load_req, tx) {
        Outcome::Pending => {
            let due = slot_ref(s)
                .filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry())
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            false
        }
        Outcome::Failed => {
            mark_failed();
            settle(s, tx);
            false
        }
        Outcome::Ready(module) => {
            settle(s, tx);
            (module.install_hooks)();
            Tracked::untracked(&s.pages).cold_pack_probe.set(ColdPackProbe::Unknown);
            if s.checkout.keys_untracked_ref().nth(1).is_some() {
                crate::tick::note_bg_server_stream_backlog(s, tx);
            }
            tx.wake_after(Duration::ZERO);
            wake_app(s);
            true
        }
    }
}
