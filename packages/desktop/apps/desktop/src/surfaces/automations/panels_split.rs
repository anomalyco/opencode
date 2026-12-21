//! Lazy WebAssembly split boundary (`#[rune::split("panel_chrome")]`) for `opencode-feature-panels`
//! open side-region chrome, pane frame/strip, context menus, and drag.
//!
//! Hosted in `AutomationsFeature::register` via `#[path = "panels_split.rs"]` from `adapter.rs`.
//! Unsplit `wasm32` calls `install_eager` synchronously inside `add_setup` before Frame 0. Split
//! `wasm32` registers `setup_waker` before Frame 0 (`0` new `App` fields, no poll system);
//! closed Frame-0 views never allocate the slot or fetch the chunk. Transient failures retry with
//! bounded backoff (`60s -> 300s`, up to 8 retries) while demand stays active; `SplitError::Stale` is terminal.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() { opencode_feature_panels::split_bridge::install_panel_chrome_hooks::<crate::App>(); }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use lazy::setup_waker;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy {
    use std::{cell::RefCell, sync::Arc};
    use opencode_feature_panels::split_bridge::{
        LoadState, has_deferred_rendered, has_request, install_panel_chrome_hooks, is_ready,
        register_host, set_load_state, take_deferred_rendered, take_requests,
    };
    use opencode_feature_panels::{SideMenu, bottom_open, side_open};
    use opencode_kernel::Slot;
    use rune::{Tracked, Tx, WakeKey, Waker, split::{SplitSlot, slot}};
    use crate::{App, panels::SIDE};
    use crate::surfaces::split::{
        LoadPhase, WakeGate, arm_deadline, build_poll_waker, reload_browser_page,
        slot_failed_stale, toast_load_failure, wake_app,
    };

    /// Unique even ASCII `WakeKey` (`b"pnl_chrl"`, LSB `0`, disjoint from all other split wake keys).
    const PANEL_CHROME_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x706e_6c5f_6368_726c);
    const SURFACE_NAME: &str = "panel chrome";
    const MAX_RETRY_ATTEMPTS: u32 = 8;
    const RETRY_BASE_SECS: f64 = 60.0;
    const RETRY_MAX_SECS: f64 = 300.0;
    static PANEL_CHROME_SPLIT: Slot<PanelChromeSplit> = Slot::new_untracked_mut();
    thread_local! { static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) }; }

    #[derive(Clone, Copy)]
    pub(super) struct PanelChromeModule { install_hooks: fn() }
    fn build_module() -> PanelChromeModule { PanelChromeModule { install_hooks: install_panel_chrome_hooks::<App> } }
    mod loader {
        use super::{PanelChromeModule, build_module};
        #[rune::split("panel_chrome")]
        pub(super) async fn load_panel_chrome_module() -> PanelChromeModule { build_module() }
    }

    struct PanelChromeSplit {
        slot: SplitSlot<PanelChromeModule>, phase: LoadPhase, schedule_poll: Option<Waker>,
        wake_gate: Arc<WakeGate>, stale_waker_set: bool, failure_toast_shown: bool,
        pending_retry: bool, retry_after: Option<f64>, retry_attempt: u32,
    }
    impl Default for PanelChromeSplit {
        fn default() -> Self {
            Self {
                slot: slot(loader::load_panel_chrome_module).with_wake_key(PANEL_CHROME_SPLIT_WAKE_KEY),
                phase: LoadPhase::Idle, schedule_poll: None, wake_gate: Arc::default(),
                stale_waker_set: false, failure_toast_shown: false, pending_retry: false,
                retry_after: None, retry_attempt: 0,
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready(PanelChromeModule) }

    fn slot_ref(s: &App) -> Option<&PanelChromeSplit> { s.kernel.slots.try_untracked(&PANEL_CHROME_SPLIT) }
    fn slot_mut(s: &mut App) -> Option<&mut PanelChromeSplit> { s.kernel.slots.try_get_mut_untracked(&PANEL_CHROME_SPLIT) }
    fn slot_init(s: &mut App) -> &mut PanelChromeSplit { s.kernel.slots.get_or_default_mut_untracked(&PANEL_CHROME_SPLIT) }
    fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
    fn is_stale(st: &PanelChromeSplit) -> bool { matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) }
    fn retry_due(st: &PanelChromeSplit, now: f64) -> bool { matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending_retry && is_due(st.retry_after, now) }
    fn has_demand(s: &App) -> bool {
        s.kernel.slots.try_untracked(&SIDE).is_some_and(|side| side.menu.is_open() || side.pane_drag.active() || side_open(s) || bottom_open(s))
    }
    fn dismiss_open_menu(s: &mut App) {
        if s.kernel.slots.try_untracked(&SIDE).is_some_and(|side| side.menu.is_open()) { s.kernel.slots.get_mut(&SIDE).menu = SideMenu::Closed; }
    }
    fn repaint(s: &App, tx: &mut Tx) { s.kernel.slots.touch(&SIDE); tx.invalidate_memos_by_prefix(""); tx.instant(); }
    fn next_wake(st: &PanelChromeSplit) -> Option<f64> {
        if (st.slot.is_loading() && !st.slot.is_waiting_retry()) || (st.phase.is_requested() && st.slot.is_waiting_retry()) { return st.slot.next_wake_at(); }
        (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending_retry).then_some(st.retry_after).flatten()
    }
    fn wake_from_panels() { if let Some(wake) = HOST_WAKE.with(|c| c.borrow().clone()) { wake(); } }
    fn reload_from_panels() { let _reloaded = reload_browser_page(); }
    fn new_poll_waker(s: &App) -> Waker {
        let built = build_poll_waker(s, poll);
        HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&built)));
        built
    }
    fn attach_waker(st: &mut PanelChromeSplit, schedule: Waker) {
        st.wake_gate.disarm(); st.schedule_poll = Some(Arc::clone(&schedule)); st.slot.set_waker(schedule);
    }
    fn settle(s: &mut App, tx: &mut Tx) {
        HOST_WAKE.with(|c| *c.borrow_mut() = None);
        if let Some(st) = slot_mut(s) {
            st.wake_gate.disarm(); st.schedule_poll = None; st.slot.clear_waker();
            (st.pending_retry, st.retry_after) = (false, None);
        }
        tx.cancel_wake(PANEL_CHROME_SPLIT_WAKE_KEY);
    }
    fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = slot_ref(s) {
            match st.schedule_poll.as_ref() { Some(sched) => arm_deadline(&st.wake_gate, sched, valid, now), None => st.wake_gate.disarm() }
        }
        match valid { Some(d) => tx.wake_at_key(PANEL_CHROME_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(PANEL_CHROME_SPLIT_WAKE_KEY) }
    }

    pub(super) fn setup_waker(s: &mut App, waker: Waker) {
        if is_ready() || slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { return; }
        rune::split::set_stale_build_waker(waker);
        let schedule = new_poll_waker(s);
        register_host(wake_from_panels, reload_from_panels);
        let pending = slot_mut(s).is_some_and(|st| {
            st.stale_waker_set = true; attach_waker(st, Arc::clone(&schedule));
            if !has_request() && let LoadPhase::Failed { stale } = st.phase { set_load_state(LoadState::Failed { stale }); }
            !matches!(st.phase, LoadPhase::Failed { stale: true }) && (is_stale(st) || st.phase.is_requested()
                || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()
                || slot_failed_stale(&st.slot).is_some() || st.pending_retry)
        });
        if pending || has_request() { schedule(); }
    }

    fn ensure_waker(s: &mut App) {
        register_host(wake_from_panels, reload_from_panels);
        let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
        if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
            rune::split::set_stale_build_waker(w); slot_init(s).stale_waker_set = true;
        }
        if !needs_poll { return; }
        let existing = HOST_WAKE.with(|c| c.borrow().clone());
        let schedule = existing.unwrap_or_else(|| new_poll_waker(s));
        attach_waker(slot_init(s), schedule);
    }

    fn record_failure(st: &mut PanelChromeSplit, stale: bool, now: f64, changed: bool) -> (bool, Outcome) {
        let transitioned = st.phase != LoadPhase::Failed { stale };
        st.phase = LoadPhase::Failed { stale }; st.wake_gate.disarm(); set_load_state(LoadState::Failed { stale });
        if stale { (st.pending_retry, st.retry_after) = (false, None); }
        else if !now.is_finite() || st.retry_attempt >= MAX_RETRY_ATTEMPTS {
            (st.pending_retry, st.retry_attempt) = (false, 0);
            st.retry_after = now.is_finite().then(|| now + RETRY_MAX_SECS).filter(|d| d.is_finite());
        } else {
            let delay = (RETRY_BASE_SECS * f64::from(1u32 << st.retry_attempt.min(3))).min(RETRY_MAX_SECS);
            st.retry_after = Some(now + delay).filter(|d| d.is_finite());
            st.pending_retry = st.retry_after.is_some();
            st.retry_attempt = st.retry_attempt.saturating_add(1);
        }
        let show_toast = transitioned && !st.failure_toast_shown;
        st.failure_toast_shown |= show_toast;
        (changed || transitioned, Outcome::Failed { stale, show_toast })
    }

    fn needs_poll_step(st: &PanelChromeSplit, load_req: bool, retry_req: bool, demand: bool, now: f64) -> bool {
        let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
        let recorded = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
        let want_start = !waiting && ((load_req && st.phase == LoadPhase::Idle) || (retry_req && recorded == Some(false))
            || (demand && retry_due(st, now)) || (st.phase.is_requested() && (st.slot.is_idle() || failed_stale == Some(false))));
        want_start || (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now))
            || (failed_stale.is_some() && failed_stale != recorded) || st.slot.value().is_some()
    }

    fn step_slot(st: &mut PanelChromeSplit, load_req: bool, retry_req: bool, demand: bool, tx: &mut Tx) -> (bool, Outcome) {
        let now = tx.clock();
        if is_stale(st) { return record_failure(st, true, now, false); }
        let mut changed = false;
        if st.phase == LoadPhase::Idle && load_req {
            (st.phase, changed) = (LoadPhase::Requested { retry: false }, true); set_load_state(LoadState::Loading);
        } else if matches!(st.phase, LoadPhase::Failed { stale: false }) && (retry_req || (demand && retry_due(st, now))) {
            (st.pending_retry, st.retry_after, st.phase, changed) = (false, None, LoadPhase::Requested { retry: true }, true);
            st.failure_toast_shown &= !retry_req; st.wake_gate.disarm(); set_load_state(LoadState::Loading);
        }
        let waiting = st.slot.is_waiting_retry();
        let drove = match (st.phase, waiting) {
            (LoadPhase::Requested { .. }, false) if st.slot.is_idle() => { st.phase = LoadPhase::Requested { retry: false }; st.slot.load(tx) }
            (LoadPhase::Requested { retry: true }, false) if slot_failed_stale(&st.slot) == Some(false) => { st.phase = LoadPhase::Requested { retry: false }; st.slot.retry(tx) }
            _ => false,
        };
        changed |= drove;
        let wait_now = st.slot.is_waiting_retry();
        if !drove && ((!wait_now && st.slot.is_loading()) || (wait_now && is_due(st.slot.next_wake_at(), tx.clock())) || st.slot.value().is_some()) {
            changed |= st.slot.poll(tx);
        }
        if let Some(module) = st.slot.value().copied() {
            (st.phase, st.failure_toast_shown, st.retry_attempt) = (LoadPhase::Initialized, false, 0);
            return (true, Outcome::Ready(module));
        }
        slot_failed_stale(&st.slot).map_or((changed, Outcome::Pending), |stale| record_failure(st, stale, tx.clock(), changed))
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        if is_ready() || slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { settle(s, tx); return false; }
        let (load_req, mut retry_req) = take_requests();
        let (now, demand) = (tx.clock(), has_demand(s));
        if slot_ref(s).is_some_and(|st| matches!(st.phase, LoadPhase::Failed { stale: true })) {
            set_load_state(LoadState::Failed { stale: true }); dismiss_open_menu(s); settle(s, tx); return false;
        }
        if let Some(st) = slot_mut(s) && matches!(st.phase, LoadPhase::Failed { stale: false }) {
            if load_req && !retry_req && !st.pending_retry {
                if is_due(st.retry_after, now) { retry_req = true; } else { st.pending_retry = true; }
            } else if !retry_req && !demand && retry_due(st, now) {
                (st.pending_retry, st.retry_after) = (false, None); st.wake_gate.disarm(); set_load_state(LoadState::Idle);
            }
        }
        match slot_ref(s) {
            None if !load_req && !retry_req => return false,
            Some(st) if !needs_poll_step(st, load_req, retry_req, demand, now) => { sync_wake(s, tx, next_wake(st), now); return false; }
            _ => {}
        }
        ensure_waker(s);
        let (changed, outcome) = step_slot(slot_init(s), load_req, retry_req, demand, tx);
        match outcome {
            Outcome::Ready(module) => {
                (module.install_hooks)(); let deferred = take_deferred_rendered(); settle(s, tx);
                if deferred || has_demand(s) { repaint(s, tx); wake_app(s); }
                true
            }
            Outcome::Failed { stale, show_toast } => {
                dismiss_open_menu(s);
                if stale { settle(s, tx); } else { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); }
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                if changed && (has_deferred_rendered() || has_demand(s)) { repaint(s, tx); }
                if changed { wake_app(s); }
                changed
            }
            Outcome::Pending => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); if changed { wake_app(s); } changed }
        }
    }
}
