//! Async loader coordination, `ReplayBatch` scheduling, and pending UI open/dismiss state for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx, WakeKey, Waker};

use super::actions::sync_overlay_escape;
use super::pending::{
    DraftMirror, DropFlags, PendingBranchPicker, PendingBrowse, PendingCycle, StaleBranchPicker,
    StaleBrowse, WORKTREE_PICKER_OVERLAY_ID, WorktreesMirror, branch_picker_valid, browse_valid,
    browser_is_open, cycle_valid, draft_mirror_valid, replay_branch_picker, replay_browse,
    replay_cycle, stale_branch_picker_valid, stale_browse_valid, surface_clear_for,
    surface_is_clear,
};
use super::stash::PROJECT_SCOPE_RETRY_COOLDOWN;
use super::vtable::WorkspaceToolsModule;
use super::{WORKSPACE_TOOLS_SPLIT, WorkspaceToolsSplit, ready_module};
use crate::home_search::{HOME_SEARCH, HomeHold};
use crate::new_worktree::NEW_WORKTREE;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, toast_load_failure,
    wake_app,
};
use crate::view::home::browse;
use crate::{App, Route};

const SURFACE_NAME: &str = "workspace tools";
/// Unique even ASCII `WakeKey` (`b"wkt_lzy0"`, LSB `0`) for project-scope retry cooldown wakes.
const WORKTREE_LAZY_WAKE_KEY: WakeKey = WakeKey::new(0x776b_745f_6c7a_7930);

#[derive(Default)]
pub(super) struct State {
    schedule_poll: Option<Waker>,
    home_search_waker: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pub(super) drafts_mirror: HashMap<(ServerKey, String), DraftMirror>,
    pub(super) worktrees_mirror: HashMap<(ServerKey, String), WorktreesMirror>,
    pub(super) pending_branch_picker: Option<PendingBranchPicker>,
    pub(super) stale_branch_picker: Option<StaleBranchPicker>,
    pub(super) pending_browse: Option<PendingBrowse>,
    pub(super) stale_browse: Option<StaleBrowse>,
    pub(super) pending_cycle: Option<PendingCycle>,
    pub(super) pending_home_query: bool,
    pub(super) last_home_hash: Option<u64>,
    pub(super) queued_home_hash: Cell<Option<u64>>,
    pub(super) pending_project_scope_hash: Option<u64>,
    pub(super) failed_project_scope: Option<(u64, f64)>,
    retry_wake_armed: Cell<bool>,
    pub(super) explicit_request: bool,
    failure_toast_shown: bool,
}

impl State {
    fn has_active_intent(&self) -> bool {
        self.pending_branch_picker.is_some()
            || self.pending_browse.is_some()
            || self.pending_cycle.is_some()
            || self.pending_home_query
    }

    fn has_stale_ui(&self) -> bool {
        self.stale_branch_picker.is_some() || self.stale_browse.is_some()
    }

    fn has_eligible_pending(&self, surface_clear: bool, picker_clear: bool, browse_clear: bool) -> bool {
        (picker_clear && self.pending_branch_picker.is_some())
            || (browse_clear && self.pending_browse.is_some())
            || (surface_clear && self.pending_cycle.is_some())
    }

    pub(super) fn has_branch_picker(&self) -> bool {
        self.pending_branch_picker.is_some() || self.stale_branch_picker.is_some()
    }

    pub(super) fn has_browse(&self) -> bool {
        self.pending_browse.is_some() || self.stale_browse.is_some()
    }

    pub(super) fn check_branch_picker(&self, s: &App, tracked: bool) -> Option<bool> {
        if let Some(item) = self.pending_branch_picker.as_ref() {
            Some(branch_picker_valid(s, item, tracked))
        } else {
            self.stale_branch_picker.as_ref().map(|item| stale_branch_picker_valid(s, item, tracked))
        }
    }

    pub(super) fn check_browse(&self, s: &App, tracked: bool) -> Option<bool> {
        if let Some(item) = self.pending_browse.as_ref() {
            Some(browse_valid(s, item, tracked))
        } else {
            self.stale_browse.as_ref().map(|item| stale_browse_valid(s, item, tracked))
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, show_toast: bool, retry_wake: Option<f64> },
    Ready { became_ready: bool },
}

enum ReplayBatch {
    None,
    BranchPicker(Box<PendingBranchPicker>),
    Browse(Box<PendingBrowse>),
    Cycle(Box<PendingCycle>),
}

#[derive(Clone, Copy, Default)]
struct CloseFlags {
    branch_picker: bool,
    browse: bool,
}

impl CloseFlags {
    fn or(self, other: Self) -> Self {
        Self { branch_picker: self.branch_picker || other.branch_picker, browse: self.browse || other.browse }
    }
}

struct PollStep {
    changed: bool,
    closed: CloseFlags,
    outcome: Outcome,
    module: Option<WorkspaceToolsModule>,
    home_search_waker: Option<Waker>,
    replay: ReplayBatch,
}

fn empty_step(changed: bool, closed: CloseFlags, outcome: Outcome) -> PollStep {
    PollStep { changed, closed, outcome, module: None, home_search_waker: None, replay: ReplayBatch::None }
}

pub(super) fn is_slot_stale(st: &WorkspaceToolsSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}

/// Resets transient `Failed { stale: false }` back to `Idle` once the last visible failed UI or
/// active intent is dismissed so the next explicit action retries cleanly.
pub(super) fn restore_phase_if_idle(st: &mut WorkspaceToolsSplit) {
    if st.lazy.has_active_intent()
        || st.lazy.has_stale_ui()
        || st.phase == LoadPhase::Initialized
        || matches!(st.phase, LoadPhase::Failed { stale: true })
    {
        return;
    }
    st.lazy.explicit_request = false;
    if !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = match slot_failed_stale(&st.slot) {
            Some(true) => LoadPhase::Failed { stale: true },
            Some(false) | None => {
                st.lazy.failure_toast_shown = false;
                LoadPhase::Idle
            }
        };
    }
}

fn apply_closes(s: &mut App, closed: CloseFlags) {
    if closed.branch_picker {
        AppOverlays::on_overlay_closed(s, WORKTREE_PICKER_OVERLAY_ID);
    }
    if closed.browse {
        browse::close_unloaded_silent(s);
    }
}

fn compute_drops(s: &App, st: &WorkspaceToolsSplit) -> DropFlags {
    let mut dead_drafts = Vec::new();
    for (key, item) in &st.lazy.drafts_mirror {
        if !draft_mirror_valid(s, &key.1, item) {
            dead_drafts.push(key.clone());
        }
    }
    let active_key = s.checkout.active_untracked();
    let nw_untracked = s.kernel.slots.try_untracked(&NEW_WORKTREE);
    let mut dead_worktrees = Vec::new();
    for (key, item) in &st.lazy.worktrees_mirror {
        let pruned_active = key.0 == *active_key && nw_untracked.is_some_and(|nw| !nw.is_listed(&key.1));
        if pruned_active || !item.server_origin.matches_shallow(s) {
            dead_worktrees.push(key.clone());
        }
    }
    DropFlags {
        dead_drafts,
        dead_worktrees,
        branch_picker: st.lazy.pending_branch_picker.as_ref().is_some_and(|p| !branch_picker_valid(s, p, false)),
        stale_branch_picker: st.lazy.stale_branch_picker.as_ref().is_some_and(|p| !stale_branch_picker_valid(s, p, false)),
        browse: st.lazy.pending_browse.as_ref().is_some_and(|p| !browse_valid(s, p, false)),
        stale_browse: st.lazy.stale_browse.as_ref().is_some_and(|p| !stale_browse_valid(s, p, false)),
        cycle: st.lazy.pending_cycle.as_ref().is_some_and(|p| !cycle_valid(s, p)),
        orphan_browse: st.phase != LoadPhase::Initialized && !st.lazy.has_browse() && browser_is_open(s, false),
    }
}

fn drop_invalid(st: &mut WorkspaceToolsSplit, flags: DropFlags) -> (bool, CloseFlags) {
    let mut changed = false;
    for key in flags.dead_drafts {
        changed |= st.lazy.drafts_mirror.remove(&key).is_some();
    }
    for key in flags.dead_worktrees {
        changed |= st.lazy.worktrees_mirror.remove(&key).is_some();
    }
    let mut closed = CloseFlags { branch_picker: false, browse: flags.orphan_browse };
    if flags.branch_picker && st.lazy.pending_branch_picker.take().is_some() {
        changed = true;
        closed.branch_picker = true;
    }
    if flags.stale_branch_picker && st.lazy.stale_branch_picker.take().is_some() {
        changed = true;
        closed.branch_picker = true;
    }
    if flags.browse && st.lazy.pending_browse.take().is_some() {
        changed = true;
        closed.browse = true;
    }
    if flags.stale_browse && st.lazy.stale_browse.take().is_some() {
        changed = true;
        closed.browse = true;
    }
    if flags.cycle && st.lazy.pending_cycle.take().is_some() {
        changed = true;
    }
    if changed {
        restore_phase_if_idle(st);
    }
    (changed || flags.orphan_browse, closed)
}

pub(super) fn mark_stale(st: &mut WorkspaceToolsSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false;
    st.lazy.pending_home_query = false;
    st.lazy.last_home_hash = None;
    st.lazy.queued_home_hash.set(None);
    st.lazy.pending_project_scope_hash = None;
    st.lazy.failed_project_scope = None;
    st.lazy.wake_gate.disarm();
    // Clear abandoned read-through worktree mirror and queued cycle action; `NEW_WORKTREE` remains
    // authoritative and `drafts_mirror` stays alive only for open drafts (pruned in `compute_drops`)
    // so `start_write` preserves `StartInNewWorktree` before the user reloads.
    let had_worktrees = !st.lazy.worktrees_mirror.is_empty();
    st.lazy.worktrees_mirror.clear();
    let had_cycle = st.lazy.pending_cycle.take().is_some();
    let mut moved = false;
    if let Some(item) = st.lazy.pending_branch_picker.take() {
        st.lazy.stale_branch_picker = Some(StaleBranchPicker { ui: item.ui, restore_composer: item.restore_composer });
        moved = true;
    }
    if let Some(item) = st.lazy.pending_browse.take() {
        st.lazy.stale_browse = Some(StaleBrowse { ui: item.ui });
        moved = true;
    }
    !was_stale || had_worktrees || had_cycle || moved
}

fn drive_requested(st: &mut WorkspaceToolsSplit, tx: &mut Tx) -> bool {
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

#[inline]
pub(crate) fn ready_tracked(s: &App) -> Option<WorkspaceToolsModule> {
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

pub(super) fn setup_waker(s: &mut App, w: Waker) {
    let schedule = build_poll_waker(s, poll);
    let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
    st.lazy.home_search_waker = Some(w);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

pub(super) fn schedule_poll_now(s: &App) {
    if let Some(schedule) = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.schedule_poll.clone())
    {
        schedule();
    } else {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            let _polled = poll(app, tx);
        }));
    }
}

pub(super) fn schedule_if_eligible(s: &App) {
    let surface_clear = surface_is_clear(s);
    let picker_clear = surface_clear_for(s, WORKTREE_PICKER_OVERLAY_ID);
    let browse_clear = surface_clear_for(s, browse::OVERLAY_ID);
    let eligible = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        st.phase == LoadPhase::Initialized
            && st.lazy.has_eligible_pending(surface_clear, picker_clear, browse_clear)
    });
    if eligible {
        schedule_poll_now(s);
    }
}

fn cancel_retry_wake_if_idle(s: &App, tx: &mut Tx) {
    if let Some(st) = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT)
        && st.lazy.failed_project_scope.is_none()
        && st.lazy.retry_wake_armed.replace(false)
    {
        tx.cancel_wake(WORKTREE_LAZY_WAKE_KEY);
    }
}

fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT) else { return };
    let Some(schedule) = st.lazy.schedule_poll.as_ref() else {
        st.lazy.wake_gate.disarm();
        return;
    };
    arm_deadline(&st.lazy.wake_gate, schedule, st.slot.next_wake_at(), now);
}

pub(super) fn request_load_inner(s: &mut App, explicit: bool, allow_retry: bool, mut tx: Option<&mut Tx>) {
    if ready_module(s).is_some() {
        if let Some(tx_ref) = tx {
            cancel_retry_wake_if_idle(s, tx_ref);
        }
        return;
    }
    let needs_waker = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .is_none_or(|st| st.lazy.schedule_poll.is_none());
    if needs_waker && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w.clone());
        setup_waker(s, w);
    }
    let (changed, settled, became_stale) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let (mut changed, mut became_stale) = (false, false);
        if is_slot_stale(st) {
            if explicit {
                became_stale = mark_stale(st);
                changed |= became_stale;
            }
        } else {
            st.lazy.explicit_request |= explicit;
            if explicit {
                st.lazy.failed_project_scope = None;
            }
            match st.phase {
                LoadPhase::Idle => {
                    let slot_failed = slot_failed_stale(&st.slot) == Some(false);
                    if !slot_failed || explicit || allow_retry {
                        if slot_failed {
                            st.lazy.failure_toast_shown = false;
                            st.lazy.wake_gate.disarm();
                        }
                        st.phase = LoadPhase::Requested { retry: slot_failed };
                        changed = true;
                    }
                }
                LoadPhase::Failed { stale: false } if explicit || allow_retry => {
                    st.lazy.failure_toast_shown = false;
                    st.lazy.wake_gate.disarm();
                    st.phase = LoadPhase::Requested { retry: true };
                    changed = true;
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => {}
            }
            if let Some(tx_ref) = tx.as_deref_mut() {
                changed |= drive_requested(st, tx_ref);
            }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale)
    };
    if changed {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
    if became_stale {
        if let Some(tx_ref) = tx {
            cancel_retry_wake_if_idle(s, tx_ref);
        }
        toast_load_failure(s, SURFACE_NAME, true);
        return;
    }
    let stay_idle = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .is_some_and(|st| st.phase == LoadPhase::Idle);
    if let Some(tx_ref) = tx {
        if settled && !stay_idle {
            let _polled = poll(s, tx_ref);
        } else {
            cancel_retry_wake_if_idle(s, tx_ref);
            sync_wake_timer(s, tx_ref.clock());
            if changed {
                wake_app(s);
            }
        }
    } else if changed || (settled && !stay_idle) {
        schedule_poll_now(s);
        wake_app(s);
    }
}

pub(crate) fn request_background_load(s: &mut App, tx: Option<&mut Tx>) {
    request_load_inner(s, false, false, tx);
}

fn take_next_batch(st: &mut WorkspaceToolsSplit, clear: (bool, bool, bool)) -> ReplayBatch {
    if clear.1 && let Some(item) = st.lazy.pending_branch_picker.take() {
        return ReplayBatch::BranchPicker(Box::new(item));
    }
    if clear.2 && let Some(item) = st.lazy.pending_browse.take() {
        return ReplayBatch::Browse(Box::new(item));
    }
    if clear.0 && let Some(item) = st.lazy.pending_cycle.take() {
        return ReplayBatch::Cycle(Box::new(item));
    }
    ReplayBatch::None
}

fn step_slot(s: &mut App, drops: DropFlags, clear: (bool, bool, bool), tx: &mut Tx) -> PollStep {
    let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
    let (mut changed, closed) = drop_invalid(st, drops);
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
            st.lazy.pending_home_query = false;
            st.lazy.last_home_hash = None;
            st.lazy.queued_home_hash.set(None);
            st.lazy.pending_project_scope_hash = None;
            st.lazy.failed_project_scope = None;
            st.lazy.drafts_mirror.clear();
            st.lazy.worktrees_mirror.clear();
            st.lazy.wake_gate.disarm();
        }
        let stale_closed = CloseFlags {
            branch_picker: st.lazy.stale_branch_picker.take().is_some(),
            browse: st.lazy.stale_browse.take().is_some(),
        };
        let home_search_waker = st.lazy.home_search_waker.take();
        let replay = take_next_batch(st, clear);
        let had_any = !matches!(replay, ReplayBatch::None) || stale_closed.branch_picker || stale_closed.browse;
        return PollStep {
            changed: changed || became_ready || had_any,
            closed: closed.or(stale_closed),
            outcome: Outcome::Ready { became_ready },
            module: Some(module),
            home_search_waker,
            replay,
        };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.lazy.wake_gate.disarm();
        st.lazy.queued_home_hash.set(None);
        let had_intent = st.lazy.has_active_intent();
        let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_intent && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
        let mut retry_wake = None;
        let cleared = if stale {
            mark_stale(st)
        } else {
            st.phase = LoadPhase::Failed { stale: false };
            st.lazy.pending_home_query = false;
            if let Some(scope_hash) = st.lazy.pending_project_scope_hash.take() {
                let now = tx.clock();
                st.lazy.failed_project_scope = Some((scope_hash, now));
                if transitioned && now.is_finite() {
                    retry_wake = Some(now + PROJECT_SCOPE_RETRY_COOLDOWN);
                }
            }
            st.lazy.pending_cycle.take().is_some()
        };
        st.lazy.explicit_request = false;
        if transitioned {
            st.lazy.failure_toast_shown |= show_toast;
        }
        return empty_step(
            changed || cleared || transitioned,
            closed,
            Outcome::Failed { stale, show_toast, retry_wake },
        );
    }
    let loading = st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
    empty_step(changed, closed, Outcome::Pending { loading })
}

fn should_wake_home_search(s: &App) -> bool {
    if *Tracked::untracked(&s.route) != Route::Home {
        return false;
    }
    let _paused = rune::tracked::Paused::new();
    let search = &*s.search;
    search.focused
        || !search.text.trim().is_empty()
        || s.home_selected().is_some()
        || s.kernel.slots.try_untracked(&HOME_SEARCH).is_some_and(|hs| !matches!(hs.hold, HomeHold::Free))
}

pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (has_browse, has_picker) = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .map_or((false, false), |st| (st.lazy.has_browse(), st.lazy.has_branch_picker()));
    if has_browse {
        sync_overlay_escape(s, browse::OVERLAY_ID);
    }
    if has_picker {
        sync_overlay_escape(s, WORKTREE_PICKER_OVERLAY_ID);
    }
    let clear = (
        surface_is_clear(s),
        surface_clear_for(s, WORKTREE_PICKER_OVERLAY_ID),
        surface_clear_for(s, browse::OVERLAY_ID),
    );
    let Some((needs_step, drops)) = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT).map(|st| {
        let has_eligible = st.phase == LoadPhase::Initialized && st.lazy.has_eligible_pending(clear.0, clear.1, clear.2);
        let needs_step = st.phase.is_requested()
            || st.slot.is_loading()
            || st.slot.is_waiting_retry()
            || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
            || has_eligible;
        (needs_step, compute_drops(s, st))
    }) else {
        return false;
    };
    if !needs_step {
        if !drops.any() {
            cancel_retry_wake_if_idle(s, tx);
            return false;
        }
        let (changed, closed) = s
            .kernel
            .slots
            .try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT)
            .map_or((false, CloseFlags::default()), |st| drop_invalid(st, drops));
        apply_closes(s, closed);
        if changed {
            s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
        }
        cancel_retry_wake_if_idle(s, tx);
        schedule_if_eligible(s);
        return changed;
    }
    let step = step_slot(s, drops, clear, tx);
    apply_closes(s, step.closed);
    if step.changed {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
    match step.outcome {
        Outcome::Pending { loading } => {
            cancel_retry_wake_if_idle(s, tx);
            if loading {
                sync_wake_timer(s, tx.clock());
            }
            step.changed
        }
        Outcome::Failed { stale, show_toast, retry_wake } => {
            if let Some(due) = retry_wake.filter(|d| d.is_finite()) {
                if let Some(st) = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT) {
                    st.lazy.retry_wake_armed.set(true);
                }
                tx.wake_at_key(WORKTREE_LAZY_WAKE_KEY, due);
            } else {
                cancel_retry_wake_if_idle(s, tx);
            }
            if show_toast {
                toast_load_failure(s, SURFACE_NAME, stale);
            }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            cancel_retry_wake_if_idle(s, tx);
            let Some(module) = step.module else { return step.changed };
            let mut replayed = false;
            if became_ready
                && let Some(waker) = step.home_search_waker.or_else(|| Tracked::untracked(&s.waker).clone())
            {
                (module.home_search_set_waker)(s, waker);
            }
            replayed |= match step.replay {
                ReplayBatch::None => false,
                ReplayBatch::BranchPicker(item) => replay_branch_picker(s, module, *item, tx),
                ReplayBatch::Browse(item) => replay_browse(s, module, *item, tx),
                ReplayBatch::Cycle(item) => replay_cycle(s, module, *item, tx),
            };
            if became_ready && should_wake_home_search(s) {
                replayed |= (module.poll_home_search)(s, tx);
            }
            schedule_if_eligible(s);
            step.changed || became_ready || replayed
        }
    }
}
