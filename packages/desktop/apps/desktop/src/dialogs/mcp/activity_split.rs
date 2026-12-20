//! Lazy WebAssembly code-splitting boundary (`#[rune::split("activity_rows")]`) for
//! `session_view`'s timeline activity event rows (`activity/event_row.rs` rendering bodies and
//! `activity/shell_event.rs`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds bypass this module completely. `McpFeature::register` (registered
//! unconditionally on `wasm32` in `kernel.rs:249`) installs the `setup_waker` and `on_close`
//! hooks before Frame 0 with no new scheduled poll system. The first visible shell-event or
//! subagent row queues a single coalesced `jobs.poll` pass via `App::deliverer()`, downloads
//! `activity_rows`, installs the `Copy` function-pointer hook table inside `session_view`,
//! advances the readiness tokens, and invalidates cached memos once if any placeholder rendered.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kernel::Slot;
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::activity::event_row::ActivityRowsLoadState;
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::jobs::Apply;
use crate::surfaces::split::{
    LoadPhase, reload_browser_page, slot_failed_stale, toast_load_failure, wake_app,
};

/// Unique even ASCII `WakeKey` (`b"act_rowp"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1`
/// hashed keys, dynamic `0x0100_...`/`0x0200_...`/`0xD1..=0xD3` allocators, and all other split
/// wake keys).
const ACTIVITY_ROWS_WAKE_KEY: WakeKey = WakeKey::new(0x6163_745f_726f_7770);
const SURFACE_NAME: &str = "activity rows";

/// Per-window split slot (`0` new `App` fields; populated lazily on first activity-row request).
static ACTIVITY_ROWS_SPLIT: Slot<ActivityRowsSplit> = Slot::new_untracked_mut();

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    static WAKE_ARMED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_CANCEL_WAKE: Cell<bool> = const { Cell::new(false) };
}

/// `Copy` vtable containing the hook installer returned across `#[rune::split("activity_rows")]`.
#[derive(Clone, Copy)]
pub(super) struct ActivityRowsModule {
    install_hooks: fn() -> bool,
}

fn install_hooks_impl() -> bool {
    DetailsSplitBridge::activity_rows_install::<App>()
}

fn build_module() -> ActivityRowsModule {
    ActivityRowsModule { install_hooks: install_hooks_impl }
}

mod loader {
    use super::{ActivityRowsModule, build_module};

    #[rune::split("activity_rows")]
    pub(super) async fn load_activity_rows_module() -> ActivityRowsModule {
        build_module()
    }
}

struct ActivityRowsSplit {
    slot: SplitSlot<ActivityRowsModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker_set: bool,
    failure_toast_shown: bool,
}

impl Default for ActivityRowsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_activity_rows_module).with_wake_key(ACTIVITY_ROWS_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            stale_waker_set: false,
            failure_toast_shown: false,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending,
    Failed { stale: bool, show_toast: bool },
    Ready(ActivityRowsModule),
}

fn slot_ref(s: &App) -> Option<&ActivityRowsSplit> {
    s.kernel.slots.try_untracked(&ACTIVITY_ROWS_SPLIT)
}

fn slot_mut(s: &mut App) -> Option<&mut ActivityRowsSplit> {
    s.kernel.slots.try_get_mut_untracked(&ACTIVITY_ROWS_SPLIT)
}

fn slot_init(s: &mut App) -> &mut ActivityRowsSplit {
    s.kernel.slots.get_or_default_mut_untracked(&ACTIVITY_ROWS_SPLIT)
}

#[derive(Default)]
struct WakeGate {
    next_id: AtomicU64,
    armed_id: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

impl WakeGate {
    fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same
            && (self.armed_id.load(Ordering::Acquire) != 0
                || (self.failed.load(Ordering::Acquire) && !now_past_due))
        {
            return None;
        }
        let mut id = self.next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_id.store(id, Ordering::Release);
        Some(id)
    }

    fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    fn disarm(&self) {
        self.armed_id.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    fn take_fired(&self, id: u64) -> bool {
        self.armed_id.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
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

fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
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

fn wake_from_session_view() {
    let wake = HOST_WAKE.with(|cell| cell.borrow().clone());
    if let Some(wake) = wake {
        wake();
    }
}

fn reload_activity_rows(host: &mut dyn Any) {
    if !reload_browser_page() && let Some(s) = host.downcast_mut::<App>() {
        toast_load_failure(s, SURFACE_NAME, true);
    }
}

fn drain_cancel_wake(s: &mut App, tx: &mut Tx) {
    if !CLOSED.get() || !NEEDS_CANCEL_WAKE.replace(false) {
        return;
    }
    if let Some(st) = slot_ref(s) {
        st.wake_gate.disarm();
    }
    WAKE_ARMED.set(false);
    tx.cancel_wake(ACTIVITY_ROWS_WAKE_KEY);
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker and `wire_recovery_for::<App>` before
/// Frame 0 so cold-start activity rows trigger loading without a new scheduled poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    CLOSED.set(false);
    NEEDS_CANCEL_WAKE.set(false);
    rune::split::set_stale_build_waker(waker);
    let schedule = {
        let _paused = Paused::new();
        build_poll_waker(s, poll)
    };
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&schedule)));
    let pending_slot = if let Some(st) = slot_mut(s) {
        st.schedule_poll = Some(Arc::clone(&schedule));
        st.stale_waker_set = true;
        st.slot.set_waker(Arc::clone(&schedule));
        st.phase != LoadPhase::Initialized
            && (st.phase.is_requested()
                || st.slot.is_loading()
                || st.slot.is_waiting_retry()
                || st.slot.value().is_some()
                || slot_failed_stale(&st.slot).is_some())
    } else {
        false
    };
    DetailsSplitBridge::activity_rows_register_host::<App>(
        wake_from_session_view,
        reload_activity_rows,
    );
    if pending_slot || DetailsSplitBridge::activity_rows_has_request() {
        schedule();
    }
}

pub(super) fn on_close(s: &mut App) {
    HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
    let _discarded = DetailsSplitBridge::activity_rows_take_requests();
    CLOSED.set(true);
    let had_slot_wake = if let Some(st) = slot_mut(s) {
        st.wake_gate.disarm();
        st.slot.clear_waker();
        st.schedule_poll = None;
        st.slot.next_wake_at().is_some()
    } else {
        false
    };
    let had_wake = WAKE_ARMED.get() || had_slot_wake;
    if had_wake && !NEEDS_CANCEL_WAKE.replace(true) {
        let _paused = Paused::new();
        s.later(Box::new(drain_cancel_wake));
    }
}

fn ensure_waker(s: &mut App) {
    DetailsSplitBridge::activity_rows_register_host::<App>(
        wake_from_session_view,
        reload_activity_rows,
    );
    let (needs_poll, needs_stale) = slot_ref(s)
        .map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll {
        return;
    }
    let existing = HOST_WAKE.with(|cell| cell.borrow().clone());
    let schedule = existing.unwrap_or_else(|| {
        let _paused = Paused::new();
        let built = build_poll_waker(s, poll);
        HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&built)));
        built
    });
    let st = slot_init(s);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    if let Some(d) = valid {
        WAKE_ARMED.set(true);
        tx.wake_at_key(ACTIVITY_ROWS_WAKE_KEY, d);
    } else {
        WAKE_ARMED.set(false);
        tx.cancel_wake(ACTIVITY_ROWS_WAKE_KEY);
    }
}

fn drive_requested(st: &mut ActivityRowsSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false };
    if st.slot.is_waiting_retry() {
        return false;
    }
    if st.slot.is_idle() {
        st.phase = LoadPhase::Requested { retry: false };
        return st.slot.load(tx);
    }
    if retry && slot_failed_stale(&st.slot) == Some(false) {
        st.phase = LoadPhase::Requested { retry: false };
        return st.slot.retry(tx);
    }
    false
}

fn record_failure(st: &mut ActivityRowsSplit, stale: bool, changed: bool) -> (bool, Outcome) {
    let transitioned = st.phase != LoadPhase::Failed { stale };
    st.phase = LoadPhase::Failed { stale };
    st.wake_gate.disarm();
    DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Failed { stale });
    let show_toast = transitioned && !st.failure_toast_shown;
    st.failure_toast_shown |= show_toast;
    (changed || transitioned, Outcome::Failed { stale, show_toast })
}

fn step_slot(s: &mut App, load_req: bool, retry_req: bool, tx: &mut Tx) -> (bool, Outcome) {
    let st = slot_init(s);
    if matches!(st.phase, LoadPhase::Failed { stale: true })
        || slot_failed_stale(&st.slot) == Some(true)
    {
        return record_failure(st, true, false);
    }
    let mut changed = false;
    if st.phase == LoadPhase::Idle && load_req {
        st.phase = LoadPhase::Requested { retry: false };
        DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Loading);
        changed = true;
    } else if retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }) {
        st.failure_toast_shown = false;
        st.wake_gate.disarm();
        st.phase = LoadPhase::Requested { retry: true };
        DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Loading);
        changed = true;
    }
    let drove = drive_requested(st, tx);
    changed |= drove;
    if !drove && (st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()) {
        changed |= st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() {
        st.phase = LoadPhase::Initialized;
        st.failure_toast_shown = false;
        st.wake_gate.disarm();
        return (true, Outcome::Ready(module));
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        return record_failure(st, stale, changed);
    }
    (changed, Outcome::Pending)
}

fn needs_poll_step(st: Option<&ActivityRowsSplit>, load_req: bool, retry_req: bool, now: f64) -> bool {
    let Some(st) = st else { return load_req || retry_req };
    if st.phase == LoadPhase::Initialized {
        return false;
    }
    let waiting_retry = st.slot.is_waiting_retry();
    let active_load = st.slot.is_loading() && !waiting_retry;
    let backoff_due = waiting_retry
        && st.slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d));
    let failed_stale = slot_failed_stale(&st.slot);
    let recorded_stale = match st.phase {
        LoadPhase::Failed { stale } => Some(stale),
        LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Initialized => None,
    };
    let failed_unreported = failed_stale.is_some() && failed_stale != recorded_stale;
    let needs_drive = (load_req && st.phase == LoadPhase::Idle)
        || (retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }))
        || (st.phase.is_requested()
            && !waiting_retry
            && (st.slot.is_idle() || failed_stale == Some(false)));
    needs_drive || active_load || backoff_due || failed_unreported || st.slot.value().is_some()
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if CLOSED.get() {
        let _discarded = DetailsSplitBridge::activity_rows_take_requests();
        drain_cancel_wake(s, tx);
        return false;
    }
    let (load_req, retry_req) = DetailsSplitBridge::activity_rows_take_requests();
    let now = tx.clock();
    if !needs_poll_step(slot_ref(s), load_req, retry_req, now) {
        let rearm = slot_ref(s)
            .filter(|st| st.phase != LoadPhase::Initialized && st.slot.is_waiting_retry())
            .and_then(|st| st.slot.next_wake_at());
        sync_wake(s, tx, rearm, now);
        return false;
    }
    ensure_waker(s);
    let (changed, outcome) = step_slot(s, load_req, retry_req, tx);
    match outcome {
        Outcome::Ready(module) => {
            let deferred = (module.install_hooks)();
            DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Ready);
            if deferred {
                tx.invalidate_memos_by_prefix("");
            }
            sync_wake(s, tx, None, tx.clock());
            tx.instant();
            wake_app(s);
            true
        }
        Outcome::Failed { stale, show_toast } => {
            sync_wake(s, tx, None, tx.clock());
            if show_toast {
                toast_load_failure(s, SURFACE_NAME, stale);
            }
            if changed {
                wake_app(s);
            }
            changed
        }
        Outcome::Pending => {
            let due = slot_ref(s)
                .filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry())
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            if changed {
                wake_app(s);
            }
            changed
        }
    }
}
