//! Lazy Wasm split boundary (`#[rune::split("panel_chrome")]`) for `opencode-feature-panels`
//! open side-region chrome, pane frame/strip, context menus, and drag.
//!
//! Hosted in `AutomationsFeature::register` via `#[path = "panels_split.rs"]` from `adapter.rs`.
//! Unsplit `wasm32` calls `install_eager` synchronously inside `add_setup` before Frame 0. Split
//! `wasm32` registers `setup_waker` before Frame 0 (`0` new `App` fields, no poll system); closed
//! views never allocate the slot or fetch the chunk. `SplitSlot` uses `max_retries(0)` (keeping its
//! 15 s deadline) so `RetryState` owns the entire `60s -> 300s` policy (8 auto-retries = 9 attempts).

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
        register_host, set_load_state, take_deferred_rendered, take_requests, wait_for_reopen,
    };
    use opencode_feature_panels::{SideMenu, bottom_open, dock::bottom_has_candidate, side_open};
    use opencode_kernel::Slot;
    use rune::{Tracked, Tx, WakeKey, Waker, split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot_with}};
    use crate::{App, panels::SIDE};
    use crate::surfaces::split::{
        LoadPhase, WakeGate, arm_deadline, build_poll_waker, reload_browser_page,
        slot_failed_stale, toast_load_failure, wake_app,
    };

    /// Unique even ASCII `WakeKey` (`b"pnl_chrl"`, LSB `0`, disjoint from all other split wake keys).
    const PANEL_CHROME_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x706e_6c5f_6368_726c);
    const SURFACE_NAME: &str = "panel chrome";
    const MAX_RETRY_ATTEMPTS: u8 = 8;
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

    #[derive(Clone, Copy)]
    enum RetryState {
        Idle, InFlight { attempt: u8 }, Scheduled { after: f64, attempt: u8 },
        Paused { attempt: u8 }, Exhausted { cooldown_until: Option<f64> }, Terminal,
    }
    enum RetryEvent { StartInitial, StartRetry, Failed { stale: bool, now: f64 }, DemandDropped, CooldownElapsed, Succeeded }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RetryKind { None, Auto, Explicit }
    #[derive(Clone, Copy)]
    enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready(PanelChromeModule) }

    fn finite_after(now: f64, delay: f64) -> Option<f64> { now.is_finite().then_some(now + delay).filter(|d| d.is_finite()) }
    impl RetryState {
        fn wake_at(self) -> Option<f64> { match self { Self::Scheduled { after, .. } | Self::Exhausted { cooldown_until: Some(after) } => Some(after), _ => None } }
        fn is_due(self, now: f64) -> bool { matches!(self, Self::Scheduled { after, .. } if now.is_finite() && now >= after) }
        fn cooldown_due(self, now: f64) -> bool { matches!(self, Self::Exhausted { cooldown_until: Some(after) } if now.is_finite() && now >= after) }
        fn on_demand(self, now: f64) -> bool { matches!(self, Self::Paused { .. }) || self.cooldown_due(now) }
        fn step(&mut self, event: RetryEvent) {
            let cur = match *self {
                Self::InFlight { attempt } | Self::Scheduled { attempt, .. } | Self::Paused { attempt } => attempt,
                Self::Idle | Self::Exhausted { .. } | Self::Terminal => 0,
            };
            *self = match (*self, event) {
                (Self::Terminal, _) | (_, RetryEvent::Succeeded | RetryEvent::Failed { stale: true, .. }) => Self::Terminal,
                (_, RetryEvent::StartInitial) => Self::InFlight { attempt: 0 },
                (_, RetryEvent::StartRetry) => Self::InFlight { attempt: cur },
                (_, RetryEvent::Failed { stale: false, now }) if cur >= MAX_RETRY_ATTEMPTS => Self::Exhausted { cooldown_until: finite_after(now, RETRY_MAX_SECS) },
                (_, RetryEvent::Failed { stale: false, now }) => {
                    let delay = (RETRY_BASE_SECS * f64::from(1u32 << u32::from(cur.min(3)))).min(RETRY_MAX_SECS);
                    finite_after(now, delay).map_or(Self::Exhausted { cooldown_until: None }, |after| Self::Scheduled { after, attempt: cur.saturating_add(1) })
                }
                (Self::Scheduled { attempt, .. }, RetryEvent::DemandDropped) => Self::Paused { attempt },
                (Self::Exhausted { .. }, RetryEvent::CooldownElapsed) => Self::Paused { attempt: 0 },
                (state, RetryEvent::DemandDropped | RetryEvent::CooldownElapsed) => state,
            };
        }
    }

    struct PanelChromeSplit {
        slot: SplitSlot<PanelChromeModule>, phase: LoadPhase, retry: RetryState,
        schedule_poll: Option<Waker>, wake_gate: Arc<WakeGate>, stale_waker_set: bool, failure_toast_shown: bool,
    }
    impl Default for PanelChromeSplit {
        fn default() -> Self {
            Self {
                slot: slot_with(DEFAULT_SPLIT_SLOT_OPTIONS.with_max_retries(0), loader::load_panel_chrome_module).with_wake_key(PANEL_CHROME_SPLIT_WAKE_KEY),
                phase: LoadPhase::Idle, retry: RetryState::Idle, schedule_poll: None,
                wake_gate: Arc::default(), stale_waker_set: false, failure_toast_shown: false,
            }
        }
    }

    fn slot_ref(s: &App) -> Option<&PanelChromeSplit> { s.kernel.slots.try_untracked(&PANEL_CHROME_SPLIT) }
    fn slot_mut(s: &mut App) -> Option<&mut PanelChromeSplit> { s.kernel.slots.try_get_mut_untracked(&PANEL_CHROME_SPLIT) }
    fn slot_init(s: &mut App) -> &mut PanelChromeSplit { s.kernel.slots.get_or_default_mut_untracked(&PANEL_CHROME_SPLIT) }
    fn slot_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
    fn is_stale(st: &PanelChromeSplit) -> bool { matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) }
    fn has_panel_demand(s: &App) -> bool {
        s.active_session_id().is_some() && !s.settings_open() && s.kernel.slots.try_untracked(&SIDE)
            .is_some_and(|side| side.pane_drag.active() || side_open(s) || (bottom_has_candidate(s) && bottom_open(s)))
    }
    fn has_demand(s: &App) -> bool { has_panel_demand(s) || s.kernel.slots.try_untracked(&SIDE).is_some_and(|side| side.menu.is_open()) }
    fn dismiss_open_menu(s: &mut App) { if s.kernel.slots.try_untracked(&SIDE).is_some_and(|side| side.menu.is_open()) { s.kernel.slots.get_mut(&SIDE).menu = SideMenu::Closed; } }
    fn repaint(s: &App, tx: &mut Tx) { s.kernel.slots.touch(&SIDE); tx.invalidate_memos_by_prefix(""); tx.instant(); }
    fn wake_from_panels() { if let Some(wake) = HOST_WAKE.with(|c| c.borrow().clone()) { wake(); } }
    fn reload_from_panels() { let _reloaded = reload_browser_page(); }
    fn next_wake(st: &PanelChromeSplit) -> Option<f64> {
        if (st.slot.is_loading() && !st.slot.is_waiting_retry()) || (st.phase.is_requested() && st.slot.is_waiting_retry()) { return st.slot.next_wake_at(); }
        matches!(st.phase, LoadPhase::Failed { stale: false }).then(|| st.retry.wake_at()).flatten()
    }
    fn new_poll_waker(s: &App) -> Waker { let built = build_poll_waker(s, poll); HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&built))); built }
    fn attach_waker(st: &mut PanelChromeSplit, schedule: Waker) { st.wake_gate.disarm(); st.schedule_poll = Some(Arc::clone(&schedule)); st.slot.set_waker(schedule); }
    fn settle(s: &mut App, tx: &mut Tx) {
        HOST_WAKE.with(|c| *c.borrow_mut() = None);
        if let Some(st) = slot_mut(s) { st.wake_gate.disarm(); st.schedule_poll = None; st.slot.clear_waker(); st.retry = RetryState::Terminal; }
        tx.cancel_wake(PANEL_CHROME_SPLIT_WAKE_KEY);
    }
    fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = slot_ref(s) {
            match st.schedule_poll.as_ref() { Some(sched) => arm_deadline(&st.wake_gate, sched, valid, now), None => st.wake_gate.disarm() }
        }
        match valid { Some(d) => tx.wake_at_key(PANEL_CHROME_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(PANEL_CHROME_SPLIT_WAKE_KEY) }
    }

    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        if is_ready() || slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { return; }
        rune::split::set_stale_build_waker(waker);
        let schedule = new_poll_waker(s);
        register_host(wake_from_panels, reload_from_panels);
        let pending = slot_mut(s).is_some_and(|st| {
            st.stale_waker_set = true; attach_waker(st, Arc::clone(&schedule));
            if !has_request() && !matches!(st.retry, RetryState::Paused { .. }) && let LoadPhase::Failed { stale } = st.phase { set_load_state(LoadState::Failed { stale }); }
            !matches!(st.phase, LoadPhase::Failed { stale: true }) && (is_stale(st) || st.phase.is_requested()
                || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()
                || slot_failed_stale(&st.slot).is_some() || st.retry.wake_at().is_some())
        });
        if pending || has_request() { schedule(); }
    }

    fn ensure_waker(s: &mut App) {
        register_host(wake_from_panels, reload_from_panels);
        let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
        if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() { rune::split::set_stale_build_waker(w); slot_init(s).stale_waker_set = true; }
        if !needs_poll { return; }
        let existing = HOST_WAKE.with(|c| c.borrow().clone());
        let schedule = existing.unwrap_or_else(|| new_poll_waker(s));
        attach_waker(slot_init(s), schedule);
    }

    fn record_failure(st: &mut PanelChromeSplit, stale: bool, now: f64, changed: bool) -> (bool, Outcome) {
        let transitioned = st.phase != LoadPhase::Failed { stale };
        st.phase = LoadPhase::Failed { stale }; st.wake_gate.disarm(); set_load_state(LoadState::Failed { stale });
        if transitioned { st.retry.step(RetryEvent::Failed { stale, now }); }
        let show_toast = transitioned && !st.failure_toast_shown;
        st.failure_toast_shown |= show_toast;
        (changed || transitioned, Outcome::Failed { stale, show_toast })
    }

    fn needs_poll_step(st: &PanelChromeSplit, load_req: bool, retry: RetryKind, demand: bool, now: f64) -> bool {
        let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
        let recorded = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
        let retry_ready = recorded == Some(false) && (retry != RetryKind::None || (demand && st.retry.is_due(now)));
        let want_start = !waiting && ((load_req && st.phase == LoadPhase::Idle) || retry_ready
            || (st.phase.is_requested() && (st.slot.is_idle() || failed_stale == Some(false))));
        want_start || (!waiting && st.slot.is_loading()) || (waiting && slot_due(st.slot.next_wake_at(), now))
            || (failed_stale.is_some() && failed_stale != recorded) || st.slot.value().is_some()
    }

    fn step_slot(st: &mut PanelChromeSplit, load_req: bool, retry: RetryKind, demand: bool, tx: &mut Tx) -> (bool, Outcome) {
        let now = tx.clock();
        if is_stale(st) { return record_failure(st, true, now, false); }
        let mut changed = false;
        if st.phase == LoadPhase::Idle && load_req {
            st.retry.step(RetryEvent::StartInitial); (st.phase, changed) = (LoadPhase::Requested { retry: false }, true); set_load_state(LoadState::Loading);
        } else if matches!(st.phase, LoadPhase::Failed { stale: false }) && (retry != RetryKind::None || (demand && st.retry.is_due(now))) {
            st.retry.step(RetryEvent::StartRetry); (st.phase, changed) = (LoadPhase::Requested { retry: true }, true);
            st.failure_toast_shown &= retry != RetryKind::Explicit; st.wake_gate.disarm(); set_load_state(LoadState::Loading);
        }
        let waiting = st.slot.is_waiting_retry();
        let drove = match (st.phase, waiting) {
            (LoadPhase::Requested { .. }, false) if st.slot.is_idle() => { st.phase = LoadPhase::Requested { retry: false }; st.slot.load(tx) }
            (LoadPhase::Requested { retry: true }, false) if slot_failed_stale(&st.slot) == Some(false) => { st.phase = LoadPhase::Requested { retry: false }; st.slot.retry(tx) }
            _ => false,
        };
        changed |= drove;
        let wait_now = st.slot.is_waiting_retry();
        if !drove && ((!wait_now && st.slot.is_loading()) || (wait_now && slot_due(st.slot.next_wake_at(), tx.clock())) || st.slot.value().is_some()) {
            changed |= st.slot.poll(tx);
        }
        if let Some(module) = st.slot.value().copied() {
            st.retry.step(RetryEvent::Succeeded); (st.phase, st.failure_toast_shown) = (LoadPhase::Initialized, false);
            return (true, Outcome::Ready(module));
        }
        slot_failed_stale(&st.slot).map_or((changed, Outcome::Pending), |stale| record_failure(st, stale, tx.clock(), changed))
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        if is_ready() || slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { settle(s, tx); return false; }
        let (load_req, explicit_retry) = take_requests();
        let (now, panel_demand) = (tx.clock(), has_panel_demand(s));
        let demand = panel_demand || has_demand(s);
        if slot_ref(s).is_some_and(|st| matches!(st.phase, LoadPhase::Failed { stale: true })) {
            set_load_state(LoadState::Failed { stale: true }); dismiss_open_menu(s); settle(s, tx); return false;
        }
        let (mut retry, mut dismiss_stale_menu) = (if explicit_retry { RetryKind::Explicit } else { RetryKind::None }, false);
        if let Some(st) = slot_mut(s) && matches!(st.phase, LoadPhase::Failed { stale: false }) && retry == RetryKind::None {
            if st.retry.cooldown_due(now) {
                st.retry.step(RetryEvent::CooldownElapsed); st.failure_toast_shown = false; st.wake_gate.disarm();
                if load_req { retry = RetryKind::Auto; } else if panel_demand { wait_for_reopen(); } else { dismiss_stale_menu = true; set_load_state(LoadState::Idle); }
            } else if load_req && st.retry.on_demand(now) { retry = RetryKind::Auto; }
            else if !demand && st.retry.is_due(now) { st.retry.step(RetryEvent::DemandDropped); st.wake_gate.disarm(); set_load_state(LoadState::Idle); }
        }
        if dismiss_stale_menu { dismiss_open_menu(s); }
        match slot_ref(s) {
            None if !load_req && retry == RetryKind::None => return false,
            Some(st) if !needs_poll_step(st, load_req, retry, demand, now) => { sync_wake(s, tx, next_wake(st), now); return false; }
            _ => {}
        }
        ensure_waker(s);
        let (changed, outcome) = step_slot(slot_init(s), load_req, retry, demand, tx);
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
