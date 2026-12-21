//! Lazy WebAssembly code-splitting boundary (`#[rune::split("secret_forms")]`) for
//! `session_view`'s `dock::secret`, `tools::secret`, and `question_row` renderers.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds run all three eagerly. `TimelineExtrasFeature::register` installs
//! [`setup_waker`] before Frame 0 so the first pending `env-secret` form, `request_secret` row,
//! or `question` row queues one coalesced `App::deliverer()` poll, loads `secret_forms`,
//! installs the `Copy` function-pointer hook table, and repaints mounted placeholders.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::{any::Any, cell::RefCell, sync::Arc};

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker, split::{SplitSlot, slot}, tracked::Paused};
use session_view::dock::secret::{
    SecretFormsLoadState, has_deferred, has_request, install_split_hooks, register_host,
    set_load_state, take_deferred, take_requests,
};

use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, reload_browser_page, slot_failed_stale,
    toast_load_failure, wake_app,
};
use crate::{App, question::QUESTION};

/// Unique even ASCII `WakeKey` (`b"secrfmsp"`, LSB `0`, disjoint from odd `cold_pack` keys,
/// dynamic allocators, and all other split wake keys).
const SECRET_FORMS_WAKE_KEY: WakeKey = WakeKey::new(0x7365_6372_666d_7370);
const SURFACE_NAME: &str = "secret and question forms";

/// Per-window split slot (`0` new `App` fields; allocated lazily on first request).
static SECRET_FORMS_SPLIT: Slot<SecretFormsSplit> = Slot::new_untracked_mut();
thread_local! { static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) }; }

#[derive(Clone, Copy)]
pub(super) struct SecretFormsModule { install_hooks: fn() }

fn build_module() -> SecretFormsModule { SecretFormsModule { install_hooks: install_split_hooks::<App> } }

mod loader {
    use super::{SecretFormsModule, build_module};
    #[rune::split("secret_forms")]
    pub(super) async fn load_secret_forms_module() -> SecretFormsModule { build_module() }
}

struct SecretFormsSplit {
    slot: SplitSlot<SecretFormsModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker_set: bool,
    failure_toast_shown: bool,
}

impl Default for SecretFormsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_secret_forms_module).with_wake_key(SECRET_FORMS_WAKE_KEY),
            phase: LoadPhase::Idle, schedule_poll: None, wake_gate: Arc::default(),
            stale_waker_set: false, failure_toast_shown: false,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready(SecretFormsModule) }

fn slot_ref(s: &App) -> Option<&SecretFormsSplit> { s.kernel.slots.try_untracked(&SECRET_FORMS_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut SecretFormsSplit> { s.kernel.slots.try_get_mut_untracked(&SECRET_FORMS_SPLIT) }
fn slot_init(s: &mut App) -> &mut SecretFormsSplit { s.kernel.slots.get_or_default_mut_untracked(&SECRET_FORMS_SPLIT) }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }

fn wake_from_session_view() {
    if let Some(wake) = HOST_WAKE.with(|cell| cell.borrow().clone()) { wake(); }
}

fn reload_secret_forms(host: &mut dyn Any) {
    if !reload_browser_page() && let Some(s) = host.downcast_mut::<App>() { toast_load_failure(s, SURFACE_NAME, true); }
}

fn new_poll_waker(s: &App) -> Waker {
    let _paused = Paused::new();
    let built = build_poll_waker(s, poll);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&built)));
    built
}

fn attach_waker(st: &mut SecretFormsSplit, schedule: Waker) {
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    if slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = new_poll_waker(s);
    let pending = slot_mut(s).is_some_and(|st| {
        st.stale_waker_set = true;
        attach_waker(st, Arc::clone(&schedule));
        if let LoadPhase::Failed { stale } = st.phase { set_load_state(SecretFormsLoadState::Failed { stale }); }
        st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
            || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some()
    });
    register_host(wake_from_session_view, reload_secret_forms);
    if pending || has_request() { schedule(); }
}

fn ensure_waker(s: &mut App) {
    register_host(wake_from_session_view, reload_secret_forms);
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
    match valid { Some(d) => tx.wake_at_key(SECRET_FORMS_WAKE_KEY, d), None => tx.cancel_wake(SECRET_FORMS_WAKE_KEY) }
}

fn invalidate_deferred(s: &App, tx: &mut Tx, (deferred, deferred_dock): (bool, bool)) {
    if deferred_dock && let Some(dock) = s.kernel.slots.try_untracked(&QUESTION) {
        dock.clear_rendered();
        s.kernel.slots.touch(&QUESTION);
    }
    if deferred || deferred_dock { tx.invalidate_memos_by_prefix(""); tx.instant(); }
}

fn record_failure(st: &mut SecretFormsSplit, stale: bool, changed: bool) -> (bool, Outcome) {
    let transitioned = st.phase != LoadPhase::Failed { stale };
    st.phase = LoadPhase::Failed { stale };
    st.wake_gate.disarm();
    set_load_state(SecretFormsLoadState::Failed { stale });
    let show_toast = transitioned && !st.failure_toast_shown;
    st.failure_toast_shown |= show_toast;
    (changed || transitioned, Outcome::Failed { stale, show_toast })
}

fn step_slot(s: &mut App, load_req: bool, retry_req: bool, tx: &mut Tx) -> (bool, Outcome) {
    let st = slot_init(s);
    if matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) {
        return record_failure(st, true, false);
    }
    let mut changed = false;
    if st.phase == LoadPhase::Idle && load_req {
        (st.phase, changed) = (LoadPhase::Requested { retry: false }, true);
        set_load_state(SecretFormsLoadState::Loading);
    } else if retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }) {
        (st.failure_toast_shown, st.phase, changed) = (false, LoadPhase::Requested { retry: true }, true);
        st.wake_gate.disarm();
        set_load_state(SecretFormsLoadState::Loading);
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
        (st.phase, st.failure_toast_shown) = (LoadPhase::Initialized, false);
        st.wake_gate.disarm();
        return (true, Outcome::Ready(module));
    }
    if let Some(stale) = slot_failed_stale(&st.slot) { return record_failure(st, stale, changed); }
    (changed, Outcome::Pending)
}

fn needs_poll_step(st: Option<&SecretFormsSplit>, load_req: bool, retry_req: bool, now: f64) -> bool {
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
    let (load_req, retry_req) = take_requests();
    let now = tx.clock();
    if !needs_poll_step(slot_ref(s), load_req, retry_req, now) {
        if let Some(st) = slot_ref(s) && st.phase != LoadPhase::Initialized {
            sync_wake(s, tx, st.slot.is_waiting_retry().then(|| st.slot.next_wake_at()).flatten(), now);
        }
        return false;
    }
    ensure_waker(s);
    let (changed, outcome) = step_slot(s, load_req, retry_req, tx);
    match outcome {
        Outcome::Ready(module) => {
            (module.install_hooks)();
            set_load_state(SecretFormsLoadState::Ready);
            sync_wake(s, tx, None, tx.clock());
            HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
            if let Some(st) = slot_mut(s) { st.schedule_poll = None; st.slot.clear_waker(); }
            invalidate_deferred(s, tx, take_deferred());
            tx.instant();
            wake_app(s);
            true
        }
        Outcome::Failed { stale, show_toast } => {
            sync_wake(s, tx, None, tx.clock());
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            if changed { invalidate_deferred(s, tx, has_deferred()); wake_app(s); }
            changed
        }
        Outcome::Pending => {
            let due = slot_ref(s).filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry()).and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            if retry_req && changed { invalidate_deferred(s, tx, has_deferred()); }
            if changed { wake_app(s); }
            changed
        }
    }
}
