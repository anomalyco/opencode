//! Async loader coordination, `WakeGate` scheduling, and single-category deferred replay for
//! `#[rune::split("session_overlays")]` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Pending tab-preview hovers and tool-open requests never mount an invisible dismissal scrim.
//! Pending todo-panel opens render a visible loading/retry/stale popover via [`super::unloaded`].
//! Temporary popup/overlay blocking defers replay via [`surface_is_clear`] without discarding
//! queued items while their origin stays valid.

#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use rune::{Tracked, Tx, WakeKey, Waker};

use super::pending::{
    DropFlags, PendingHover, PendingTodoPanel, PendingToolOpen, StaleTodoPanel, replay_hover,
    replay_todo_panel, replay_tool_open, surface_is_clear,
};
use super::unloaded::SeenEmpty;
use super::vtable::SessionOverlaysModule;
use super::wake::{WakeGate, arm_deadline, build_poll_waker};
use super::{SESSION_OVERLAYS_SPLIT, SessionOverlaysSplit, ready_module};
use crate::App;
use crate::pill_menu::PillMenu;
use crate::surfaces::split::{LoadPhase, slot_failed_stale, toast_load_failure, wake_app};

pub(super) const SURFACE_NAME: &str = "session overlays";
const BG_RETRY_COOLDOWN_SECS: f64 = 15.0;
const SESSION_OVERLAYS_WAKE_KEY: WakeKey = WakeKey::new(0x7365_7373_6f76_6572);

#[derive(Default)]
pub(super) struct State {
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pub(super) pending_todo_panel: Option<PendingTodoPanel>,
    pub(super) stale_todo_panel: Option<StaleTodoPanel>,
    pub(super) pending_tool_open: Option<PendingToolOpen>,
    pub(super) pending_hover: Option<PendingHover>,
    pub(super) resting_hover: Option<(String, String)>,
    pub(super) scroll_hold_until: f64,
    pub(super) scroll_still_pointer: Cell<bool>,
    pub(super) last_pointer: Cell<Option<[f32; 2]>>,
    pub(super) todos_seen: RefCell<Option<SeenEmpty>>,
    queued_bg_load: Cell<bool>,
    queued_wake_cancel: Cell<bool>,
    wake_armed: Cell<bool>,
    last_bg_retry_clock: Option<f64>,
    explicit_request: bool,
    failure_toast_shown: bool,
}

impl State {
    fn has_replayable_pending(&self) -> bool {
        self.pending_todo_panel.is_some()
            || self.pending_tool_open.is_some()
            || self.pending_hover.is_some()
    }

    fn has_eligible_pending(&self, surface_clear: bool) -> bool {
        surface_clear && self.has_replayable_pending()
    }

    pub(super) fn check_todo_panel(&self, s: &App, tracked: bool) -> Option<bool> {
        if let Some(panel) = self.pending_todo_panel.as_ref() {
            Some(panel.is_valid(s, tracked))
        } else {
            self.stale_todo_panel.as_ref().map(|panel| panel.is_valid(s, tracked))
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool },
}

enum ReplayBatch {
    None,
    TodoPanel(Box<PendingTodoPanel>),
    ToolOpen(Box<PendingToolOpen>),
    Hover(Box<PendingHover>),
}

// Keep `SessionOverlaysModule` and pending payloads outside `Outcome` to avoid `large_enum_variant`.
struct PollStep {
    changed: bool,
    close_todo_menu: bool,
    outcome: Outcome,
    module: Option<SessionOverlaysModule>,
    replay: ReplayBatch,
}

fn empty_step(changed: bool, close_todo_menu: bool, outcome: Outcome) -> PollStep {
    PollStep {
        changed,
        close_todo_menu,
        outcome,
        module: None,
        replay: ReplayBatch::None,
    }
}

fn has_any_demand(st: &SessionOverlaysSplit) -> bool {
    st.lazy.has_replayable_pending() || st.extras.has_demand()
}

fn backoff_is_due(st: &SessionOverlaysSplit, now: f64) -> bool {
    st.slot.is_waiting_retry()
        && st.slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d))
}

fn dirty_retry_due(st: &SessionOverlaysSplit) -> Option<f64> {
    if !matches!(st.phase, LoadPhase::Failed { stale: false })
        || slot_failed_stale(&st.slot) != Some(false)
        || !st.extras.has_demand()
    {
        return None;
    }
    let cooldown = st.lazy.last_bg_retry_clock? + BG_RETRY_COOLDOWN_SECS;
    Some(st.slot.next_wake_at().filter(|d| d.is_finite()).map_or(cooldown, |d| d.max(cooldown)))
}

fn has_active_todos_demand(s: &App) -> bool {
    let _paused = rune::tracked::Paused::new();
    if !crate::agent_rows::route_matches_active_server(s) {
        return false;
    }
    let Some(id) = s.active_session_id() else { return false };
    super::unloaded::has_active_todos(s, id)
}

fn pending_demand_due(st: &SessionOverlaysSplit) -> Option<f64> {
    if !has_any_demand(st) {
        return None;
    }
    if st.slot.is_waiting_retry() {
        st.slot.next_wake_at()
    } else {
        dirty_retry_due(st)
    }
}

pub(super) fn is_slot_stale(st: &SessionOverlaysSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}

pub(super) fn can_bg_retry(st: &SessionOverlaysSplit, now: f64) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: false })
        && slot_failed_stale(&st.slot) == Some(false)
        && st.lazy.last_bg_retry_clock.is_none_or(|prev| now - prev >= BG_RETRY_COOLDOWN_SECS)
}

fn clear_non_todo_pending(st: &mut SessionOverlaysSplit) -> bool {
    let had_tool = st.lazy.pending_tool_open.take().is_some();
    let had_hover = st.lazy.pending_hover.take().is_some();
    had_tool || had_hover
}

pub(super) fn mark_stale(st: &mut SessionOverlaysSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false;
    st.lazy.queued_bg_load.set(false);
    st.lazy.wake_gate.disarm();
    let cleared_non_todo = clear_non_todo_pending(st);
    let cleared_extras = st.extras.clear_all();
    let cleared = cleared_non_todo || cleared_extras;
    let moved_todo = if let Some(pt) = st.lazy.pending_todo_panel.take() {
        st.lazy.stale_todo_panel = Some(StaleTodoPanel { ui: pt.ui });
        true
    } else {
        false
    };
    !was_stale || cleared || moved_todo
}

pub(super) fn restore_phase_if_idle(st: &mut SessionOverlaysSplit) {
    if has_any_demand(st) {
        return;
    }
    st.lazy.explicit_request = false;
    st.lazy.wake_gate.disarm();
    if st.phase.is_requested() && !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = slot_failed_stale(&st.slot)
            .map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
    } else if st.phase.is_requested() && st.slot.is_waiting_retry() {
        st.phase = LoadPhase::Idle;
    }
}

fn schedule_wake_cancel(s: &App) {
    let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT) else { return };
    if st.lazy.wake_armed.get() && !st.lazy.queued_wake_cancel.replace(true) {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            let should_cancel =
                app.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|slot| {
                    slot.lazy.queued_wake_cancel.set(false);
                    !has_any_demand(slot) && slot.lazy.wake_armed.get()
                });
            if should_cancel {
                sync_wake_timer(app, tx, None);
            }
        }));
    }
}

pub(super) fn sync_wake_after_clear(s: &mut App, tx: Option<&mut Tx>) {
    let needs_cancel = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
        restore_phase_if_idle(st);
        !has_any_demand(st) && st.lazy.wake_armed.get()
    });
    if !needs_cancel {
        return;
    }
    if let Some(tx) = tx {
        sync_wake_timer(s, tx, None);
    } else {
        schedule_wake_cancel(s);
    }
}

fn compute_drops(s: &App, st: &SessionOverlaysSplit) -> DropFlags {
    let todo_open = *s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU) == PillMenu::Todos;
    DropFlags {
        todo_panel: st
            .lazy
            .pending_todo_panel
            .as_ref()
            .is_some_and(|p| !todo_open || !p.is_valid(s, false)),
        stale_todo: st
            .lazy
            .stale_todo_panel
            .as_ref()
            .is_some_and(|p| !todo_open || !p.is_valid(s, false)),
        tool_open: st
            .lazy
            .pending_tool_open
            .as_ref()
            .is_some_and(|item| !item.is_valid_origin(s)),
        hover: st
            .lazy
            .pending_hover
            .as_ref()
            .is_some_and(|item| !item.is_valid_origin(s)),
    }
}

fn drop_invalid(st: &mut SessionOverlaysSplit, flags: DropFlags) -> (bool, bool) {
    let mut changed = false;
    let mut close_todo_menu = false;
    if flags.todo_panel && st.lazy.pending_todo_panel.take().is_some() {
        changed = true;
        close_todo_menu = true;
    }
    if flags.stale_todo && st.lazy.stale_todo_panel.take().is_some() {
        changed = true;
        close_todo_menu = true;
    }
    if flags.tool_open && st.lazy.pending_tool_open.take().is_some() {
        changed = true;
    }
    if flags.hover && st.lazy.pending_hover.take().is_some() {
        changed = true;
    }
    changed |= st.extras.prune_dead_notes();
    if changed {
        restore_phase_if_idle(st);
    }
    (changed, close_todo_menu)
}

fn drive_requested(st: &mut SessionOverlaysSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false };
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

pub(super) fn ready_tracked(s: &App) -> Option<SessionOverlaysModule> {
    let st = s.kernel.slots.get(&SESSION_OVERLAYS_SPLIT);
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

pub(super) fn setup_waker(s: &mut App) {
    let already_set = s
        .kernel
        .slots
        .try_untracked(&SESSION_OVERLAYS_SPLIT)
        .is_some_and(|st| st.lazy.schedule_poll.is_some());
    if already_set {
        return;
    }
    let schedule = build_poll_waker(s, poll);
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

pub(super) fn on_close(s: &mut App) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) else { return };
    st.lazy.wake_gate.disarm();
    st.lazy.pending_todo_panel = None;
    st.lazy.stale_todo_panel = None;
    st.lazy.pending_tool_open = None;
    st.lazy.pending_hover = None;
    st.lazy.resting_hover = None;
    *st.lazy.todos_seen.borrow_mut() = None;
    st.lazy.scroll_hold_until = 0.0;
    st.lazy.scroll_still_pointer.set(false);
    st.lazy.queued_bg_load.set(false);
    st.lazy.explicit_request = false;
    let _dropped = st.extras.clear_all();
    schedule_wake_cancel(s);
}

pub(super) fn schedule_if_eligible(s: &App) {
    let surface_clear = surface_is_clear(s);
    let eligible = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| {
        st.phase == LoadPhase::Initialized
            && (st.lazy.has_eligible_pending(surface_clear) || st.extras.has_demand())
    });
    if eligible {
        schedule_poll_now(s);
    }
}

pub(super) fn schedule_poll_now(s: &App) {
    let schedule = s
        .kernel
        .slots
        .try_untracked(&SESSION_OVERLAYS_SPLIT)
        .and_then(|st| st.lazy.schedule_poll.clone());
    if let Some(schedule) = schedule {
        schedule();
    } else {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            let _polled = poll(app, tx);
        }));
    }
}

fn sync_wake_timer(s: &App, tx: &mut Tx, due: Option<f64>) {
    let now = tx.clock();
    let valid = due.filter(|d| d.is_finite());
    let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT) else {
        if valid.is_none() {
            tx.cancel_wake(SESSION_OVERLAYS_WAKE_KEY);
        }
        return;
    };
    match (valid, st.lazy.schedule_poll.as_ref()) {
        (Some(d), Some(schedule)) => {
            arm_deadline(&st.lazy.wake_gate, schedule, Some(d), now);
            st.lazy.wake_armed.set(true);
            tx.wake_at_key(SESSION_OVERLAYS_WAKE_KEY, d);
        }
        (Some(d), None) => {
            st.lazy.wake_gate.disarm();
            st.lazy.wake_armed.set(true);
            tx.wake_at_key(SESSION_OVERLAYS_WAKE_KEY, d);
        }
        (None, _) => {
            st.lazy.wake_gate.disarm();
            if st.lazy.wake_armed.replace(false) {
                tx.cancel_wake(SESSION_OVERLAYS_WAKE_KEY);
            }
        }
    }
}

pub(super) fn request_load(s: &mut App, explicit: bool, allow_retry: bool, tx: &mut Tx) {
    let needs_waker = s
        .kernel
        .slots
        .try_untracked(&SESSION_OVERLAYS_SPLIT)
        .is_none_or(|st| st.lazy.schedule_poll.is_none());
    if needs_waker {
        if let Some(w) = Tracked::untracked(&s.waker).clone() {
            rune::split::set_stale_build_waker(w);
        }
        setup_waker(s);
    }
    let now = tx.clock();
    let (changed, settled, became_stale) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        let (mut changed, mut became_stale) = (false, false);
        if is_slot_stale(st) {
            let stale_changed = mark_stale(st);
            became_stale = explicit && stale_changed;
            changed |= stale_changed;
        } else {
            st.lazy.explicit_request |= explicit;
            match st.phase {
                LoadPhase::Idle => {
                    st.phase = LoadPhase::Requested { retry: false };
                    changed = true;
                }
                LoadPhase::Failed { stale: false } if allow_retry => {
                    st.lazy.failure_toast_shown = false;
                    st.lazy.wake_gate.disarm();
                    st.phase = LoadPhase::Requested { retry: true };
                    changed = true;
                }
                _ => {}
            }
            changed |= drive_requested(st, tx);
        }
        let settled = st.slot.value().is_some() || st.slot.is_failed() || backoff_is_due(st, now);
        (changed, settled, became_stale)
    };
    if changed {
        s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
    }
    if became_stale {
        sync_wake_timer(s, tx, None);
        toast_load_failure(s, SURFACE_NAME, true);
        return;
    }
    if settled {
        let _polled = poll(s, tx);
    } else {
        let due = s
            .kernel
            .slots
            .try_untracked(&SESSION_OVERLAYS_SPLIT)
            .filter(|st| has_any_demand(st))
            .and_then(|st| st.slot.next_wake_at());
        sync_wake_timer(s, tx, due);
        if changed {
            wake_app(s);
        }
    }
}

pub(super) fn warm_load(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() {
        return;
    }
    let now = tx.clock();
    let action = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).map_or(
        Some(false),
        |st| {
            if is_slot_stale(st) {
                None
            } else if st.phase == LoadPhase::Idle {
                Some(false)
            } else if can_bg_retry(st, now) {
                Some(true)
            } else {
                None
            }
        },
    );
    let Some(allow_retry) = action else { return };
    request_load(s, false, allow_retry, tx);
}

pub(super) fn maybe_schedule_background_load(s: &App) {
    let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT) else { return };
    let now = *s.clock;
    let can_start = (st.phase == LoadPhase::Idle && (st.slot.is_idle() || st.slot.is_waiting_retry()))
        || can_bg_retry(st, now);
    let needs_cooldown_arm = dirty_retry_due(st).is_some() && !st.lazy.wake_armed.get();
    if (can_start || needs_cooldown_arm) && !st.lazy.queued_bg_load.replace(true) {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            let state = app.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).map(|slot| {
                slot.lazy.queued_bg_load.set(false);
                (!is_slot_stale(slot), has_any_demand(slot))
            });
            let Some((not_stale, slot_demand)) = state else {
                sync_wake_after_clear(app, Some(tx));
                return;
            };
            if !not_stale || (!slot_demand && !has_active_todos_demand(app)) {
                sync_wake_after_clear(app, Some(tx));
                return;
            }
            let clock = tx.clock();
            let ready_to_warm = app
                .kernel
                .slots
                .try_untracked(&SESSION_OVERLAYS_SPLIT)
                .is_some_and(|slot| slot.phase == LoadPhase::Idle || can_bg_retry(slot, clock));
            if ready_to_warm {
                warm_load(app, tx);
            } else {
                let _polled = poll(app, tx);
            }
        }));
    }
}

fn step_slot(s: &mut App, drops: DropFlags, surface_clear: bool, tx: &mut Tx) -> PollStep {
    let now = tx.clock();
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
    let (mut changed, mut close_todo_menu) = drop_invalid(st, drops);
    if matches!(st.phase, LoadPhase::Failed { stale: false })
        && st.extras.has_demand()
        && can_bg_retry(st, now)
    {
        st.lazy.wake_gate.disarm();
        st.phase = LoadPhase::Requested { retry: true };
        st.lazy.last_bg_retry_clock = Some(now);
        changed = true;
    }
    if st.phase != LoadPhase::Initialized {
        changed |= drive_requested(st, tx);
        changed |= st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() {
        let became_ready = st.phase != LoadPhase::Initialized;
        if became_ready {
            st.phase = LoadPhase::Initialized;
            st.lazy.explicit_request = false;
            st.lazy.failure_toast_shown = false;
            st.lazy.queued_bg_load.set(false);
            st.lazy.wake_gate.disarm();
            *st.lazy.todos_seen.borrow_mut() = None;
            #[cfg(feature = "perf-monitor")]
            {
                let _cached = super::PLAN_CACHE_BYTES.get_or_init(|| module.todos_plan_cache_bytes);
            }
        }
        let had_stale_todo = st.lazy.stale_todo_panel.take().is_some();
        close_todo_menu |= had_stale_todo;
        // Pop only the single highest-priority eligible category; lower-priority items stay
        // queued in `st.lazy` and drain on follow-up polls via `schedule_if_eligible`.
        let replay = if surface_clear && let Some(panel) = st.lazy.pending_todo_panel.take() {
            ReplayBatch::TodoPanel(Box::new(panel))
        } else if surface_clear && let Some(tool) = st.lazy.pending_tool_open.take() {
            ReplayBatch::ToolOpen(Box::new(tool))
        } else if surface_clear && let Some(hover) = st.lazy.pending_hover.take() {
            ReplayBatch::Hover(Box::new(hover))
        } else {
            ReplayBatch::None
        };
        let had_any = !matches!(replay, ReplayBatch::None) || had_stale_todo;
        return PollStep {
            changed: changed || became_ready || had_any,
            close_todo_menu,
            outcome: Outcome::Ready { became_ready },
            module: Some(module),
            replay,
        };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.lazy.wake_gate.disarm();
        st.lazy.queued_bg_load.set(false);
        let had_explicit = (st.lazy.pending_todo_panel.is_some()
            || st.lazy.pending_tool_open.is_some())
            && st.lazy.explicit_request;
        let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_explicit && !st.lazy.failure_toast_shown;
        let cleared_non_todo = clear_non_todo_pending(st);
        let cleared_extras = if stale { st.extras.clear_all() } else { st.extras.clear_queued() };
        let cleared = cleared_non_todo || cleared_extras;
        let moved_stale = if stale {
            mark_stale(st)
        } else {
            st.phase = LoadPhase::Failed { stale: false };
            st.lazy.last_bg_retry_clock = Some(now);
            false
        };
        st.lazy.explicit_request = false;
        if transitioned {
            st.lazy.failure_toast_shown |= show_toast;
        }
        return empty_step(
            changed || cleared || moved_stale || transitioned,
            close_todo_menu,
            Outcome::Failed { stale, show_toast },
        );
    }
    let loading =
        st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
    empty_step(changed, close_todo_menu, Outcome::Pending { loading })
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let surface_clear = surface_is_clear(s);
    let now = tx.clock();
    let Some((needs_step, drops, has_dead_notes)) =
        s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).map(|st| {
            let has_eligible = st.phase == LoadPhase::Initialized
                && (st.lazy.has_eligible_pending(surface_clear) || st.extras.has_demand());
            let has_demand = has_any_demand(st);
            let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
            let needs_drive = st.phase.is_requested() && (st.slot.is_idle() || st.slot.is_failed());
            let dirty_retry_ready = matches!(st.phase, LoadPhase::Failed { stale: false })
                && st.extras.has_demand()
                && can_bg_retry(st, now);
            let needs_step = (has_demand && (needs_drive || backoff_is_due(st, now) || dirty_retry_ready))
                || active_load
                || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
                || has_eligible;
            (needs_step, compute_drops(s, st), st.extras.has_dead_notes())
        })
    else {
        return false;
    };
    if !needs_step {
        let (changed, close_todo_menu) = if drops.any() || has_dead_notes {
            s.kernel
                .slots
                .try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT)
                .map_or((false, false), |st| drop_invalid(st, drops))
        } else {
            (false, false)
        };
        if close_todo_menu {
            crate::pill_menu::close(s, PillMenu::Todos);
        }
        if changed {
            s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
            schedule_if_eligible(s);
        }
        let rearm = s
            .kernel
            .slots
            .try_untracked(&SESSION_OVERLAYS_SPLIT)
            .and_then(pending_demand_due);
        sync_wake_timer(s, tx, rearm);
        return changed;
    }
    let step = step_slot(s, drops, surface_clear, tx);
    if step.close_todo_menu {
        crate::pill_menu::close(s, PillMenu::Todos);
    }
    if step.changed {
        s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
    }
    match step.outcome {
        Outcome::Pending { loading } => {
            let due = s
                .kernel
                .slots
                .try_untracked(&SESSION_OVERLAYS_SPLIT)
                .filter(|st| loading && has_any_demand(st))
                .and_then(|st| st.slot.next_wake_at());
            sync_wake_timer(s, tx, due);
            step.changed
        }
        Outcome::Failed { stale, show_toast } => {
            let due = (!stale)
                .then(|| s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).and_then(dirty_retry_due))
                .flatten();
            sync_wake_timer(s, tx, due);
            if show_toast {
                toast_load_failure(s, SURFACE_NAME, stale);
            }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            sync_wake_timer(s, tx, None);
            let Some(module) = step.module else { return step.changed };
            let replayed = match step.replay {
                ReplayBatch::None => false,
                ReplayBatch::TodoPanel(panel) => replay_todo_panel(s, module, *panel, tx),
                ReplayBatch::ToolOpen(tool) => replay_tool_open(s, module, *tool, tx),
                ReplayBatch::Hover(hover) => replay_hover(s, module, *hover, tx),
            };
            let extras_replayed = super::extras::flush(s, module, tx);
            schedule_if_eligible(s);
            step.changed || became_ready || replayed || extras_replayed
        }
    }
}
