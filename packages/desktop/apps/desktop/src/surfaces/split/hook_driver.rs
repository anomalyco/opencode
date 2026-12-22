//! Shared non-generic driver for lazy WebAssembly hook-installer split boundaries (`#[rune::split]`).
//!
//! Each `*_split.rs` keeps its own `#[rune::split("<chunk>")]` loader, `Slot<HookSplitDriver>`,
//! thread-local [`HookSplitLocal`], and static [`HookSplitSpec`]; `SplitSlot<HookModule>`, waker
//! wiring, deadline gating, close handling, and poll transitions compile once in `app_bg.wasm`.

#![deny(unsafe_code)]

use std::{any::Any, cell::{Cell, RefCell}, pin::Pin, sync::Arc, thread::LocalKey};
use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker, split::{SplitError, SplitSlot, slot}, tracked::Paused};
use super::{WakeGate, arm_deadline, build_poll_waker, reload_browser_page, slot_failed_stale, toast_load_failure, wake_app};
use crate::App;

/// Type-erased `Copy` hook installer returned across a `#[rune::split]` boundary.
#[derive(Clone, Copy)]
pub(crate) struct HookModule(pub(crate) fn(&mut App, &mut Tx));

/// Boxed `!Send` future returned by a split module's loader entry wrapper.
pub(crate) type HookFuture = Pin<Box<dyn Future<Output = Result<HookModule, SplitError>>>>;

/// Whether repeated stale-build notices re-toast after the initial failure toast.
#[derive(Clone, Copy)]
pub(crate) enum StaleToast { Once, OnRetry, OnFlag(fn() -> bool) }

/// Failure and repaint policy for a [`HookSplitSpec`].
#[derive(Clone, Copy)]
pub(crate) enum HookMode {
    Retryable {
        surface: &'static str,
        stale_toast: StaleToast,
        on_failed: Option<fn(&mut App, &mut Tx, bool)>,
        on_retry_pending: Option<fn(&mut App, &mut Tx)>,
    },
    SilentSettle,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LocalState { #[default] Open, Closed, ClosedCancelPending, Settled }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DriverPhase { #[default] Idle, Requested { retry: bool }, Initialized, Failed { stale: bool, toast_shown: bool } }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StaleWaker { #[default] Unset, Set }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WakeTimer { #[default] Disarmed, Armed }
#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready(HookModule) }

/// Per-thread host-wake cell and lifecycle state paired with a [`HookSplitSpec`].
#[derive(Default)]
pub(crate) struct HookSplitLocal { host_wake: RefCell<Option<Waker>>, state: Cell<LocalState> }

impl HookSplitLocal {
    pub(crate) const fn new() -> Self { Self { host_wake: RefCell::new(None), state: Cell::new(LocalState::Open) } }
    fn wake(&self) { let w = self.host_wake.borrow().clone(); if let Some(w) = w { w(); } }
}

struct DriverState {
    slot: SplitSlot<HookModule>,
    phase: DriverPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker: StaleWaker,
    wake_timer: WakeTimer,
}

impl DriverState {
    fn new(load: fn() -> HookFuture, wake_key: WakeKey) -> Self {
        Self { slot: slot(load).with_wake_key(wake_key), phase: DriverPhase::Idle, schedule_poll: None, wake_gate: Arc::default(), stale_waker: StaleWaker::Unset, wake_timer: WakeTimer::Disarmed }
    }
    fn attach_waker(&mut self, schedule: Waker) { self.schedule_poll = Some(Arc::clone(&schedule)); self.slot.set_waker(schedule); }
    fn clear_waker(&mut self) { self.slot.clear_waker(); self.schedule_poll = None; }
    fn disarm(&mut self) { self.wake_gate.disarm(); self.wake_timer = WakeTimer::Disarmed; }
}

/// Per-window lazy hook-split slot state (`0` new `App` fields; populated on first demand).
#[derive(Default)]
pub(crate) struct HookSplitDriver { inner: Option<DriverState> }

impl HookSplitDriver {
    /// Disarms any armed deadline gate and detaches the in-flight slot's waker without clearing
    /// the thread-local host waker or `LocalState`.
    pub(crate) fn disarm(&mut self) {
        if let Some(st) = self.inner.as_mut() {
            st.disarm();
            st.clear_waker();
        }
    }
}

/// Reloads the page on stale-chunk recovery, or shows a stale-build failure toast when blocked.
pub(crate) fn reload_or_toast(host: &mut dyn Any, surface: &'static str) {
    if !reload_browser_page() && let Some(s) = host.downcast_mut::<App>() { toast_load_failure(s, surface, true); }
}

/// Invalidates cached timeline memos and marks the transaction instant.
pub(crate) fn invalidate_instant(tx: &mut Tx) { tx.invalidate_memos_by_prefix(""); tx.instant(); }

fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }

fn needs_poll_step(st: Option<&DriverState>, load_req: bool, retry_req: bool, now: f64) -> bool {
    let Some(st) = st else { return load_req || retry_req };
    if st.phase == DriverPhase::Initialized { return false; }
    let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
    let recorded = match st.phase { DriverPhase::Failed { stale, .. } => Some(stale), _ => None };
    let needs_drive = !waiting && ((load_req && st.phase == DriverPhase::Idle)
        || (retry_req && matches!(st.phase, DriverPhase::Failed { stale: false, .. }))
        || (matches!(st.phase, DriverPhase::Requested { .. }) && (st.slot.is_idle() || failed_stale == Some(false))));
    needs_drive || (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now))
        || (failed_stale.is_some() && failed_stale != recorded) || st.slot.value().is_some()
}

/// Static wiring descriptor for a lazy hook-installer split boundary.
pub(crate) struct HookSplitSpec {
    pub(crate) slot: &'static Slot<HookSplitDriver>,
    pub(crate) local: &'static LocalKey<HookSplitLocal>,
    pub(crate) wake_key: WakeKey,
    pub(crate) load: fn() -> HookFuture,
    pub(crate) poll_fn: fn(&mut App, &mut Tx) -> bool,
    pub(crate) register_host: fn(),
    pub(crate) has_request: fn() -> bool,
    pub(crate) take_requests: fn() -> (bool, bool),
    pub(crate) set_loading: fn(),
    pub(crate) set_failed: fn(bool),
    pub(crate) on_close_discard: Option<fn()>,
    pub(crate) mode: HookMode,
}

impl HookSplitSpec {
    fn state_ref<'a>(&self, s: &'a App) -> Option<&'a DriverState> { s.kernel.slots.try_untracked(self.slot)?.inner.as_ref() }
    fn state_mut<'a>(&self, s: &'a mut App) -> Option<&'a mut DriverState> { s.kernel.slots.try_get_mut_untracked(self.slot)?.inner.as_mut() }
    fn state_init<'a>(&self, s: &'a mut App) -> &'a mut DriverState {
        s.kernel.slots.get_or_default_mut_untracked(self.slot).inner.get_or_insert_with(|| DriverState::new(self.load, self.wake_key))
    }
    fn local_state(&self) -> LocalState { self.local.with(|l| l.state.get()) }
    fn set_local(&self, next: LocalState) { self.local.with(|l| l.state.set(next)); }
    fn discard_closed(&self) { let _discarded = (self.take_requests)(); if let Some(f) = self.on_close_discard { f(); } }
    fn clear_waker(&self, s: &mut App) { self.local.with(|l| *l.host_wake.borrow_mut() = None); if let Some(st) = self.state_mut(s) { st.clear_waker(); } }
    fn new_poll_waker(&self, s: &App) -> Waker {
        let built = { let _paused = Paused::new(); build_poll_waker(s, self.poll_fn) };
        self.local.with(|l| *l.host_wake.borrow_mut() = Some(Arc::clone(&built)));
        built
    }
    fn is_settled(&self, s: &App) -> bool {
        let settled = self.local_state() == LocalState::Settled || self.state_ref(s).is_some_and(|st| {
            matches!((self.mode, st.phase), (_, DriverPhase::Initialized) | (HookMode::SilentSettle, DriverPhase::Failed { .. }))
        });
        if settled { self.set_local(LocalState::Settled); }
        settled
    }
    fn drain_cancel_wake(&self, s: &mut App, tx: &mut Tx) {
        if self.local_state() != LocalState::ClosedCancelPending { return; }
        self.set_local(LocalState::Closed);
        if let Some(st) = self.state_mut(s) { st.disarm(); }
        tx.cancel_wake(self.wake_key);
    }
    fn ensure_waker(&self, s: &mut App) {
        (self.register_host)();
        let (needs_poll, needs_stale) = self.state_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), st.stale_waker == StaleWaker::Unset));
        if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
            rune::split::set_stale_build_waker(w);
            self.state_init(s).stale_waker = StaleWaker::Set;
        }
        if !needs_poll { return; }
        let existing = self.local.with(|l| l.host_wake.borrow().clone());
        // Bind before `state_init(s)` so `new_poll_waker(s)` does not overlap its `&mut App` borrow.
        let schedule = existing.unwrap_or_else(|| self.new_poll_waker(s));
        self.state_init(s).attach_waker(schedule);
    }
    fn sync_wake(&self, s: &mut App, tx: &mut Tx, due: Option<f64>, now: f64) {
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = self.state_mut(s) {
            match st.schedule_poll.as_ref() { Some(w) => arm_deadline(&st.wake_gate, w, valid, now), None => st.wake_gate.disarm() }
            st.wake_timer = if valid.is_some() { WakeTimer::Armed } else { WakeTimer::Disarmed };
        }
        match valid { Some(d) => tx.wake_at_key(self.wake_key, d), None => tx.cancel_wake(self.wake_key) }
    }
    fn record_failure(&self, st: &mut DriverState, stale: bool, changed: bool) -> (bool, Outcome) {
        let (transitioned, shown) = match st.phase { DriverPhase::Failed { stale: prev, toast_shown } => (prev != stale, toast_shown), _ => (true, false) };
        let show_toast = transitioned && !shown;
        st.phase = DriverPhase::Failed { stale, toast_shown: shown || show_toast };
        st.disarm();
        (self.set_failed)(stale);
        (changed || transitioned, Outcome::Failed { stale, show_toast })
    }
    fn step_slot(&self, s: &mut App, load_req: bool, retry_req: bool, tx: &mut Tx) -> (bool, Outcome) {
        let st = self.state_init(s);
        if matches!(st.phase, DriverPhase::Failed { stale: true, .. }) || slot_failed_stale(&st.slot) == Some(true) {
            return self.record_failure(st, true, false);
        }
        let mut changed = false;
        if st.phase == DriverPhase::Idle && load_req {
            (st.phase, changed) = (DriverPhase::Requested { retry: false }, true); (self.set_loading)();
        } else if retry_req && matches!(st.phase, DriverPhase::Failed { stale: false, .. }) {
            st.disarm(); (st.phase, changed) = (DriverPhase::Requested { retry: true }, true); (self.set_loading)();
        }
        let waiting = st.slot.is_waiting_retry();
        let drove = match (st.phase, waiting) {
            (DriverPhase::Requested { .. }, false) if st.slot.is_idle() => { st.phase = DriverPhase::Requested { retry: false }; st.slot.load(tx) }
            (DriverPhase::Requested { retry: true }, false) if slot_failed_stale(&st.slot) == Some(false) => { st.phase = DriverPhase::Requested { retry: false }; st.slot.retry(tx) }
            _ => false,
        };
        changed |= drove;
        let poll_now = (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), tx.clock())) || st.slot.value().is_some();
        if !drove && poll_now { changed |= st.slot.poll(tx); }
        if st.slot.next_wake_at().is_some() { st.wake_timer = WakeTimer::Armed; }
        if let Some(module) = st.slot.value().copied() { st.phase = DriverPhase::Initialized; st.disarm(); return (true, Outcome::Ready(module)); }
        if let Some(stale) = slot_failed_stale(&st.slot) { return self.record_failure(st, stale, changed); }
        (changed, Outcome::Pending)
    }
    pub(crate) fn wake(&self) { self.local.with(HookSplitLocal::wake); }
    pub(crate) fn setup_waker(&self, s: &mut App, waker: Waker) {
        if self.is_settled(s) { return; }
        self.set_local(LocalState::Open);
        rune::split::set_stale_build_waker(waker);
        let schedule = self.new_poll_waker(s);
        let pending = self.state_mut(s).is_some_and(|st| {
            st.stale_waker = StaleWaker::Set;
            st.attach_waker(Arc::clone(&schedule));
            if let DriverPhase::Failed { stale, .. } = st.phase { (self.set_failed)(stale); }
            matches!(st.phase, DriverPhase::Requested { .. }) || st.slot.is_loading()
                || st.slot.is_waiting_retry() || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some()
        });
        (self.register_host)();
        if pending || (self.has_request)() { schedule(); }
    }
    pub(crate) fn on_close(&'static self, s: &mut App) {
        self.discard_closed();
        self.local.with(|l| *l.host_wake.borrow_mut() = None);
        let prev = self.local_state();
        if prev == LocalState::Settled { if let Some(st) = self.state_mut(s) { st.clear_waker(); } return; }
        let had_wake = self.state_mut(s).is_some_and(|st| {
            let armed = st.wake_timer == WakeTimer::Armed || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
            st.disarm(); st.clear_waker(); armed
        });
        if !had_wake && prev != LocalState::ClosedCancelPending { self.set_local(LocalState::Closed); return; }
        self.set_local(LocalState::ClosedCancelPending);
        if prev != LocalState::ClosedCancelPending { let _paused = Paused::new(); s.later(Box::new(move |app, tx| self.drain_cancel_wake(app, tx))); }
    }
    pub(crate) fn poll(&self, s: &mut App, tx: &mut Tx) -> bool {
        match self.local_state() {
            LocalState::Settled => return false,
            LocalState::Closed | LocalState::ClosedCancelPending => { self.discard_closed(); self.drain_cancel_wake(s, tx); return false; }
            LocalState::Open if self.is_settled(s) => return false,
            LocalState::Open => {}
        }
        let (load_req, retry_req) = (self.take_requests)();
        if let HookMode::Retryable { surface, stale_toast, .. } = self.mode {
            let retoast = match stale_toast { StaleToast::Once => false, StaleToast::OnRetry => retry_req, StaleToast::OnFlag(take) => take() };
            if retoast && self.state_ref(s).is_some_and(|st| matches!(st.phase, DriverPhase::Failed { stale: true, .. })) {
                toast_load_failure(s, surface, true); wake_app(s); return true;
            }
        }
        let now = tx.clock();
        if !needs_poll_step(self.state_ref(s), load_req, retry_req, now) {
            if let Some(rearm) = self.state_ref(s).map(|st| st.slot.is_waiting_retry().then(|| st.slot.next_wake_at()).flatten()) { self.sync_wake(s, tx, rearm, now); }
            return false;
        }
        self.ensure_waker(s);
        let (changed, outcome) = self.step_slot(s, load_req, retry_req, tx);
        match outcome {
            Outcome::Ready(module) => {
                self.set_local(LocalState::Settled); self.clear_waker(s); self.sync_wake(s, tx, None, tx.clock());
                (module.0)(s, tx);
                if matches!(self.mode, HookMode::Retryable { .. }) { wake_app(s); }
                true
            }
            Outcome::Failed { stale, show_toast } => {
                self.sync_wake(s, tx, None, tx.clock());
                let HookMode::Retryable { surface, stale_toast, on_failed, .. } = self.mode else { self.set_local(LocalState::Settled); self.clear_waker(s); return false; };
                if stale && matches!(stale_toast, StaleToast::Once) { self.clear_waker(s); }
                if let Some(hook) = on_failed { hook(s, tx, changed); }
                if show_toast { toast_load_failure(s, surface, stale); }
                if changed { wake_app(s); }
                changed
            }
            Outcome::Pending => {
                let due = self.state_ref(s).filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry()).and_then(|st| st.slot.next_wake_at());
                self.sync_wake(s, tx, due, tx.clock());
                let HookMode::Retryable { on_retry_pending, .. } = self.mode else { return false };
                if retry_req && changed && let Some(hook) = on_retry_pending { hook(s, tx); }
                if changed { wake_app(s); }
                changed
            }
        }
    }
}
