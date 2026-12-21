//! Lazy Wasm split loader (`#[rune::split("disclosures")]`) for `session_view::disclosure` and
//! `recall::track_sticky_header`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds run `disclosure::{ops, scope, timers, retain}` and `recall::sticky` eagerly
//! with zero hook indirection. `FindFeature::register` wires [`setup_waker`] before Frame 0 with
//! no per-frame poll system; idle launches never allocate the slot or fetch the chunk. `SplitSlot`
//! uses `max_retries(0)` so [`LoadState`] owns the entire `1` initial + `8` bounded `60s -> 300s`
//! retry policy (`9` total attempts). After exhaustion and a `300s` cooldown, [`LoadState`] resets
//! to `Idle` for fresh demand without bypassing backoff or terminal `SplitError::Stale`.

// `deny` instead of `forbid`: `#[rune::split]` expands `unsafe_code` linker glue under split `wasm32`.
#![deny(unsafe_code)]

use std::{cell::RefCell, sync::Arc, time::Duration};
use opencode_kernel::Slot;
use rune::split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot_with};
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::disclosure::split_bridge::{
    has_request, is_ready, mark_cooling_down, mark_ready_for_demand, mark_stale, register_wake,
    take_request,
};
use crate::App;
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app};

/// Unique even ASCII `WakeKey` (`b"disclos0"`, LSB `0`, disjoint from odd `cold_pack` keys,
/// dynamic `fetch_add(2)` allocators, and all other split wake keys).
const DISCLOSURES_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x6469_7363_6c6f_7330);
const MAX_RETRY_ATTEMPTS: u8 = 8;
const RETRY_BASE_SECS: f64 = 60.0;
const RETRY_MAX_SECS: f64 = 300.0;

/// Per-window split slot (`0` new `App` fields; allocated lazily on first disclosure demand).
static DISCLOSURES_SPLIT: Slot<DisclosuresSplit> = Slot::new_untracked_mut();
enum HostWake { Unset, Ready(Waker), Settled }
thread_local! { static HOST_WAKE: RefCell<HostWake> = const { RefCell::new(HostWake::Unset) }; }

#[derive(Clone, Copy)]
struct DisclosuresModule { install_hooks: fn(), replay_pending: fn(&mut App, &mut Tx) -> (bool, bool) }

mod loader {
    use session_view::disclosure::split_bridge::{install_hooks, replay_pending};
    use super::DisclosuresModule;
    use crate::App;

    fn build_module() -> DisclosuresModule { DisclosuresModule { install_hooks: install_hooks::<App>, replay_pending: replay_pending::<App> } }
    #[rune::split("disclosures")]
    pub(super) async fn load_disclosures_module() -> DisclosuresModule { build_module() }
}

/// Single explicit lifecycle/retry state machine for the `disclosures` split chunk.
#[derive(Clone, Copy, Default)]
enum LoadState {
    #[default]
    Idle,
    InFlight { attempt: u8 },
    Scheduled { after: f64, attempt: u8 },
    Exhausted { cooldown_until: Option<f64> },
    Ready,
    Terminal,
}

struct DisclosuresSplit {
    slot: SplitSlot<DisclosuresModule>,
    state: LoadState,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
}

impl Default for DisclosuresSplit {
    fn default() -> Self {
        Self {
            slot: slot_with(DEFAULT_SPLIT_SLOT_OPTIONS.with_max_retries(0), loader::load_disclosures_module)
                .with_wake_key(DISCLOSURES_SPLIT_WAKE_KEY),
            state: LoadState::Idle, schedule_poll: None, wake_gate: Arc::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Exhausted, Stale, Settled, Ready(DisclosuresModule) }

fn slot_ref(s: &App) -> Option<&DisclosuresSplit> { s.kernel.slots.try_untracked(&DISCLOSURES_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut DisclosuresSplit> { s.kernel.slots.try_get_mut_untracked(&DISCLOSURES_SPLIT) }
fn slot_init(s: &mut App) -> &mut DisclosuresSplit { s.kernel.slots.get_or_default_mut_untracked(&DISCLOSURES_SPLIT) }
fn finite_after(now: f64, delay: f64) -> Option<f64> { now.is_finite().then_some(now + delay).filter(|d| d.is_finite()) }
fn is_due(after: f64, now: f64) -> bool { now.is_finite() && now >= after }
fn slot_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
fn is_settled() -> bool { HOST_WAKE.with(|c| matches!(*c.borrow(), HostWake::Settled)) }
fn wake_from_session_view() { if let Some(wake) = ready_waker() { wake(); } }
fn ready_waker() -> Option<Waker> {
    HOST_WAKE.with(|c| match &*c.borrow() { HostWake::Ready(wake) => Some(Arc::clone(wake)), HostWake::Unset | HostWake::Settled => None })
}
fn next_wake(st: &DisclosuresSplit) -> Option<f64> {
    match st.state {
        LoadState::InFlight { .. } => st.slot.next_wake_at(),
        LoadState::Scheduled { after, .. } => Some(after),
        LoadState::Exhausted { cooldown_until } => cooldown_until,
        LoadState::Idle | LoadState::Ready | LoadState::Terminal => None,
    }
}
fn new_poll_waker(s: &App) -> Waker {
    let built = build_poll_waker(s, poll);
    HOST_WAKE.with(|c| *c.borrow_mut() = HostWake::Ready(Arc::clone(&built)));
    built
}
fn attach_waker(st: &mut DisclosuresSplit, schedule: Waker) {
    st.wake_gate.disarm();
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}
fn settle(s: &mut App, tx: &mut Tx, final_state: LoadState) {
    HOST_WAKE.with(|c| *c.borrow_mut() = HostWake::Settled);
    if let Some(st) = slot_mut(s) {
        (st.state, st.schedule_poll) = (final_state, None);
        st.wake_gate.disarm();
        st.slot.clear_waker();
    }
    tx.cancel_wake(DISCLOSURES_SPLIT_WAKE_KEY);
}
fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    match valid { Some(d) => tx.wake_at_key(DISCLOSURES_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(DISCLOSURES_SPLIT_WAKE_KEY) }
}
fn ensure_waker(s: &mut App) {
    register_wake(wake_from_session_view);
    if slot_ref(s).is_some_and(|st| st.schedule_poll.is_some()) { return; }
    if let Some(waker) = Tracked::untracked(&s.waker).clone() { rune::split::set_stale_build_waker(waker); }
    let existing = ready_waker();
    let schedule = existing.unwrap_or_else(|| new_poll_waker(s));
    attach_waker(slot_init(s), schedule);
}

/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    if is_settled() || is_ready() { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = new_poll_waker(s);
    register_wake(wake_from_session_view);
    let pending_slot = slot_mut(s).is_some_and(|st| {
        attach_waker(st, Arc::clone(&schedule));
        matches!(st.state, LoadState::InFlight { .. } | LoadState::Scheduled { .. } | LoadState::Exhausted { cooldown_until: Some(_) })
            || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()
            || slot_failed_stale(&st.slot) == Some(true)
    });
    if pending_slot || has_request() { schedule(); }
}

fn drive_load(slot: &mut SplitSlot<DisclosuresModule>, tx: &mut Tx) -> bool {
    if slot.is_idle() { return slot.load(tx); }
    slot_failed_stale(slot) == Some(false) && slot.retry(tx)
}
fn record_failure(st: &mut DisclosuresSplit, stale: bool, attempt: u8, now: f64) -> Outcome {
    st.wake_gate.disarm();
    if stale { st.state = LoadState::Terminal; return Outcome::Stale; }
    if attempt >= MAX_RETRY_ATTEMPTS { st.state = LoadState::Exhausted { cooldown_until: finite_after(now, RETRY_MAX_SECS) }; return Outcome::Exhausted; }
    let delay = (RETRY_BASE_SECS * f64::from(1u32 << u32::from(attempt.min(3)))).min(RETRY_MAX_SECS);
    match finite_after(now, delay) {
        Some(after) => { st.state = LoadState::Scheduled { after, attempt: attempt.saturating_add(1) }; Outcome::Pending }
        None => { st.state = LoadState::Exhausted { cooldown_until: None }; Outcome::Exhausted }
    }
}
fn step_slot(st: &mut DisclosuresSplit, load_req: bool, now: f64, tx: &mut Tx) -> Outcome {
    let (attempt, drove) = match st.state {
        LoadState::Ready => return Outcome::Settled,
        LoadState::Terminal => return Outcome::Stale,
        LoadState::Idle if load_req => { st.state = LoadState::InFlight { attempt: 0 }; (0, !st.slot.is_waiting_retry() && drive_load(&mut st.slot, tx)) }
        LoadState::Scheduled { after, attempt } if is_due(after, now) => {
            st.state = LoadState::InFlight { attempt };
            st.wake_gate.disarm();
            (attempt, !st.slot.is_waiting_retry() && drive_load(&mut st.slot, tx))
        }
        LoadState::InFlight { attempt } => (attempt, false),
        LoadState::Idle | LoadState::Scheduled { .. } | LoadState::Exhausted { .. } => return Outcome::Pending,
    };
    let waiting = st.slot.is_waiting_retry();
    if !drove && ((!waiting && st.slot.is_loading()) || (waiting && slot_due(st.slot.next_wake_at(), now)) || st.slot.value().is_some()) {
        let _polled = st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() { st.state = LoadState::Ready; return Outcome::Ready(module); }
    if let Some(stale) = slot_failed_stale(&st.slot) { return record_failure(st, stale, attempt, tx.clock()); }
    if st.slot.is_idle() { return record_failure(st, false, attempt, tx.clock()); }
    Outcome::Pending
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if is_settled() { return false; }
    if is_ready() { settle(s, tx, LoadState::Ready); return false; }
    let (mut load_req, now) = (take_request(), tx.clock());
    let cooldown_reset = slot_mut(s).is_some_and(|st| {
        if let LoadState::Exhausted { cooldown_until: Some(until) } = st.state && is_due(until, now) {
            st.state = LoadState::Idle; st.wake_gate.disarm(); true
        } else { false }
    });
    if cooldown_reset {
        mark_ready_for_demand();
        sync_wake(s, tx, None, now);
        load_req |= take_request();
        if !load_req { return false; }
    }
    match slot_ref(s) {
        None if !load_req => return false,
        Some(st) if matches!(st.state, LoadState::Ready) => { settle(s, tx, LoadState::Ready); return false; }
        Some(st) if matches!(st.state, LoadState::Terminal) => { mark_stale(); settle(s, tx, LoadState::Terminal); return false; }
        Some(st) if matches!(st.state, LoadState::Idle) && !load_req => return false,
        Some(st) if matches!(st.state, LoadState::Scheduled { after, .. } if !is_due(after, now)) || matches!(st.state, LoadState::Exhausted { .. }) => {
            sync_wake(s, tx, next_wake(st), now); return false;
        }
        _ => {}
    }
    ensure_waker(s);
    match step_slot(slot_init(s), load_req, now, tx) {
        Outcome::Pending => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        Outcome::Exhausted => { mark_cooling_down(); sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        Outcome::Stale => { mark_stale(); settle(s, tx, LoadState::Terminal); false }
        Outcome::Settled => { settle(s, tx, LoadState::Ready); false }
        Outcome::Ready(module) => {
            settle(s, tx, LoadState::Ready);
            (module.install_hooks)();
            let (mutated, deferred_sticky) = (module.replay_pending)(s, tx);
            if mutated { Tracked::touch(&s.timeline_fx.expanded); }
            if deferred_sticky { Tracked::touch(&s.timeline_fx.ends); }
            if mutated || deferred_sticky { tx.invalidate_memos_by_prefix(""); tx.wake_after(Duration::ZERO); wake_app(s); }
            mutated || deferred_sticky
        }
    }
}
