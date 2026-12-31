//! Lazy Wasm split loader (`#[rune::split("theme_icons")]`) for `rune_theme_opencode::icons::ALL`
//! (`151` deferred icons beyond the `16` eager Frame-0 entries in `opencode_plugin_runtime::icons`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds register `lookup_all_theme_icons` synchronously without this module.
//! `NavigationFeature::register` wires [`setup_waker`] before Frame 0 (`apps/web` never calls
//! close hooks). Transient failures retry via `SplitSlot::retry` with bounded exponential backoff
//! (`60–300 s`, up to `8` retries, inner `SplitSlot` retries disabled); `Ready`,
//! `SplitError::Stale`, or retry exhaustion permanently settles the slot and releases its wakers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` under split `wasm32`.
#![deny(unsafe_code)]

use std::{cell::RefCell, sync::Arc};

use opencode_kernel::Slot;
use opencode_plugin_runtime::icons::{
    ThemeIconLoadState, has_theme_icon_lookup, has_theme_icon_request, register_theme_icon_waker,
    set_theme_icon_load_state, take_theme_icon_request,
};
use rune::split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot_with};
use rune::{Tracked, Tx, WakeKey, Waker};

use crate::App;
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app};

/// Unique even ASCII `WakeKey` (`b"thm_icn0"`, LSB `0`, disjoint from odd `cold_pack` keys,
/// dynamic `fetch_add(2)` allocators, and all other split wake keys).
const THEME_ICONS_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x7468_6d5f_6963_6e30);
const MAX_RETRY_ATTEMPTS: u32 = 8;
const RETRY_BASE_SECS: f64 = 60.0;
const RETRY_MAX_SECS: f64 = 300.0;

/// Per-window split slot (`0` new `App` fields; allocated lazily on first non-eager icon miss).
static THEME_ICONS_SPLIT: Slot<ThemeIconsSplit> = Slot::new_untracked_mut();

enum HostWake { Unset, Ready(Waker), Settled }

thread_local! {
    static HOST_WAKE: RefCell<HostWake> = const { RefCell::new(HostWake::Unset) };
}

#[derive(Clone, Copy)]
struct ThemeIconsModule { install: fn() }

mod loader {
    use opencode_plugin_runtime::icons::{lookup_all_theme_icons, register_theme_icon_lookup};
    use super::ThemeIconsModule;

    fn install_impl() { register_theme_icon_lookup(lookup_all_theme_icons); }
    fn build_module() -> ThemeIconsModule { ThemeIconsModule { install: install_impl } }

    #[rune::split("theme_icons")]
    pub(super) async fn load_theme_icons_module() -> ThemeIconsModule { build_module() }
}

/// Explicit retry/load state machine for the `theme_icons` split chunk.
#[derive(Clone, Copy, Default)]
enum RetryState { #[default] Idle, InFlight { attempt: u32 }, Scheduled { after: f64, attempt: u32 }, Terminal }

struct ThemeIconsSplit {
    slot: SplitSlot<ThemeIconsModule>,
    retry: RetryState,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
}

impl Default for ThemeIconsSplit {
    fn default() -> Self {
        Self {
            slot: slot_with(DEFAULT_SPLIT_SLOT_OPTIONS.with_max_retries(0), loader::load_theme_icons_module)
                .with_wake_key(THEME_ICONS_SPLIT_WAKE_KEY),
            retry: RetryState::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Backoff, Terminal { stale: bool }, Ready(ThemeIconsModule) }

fn slot_ref(s: &App) -> Option<&ThemeIconsSplit> { s.kernel.slots.try_untracked(&THEME_ICONS_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut ThemeIconsSplit> { s.kernel.slots.try_get_mut_untracked(&THEME_ICONS_SPLIT) }
fn slot_init(s: &mut App) -> &mut ThemeIconsSplit { s.kernel.slots.get_or_default_mut_untracked(&THEME_ICONS_SPLIT) }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
fn is_settled() -> bool { HOST_WAKE.with(|cell| matches!(*cell.borrow(), HostWake::Settled)) }
fn wake_from_icons() { if let Some(wake) = ready_waker() { wake(); } }

fn ready_waker() -> Option<Waker> {
    HOST_WAKE.with(|cell| match &*cell.borrow() {
        HostWake::Ready(wake) => Some(Arc::clone(wake)),
        HostWake::Unset | HostWake::Settled => None,
    })
}

fn next_wake(st: &ThemeIconsSplit) -> Option<f64> {
    match st.retry {
        RetryState::InFlight { .. } => st.slot.next_wake_at(),
        RetryState::Scheduled { after, .. } => Some(after),
        RetryState::Idle | RetryState::Terminal => None,
    }
}

fn new_poll_waker(s: &App) -> Waker {
    let built = build_poll_waker(s, poll);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = HostWake::Ready(Arc::clone(&built)));
    built
}

fn attach_waker(st: &mut ThemeIconsSplit, schedule: Waker) {
    st.wake_gate.disarm();
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn settle(s: &mut App, tx: &mut Tx) {
    HOST_WAKE.with(|cell| *cell.borrow_mut() = HostWake::Settled);
    if let Some(st) = slot_mut(s) {
        (st.retry, st.schedule_poll) = (RetryState::Terminal, None);
        st.wake_gate.disarm();
        st.slot.clear_waker();
    }
    tx.cancel_wake(THEME_ICONS_SPLIT_WAKE_KEY);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    match valid { Some(d) => tx.wake_at_key(THEME_ICONS_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(THEME_ICONS_SPLIT_WAKE_KEY) }
}

fn ensure_waker(s: &mut App) {
    register_theme_icon_waker(wake_from_icons);
    if slot_ref(s).is_some_and(|st| st.schedule_poll.is_some()) { return; }
    if let Some(waker) = Tracked::untracked(&s.waker).clone() { rune::split::set_stale_build_waker(waker); }
    let schedule = ready_waker().unwrap_or_else(|| new_poll_waker(s));
    attach_waker(slot_init(s), schedule);
}

/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(crate) fn setup_waker(s: &mut App, waker: Waker) {
    if is_settled() || has_theme_icon_lookup() { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = new_poll_waker(s);
    register_theme_icon_waker(wake_from_icons);
    let pending_slot = slot_mut(s).is_some_and(|st| {
        attach_waker(st, Arc::clone(&schedule));
        matches!(st.retry, RetryState::InFlight { .. } | RetryState::Scheduled { .. })
            || st.slot.is_loading() || st.slot.is_waiting_retry()
            || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some()
    });
    if pending_slot || has_theme_icon_request() { schedule(); }
}

fn record_failure(st: &mut ThemeIconsSplit, stale: bool, attempt: u32, now: f64) -> Outcome {
    st.wake_gate.disarm();
    if stale || !now.is_finite() || attempt >= MAX_RETRY_ATTEMPTS {
        st.retry = RetryState::Terminal;
        return Outcome::Terminal { stale };
    }
    let delay = (RETRY_BASE_SECS * f64::from(1u32 << attempt.min(3))).min(RETRY_MAX_SECS);
    match Some(now + delay).filter(|d| d.is_finite()) {
        Some(after) => { st.retry = RetryState::Scheduled { after, attempt: attempt.saturating_add(1) }; Outcome::Backoff }
        None => { st.retry = RetryState::Terminal; Outcome::Terminal { stale: false } }
    }
}

fn step_slot(st: &mut ThemeIconsSplit, load_req: bool, now: f64, tx: &mut Tx) -> Outcome {
    let (attempt, drove) = match st.retry {
        RetryState::Terminal => return Outcome::Terminal { stale: slot_failed_stale(&st.slot) == Some(true) },
        RetryState::Idle if load_req => {
            st.retry = RetryState::InFlight { attempt: 0 };
            set_theme_icon_load_state(ThemeIconLoadState::Loading);
            (0, st.slot.is_idle() && st.slot.load(tx))
        }
        RetryState::Scheduled { after, attempt } if is_due(Some(after), now) => {
            st.retry = RetryState::InFlight { attempt };
            st.wake_gate.disarm();
            set_theme_icon_load_state(ThemeIconLoadState::Loading);
            (attempt, st.slot.retry(tx))
        }
        RetryState::InFlight { attempt } => (attempt, false),
        RetryState::Idle | RetryState::Scheduled { .. } => return Outcome::Pending,
    };
    let waiting = st.slot.is_waiting_retry();
    if !drove && ((!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now)) || st.slot.value().is_some()) {
        let _polled = st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() { st.retry = RetryState::Terminal; return Outcome::Ready(module); }
    slot_failed_stale(&st.slot).map_or(Outcome::Pending, |stale| record_failure(st, stale, attempt, tx.clock()))
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if is_settled() { return false; }
    if has_theme_icon_lookup() { settle(s, tx); return false; }
    let (load_req, now) = (take_theme_icon_request(), tx.clock());
    match slot_ref(s) {
        None if !load_req => return false,
        Some(st) if matches!(st.retry, RetryState::Terminal) => { settle(s, tx); return false; }
        Some(st) if matches!(st.retry, RetryState::Idle) && !load_req => return false,
        Some(st) if matches!(st.retry, RetryState::Scheduled { after, .. } if !is_due(Some(after), now)) => { sync_wake(s, tx, next_wake(st), now); return false; }
        _ => {}
    }
    ensure_waker(s);
    match step_slot(slot_init(s), load_req, now, tx) {
        Outcome::Pending => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        Outcome::Backoff => { set_theme_icon_load_state(ThemeIconLoadState::Failed { stale: false }); sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        Outcome::Terminal { stale } => { set_theme_icon_load_state(ThemeIconLoadState::Failed { stale }); settle(s, tx); false }
        Outcome::Ready(module) => {
            settle(s, tx);
            (module.install)();
            crate::plugin_host::contrib::bump();
            crate::plugin_host::bump_all_scopes();
            tx.invalidate_memos_by_prefix("");
            wake_app(s);
            true
        }
    }
}
