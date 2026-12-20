//! Async loader coordination, `ReplayBatch` scheduling, and pending UI open/dismiss state for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;

use opencode_feature_workspace_tools::new_worktree::TriggerBranch;
use opencode_kernel::AppOverlays;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker};
use session_view::palette::Pal;

use super::modal::{
    BROWSE_BUTTON_KEYS, PICKER_BUTTON_KEYS, render_branch_picker, render_browse,
    render_unloaded_trigger,
};
use super::pending::{
    BRANCH_TRIGGER, BrowseRequest, DropFlags, MAX_STASHED, PendingBranchPicker, PendingBrowse,
    PendingCycle, PendingDraft, PendingExisting, PendingWorktrees, ServerOrigin, StaleBranchPicker,
    StaleBrowse, SyncState, UiOrigin, WORKTREE_PICKER_OVERLAY_ID, branch_picker_valid,
    browse_valid, browser_is_open, consumes_pending_key, cycle_valid, draft_valid,
    replay_branch_picker, replay_browse, replay_cycle, replay_sync_state, retain_mask,
    stale_branch_picker_valid, stale_browse_valid, surface_clear_for, surface_is_clear,
};
use super::wake::{WakeGate, arm_deadline, build_poll_waker};
use super::{WORKSPACE_TOOLS_SPLIT, WorkspaceToolsModule, WorkspaceToolsSplit, ready_module};
use crate::home_search::{HOME_SEARCH, HomeHold};
use crate::new_worktree::NEW_WORKTREE;
use crate::surfaces::split::{LoadPhase, slot_failed_stale, toast_load_failure, wake_app};
use crate::view::home::browse;
use crate::{App, Route};

const SURFACE_NAME: &str = "workspace tools";

#[derive(Default)]
pub(super) struct State {
    schedule_poll: Option<Waker>,
    home_search_waker: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pub(super) pending_drafts: Vec<PendingDraft>,
    pub(super) pending_worktrees: Vec<PendingWorktrees>,
    pub(super) pending_existing: Vec<PendingExisting>,
    pending_branch_picker: Option<PendingBranchPicker>,
    stale_branch_picker: Option<StaleBranchPicker>,
    pending_browse: Option<PendingBrowse>,
    stale_browse: Option<StaleBrowse>,
    pending_cycle: Option<PendingCycle>,
    pub(super) pending_home_query: bool,
    pub(super) last_home_hash: Option<u64>,
    pub(super) queued_home_hash: Cell<Option<u64>>,
    pub(super) last_project_scope_hash: Option<u64>,
    pub(super) explicit_request: bool,
    failure_toast_shown: bool,
}

impl State {
    fn has_sync_state(&self) -> bool {
        !self.pending_drafts.is_empty()
            || !self.pending_worktrees.is_empty()
            || !self.pending_existing.is_empty()
    }

    fn has_active_intent(&self) -> bool {
        self.pending_branch_picker.is_some()
            || self.pending_browse.is_some()
            || self.pending_cycle.is_some()
            || self.pending_home_query
    }

    fn has_eligible_pending(&self, surface_clear: bool, picker_clear: bool, browse_clear: bool) -> bool {
        self.has_sync_state()
            || (picker_clear && self.pending_branch_picker.is_some())
            || (browse_clear && self.pending_browse.is_some())
            || (surface_clear && self.pending_cycle.is_some())
    }

    fn has_branch_picker(&self) -> bool {
        self.pending_branch_picker.is_some() || self.stale_branch_picker.is_some()
    }

    fn has_browse(&self) -> bool {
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
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool },
}

enum ReplayBatch {
    None,
    SyncState(Box<SyncState>),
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

fn is_slot_stale(st: &WorkspaceToolsSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}

pub(super) fn restore_phase_if_idle(st: &mut WorkspaceToolsSplit) {
    if st.lazy.has_active_intent() {
        return;
    }
    st.lazy.explicit_request = false;
    if st.phase.is_requested() && !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = slot_failed_stale(&st.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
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

fn mask_dead<T>(items: &[T], valid: impl Fn(&T) -> bool) -> u32 {
    let mut mask = 0u32;
    for (idx, item) in items.iter().enumerate() {
        if idx < MAX_STASHED && !valid(item) {
            mask |= 1u32 << idx;
        }
    }
    mask
}

fn compute_drops(s: &App, st: &WorkspaceToolsSplit) -> DropFlags {
    DropFlags {
        dead_drafts: mask_dead(&st.lazy.pending_drafts, |d| draft_valid(s, d)),
        dead_worktrees: mask_dead(&st.lazy.pending_worktrees, |w| w.server_origin.is_live_and_signed_in()),
        dead_existing: mask_dead(&st.lazy.pending_existing, |e| e.server_origin.is_live_and_signed_in()),
        branch_picker: st.lazy.pending_branch_picker.as_ref().is_some_and(|p| !branch_picker_valid(s, p, false)),
        stale_branch_picker: st.lazy.stale_branch_picker.as_ref().is_some_and(|p| !stale_branch_picker_valid(s, p, false)),
        browse: st.lazy.pending_browse.as_ref().is_some_and(|p| !browse_valid(s, p, false)),
        stale_browse: st.lazy.stale_browse.as_ref().is_some_and(|p| !stale_browse_valid(s, p, false)),
        cycle: st.lazy.pending_cycle.as_ref().is_some_and(|p| !cycle_valid(s, p)),
        orphan_browse: st.phase != LoadPhase::Initialized && !st.lazy.has_browse() && browser_is_open(s, false),
    }
}

fn drop_invalid(st: &mut WorkspaceToolsSplit, flags: DropFlags) -> (bool, CloseFlags) {
    let mut changed = retain_mask(&mut st.lazy.pending_drafts, flags.dead_drafts)
        | retain_mask(&mut st.lazy.pending_worktrees, flags.dead_worktrees)
        | retain_mask(&mut st.lazy.pending_existing, flags.dead_existing);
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

fn mark_stale(st: &mut WorkspaceToolsSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false;
    st.lazy.pending_home_query = false;
    st.lazy.queued_home_hash.set(None);
    st.lazy.wake_gate.disarm();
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
    !was_stale || had_cycle || moved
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
            match st.phase {
                LoadPhase::Idle => {
                    st.phase = LoadPhase::Requested { retry: false };
                    changed = true;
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
        toast_load_failure(s, SURFACE_NAME, true);
        return;
    }
    if let Some(tx_ref) = tx {
        if settled {
            let _polled = poll(s, tx_ref);
        } else {
            sync_wake_timer(s, tx_ref.clock());
            if changed {
                wake_app(s);
            }
        }
    } else if changed || settled {
        schedule_poll_now(s);
        wake_app(s);
    }
}

pub(crate) fn request_background_load(s: &mut App, tx: Option<&mut Tx>) {
    request_load_inner(s, false, false, tx);
}

pub(super) fn request_cycle_location(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let server_origin = ServerOrigin::capture_active(s);
    if !server_origin.is_live_and_signed_in() {
        return;
    }
    let ui = UiOrigin::capture_active(s);
    let stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            true
        } else {
            st.lazy.pending_cycle = Some(PendingCycle { ui, server_origin, draft_id, event: Box::new(ev.clone()) });
            false
        }
    };
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if stale {
        toast_load_failure(s, SURFACE_NAME, true);
    } else {
        request_load_inner(s, true, true, Some(tx));
    }
}

pub(in super::super) fn request_branch_picker(s: &mut App, tx: &mut Tx) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let server_origin = ServerOrigin::capture_active(s);
    if !server_origin.is_live_and_signed_in() {
        return;
    }
    let ui = UiOrigin::capture_active(s);
    let composer_focused = Tracked::untracked(&s.composer).focused;
    let (is_stale, prev_open) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let prev_open = st.lazy.has_branch_picker();
        let prev_restore = st
            .lazy
            .pending_branch_picker
            .as_ref()
            .map(|p| p.restore_composer)
            .or_else(|| st.lazy.stale_branch_picker.as_ref().map(|p| p.restore_composer))
            .unwrap_or(false);
        let restore_composer = composer_focused || prev_restore;
        st.lazy.pending_branch_picker = None;
        st.lazy.stale_branch_picker = None;
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_branch_picker = Some(StaleBranchPicker { ui, restore_composer });
            (true, prev_open)
        } else {
            st.lazy.pending_branch_picker = Some(PendingBranchPicker { ui, server_origin, draft_id, restore_composer });
            (false, prev_open)
        }
    };
    if composer_focused {
        s.composer.focused = false;
    }
    tx.instant();
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if !prev_open {
        AppOverlays::on_overlay_opened(s, WORKTREE_PICKER_OVERLAY_ID, Some(BRANCH_TRIGGER.to_owned()));
    }
    if is_stale {
        if !prev_open {
            toast_load_failure(s, "branch picker", true);
        }
    } else {
        request_load_inner(s, true, true, Some(tx));
    }
}

pub(super) fn toggle_branch_picker(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        if s.kernel.slots.get(&NEW_WORKTREE).picker.is_open() {
            (m.close_branch_picker)(s, tx);
        } else {
            (m.open_branch_picker)(s, tx);
        }
        return;
    }
    let open = s.kernel.slots.try_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| st.lazy.has_branch_picker());
    if open {
        dismiss_branch_picker(s, true, tx);
    } else {
        request_branch_picker(s, tx);
    }
}

pub(in super::super) fn dismiss_branch_picker(s: &mut App, restore: bool, tx: &mut Tx) {
    let removed = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).and_then(|st| {
        let pending = st.lazy.pending_branch_picker.take().map(|p| p.restore_composer);
        let stale = st.lazy.stale_branch_picker.take().map(|p| p.restore_composer);
        let restore_composer = pending.or(stale)?;
        restore_phase_if_idle(st);
        Some(restore_composer)
    });
    let Some(restore_composer) = removed else { return };
    tx.instant();
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    AppOverlays::on_overlay_closed(s, WORKTREE_PICKER_OVERLAY_ID);
    if restore && restore_composer && s.fixture_run.stage.is_none() && s.has_composer() {
        s.composer.focused = true;
    }
    schedule_if_eligible(s);
}

pub(in super::super) fn dismiss_branch_picker_overlay(s: &mut App, tx: &mut Tx) {
    dismiss_branch_picker(s, true, tx);
}

pub(super) fn retry_branch_picker(s: &mut App, tx: &mut Tx) {
    let valid = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.pending_branch_picker.as_ref())
        .is_some_and(|p| branch_picker_valid(s, p, false));
    if valid {
        request_load_inner(s, true, true, Some(tx));
    } else {
        dismiss_branch_picker(s, true, tx);
    }
}

pub(in super::super) fn is_branch_picker_pending_open(s: &App) -> bool {
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    let Some(valid) = st.lazy.check_branch_picker(s, true) else { return false };
    if !valid || (st.phase != LoadPhase::Initialized && st.slot.value().is_some()) {
        schedule_poll_now(s);
    } else if st.phase == LoadPhase::Initialized {
        schedule_if_eligible(s);
    }
    valid
}

pub(in super::super) fn branch_picker_pending_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(valid) = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.check_branch_picker(s, false))
    else {
        return false;
    };
    if ev.key == Key::Escape {
        dismiss_branch_picker(s, true, tx);
        return valid;
    }
    valid && consumes_pending_key(ev, tx, PICKER_BUTTON_KEYS)
}

pub(in super::super) fn unloaded_trigger(s: &App, p: &Pal, current: TriggerBranch<'_>) -> El {
    render_unloaded_trigger(s, p, current)
}

pub(in super::super) fn pending_branch_picker_view(s: &App, p: &Pal) -> Option<[El; 2]> {
    render_branch_picker(s, p)
}

fn install_browse(
    s: &mut App,
    ui: Box<UiOrigin>,
    request: BrowseRequest,
    was_open: bool,
    temp_swapped: bool,
    tx: &mut Tx,
) {
    let is_stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        st.lazy.pending_browse = None;
        st.lazy.stale_browse = None;
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_browse = Some(StaleBrowse { ui });
            true
        } else {
            st.lazy.pending_browse = Some(PendingBrowse { ui, request });
            false
        }
    };
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if is_stale {
        if !was_open {
            toast_load_failure(s, "project browser", true);
        }
    } else {
        request_load_inner(s, true, true, (!temp_swapped).then_some(tx));
    }
}

pub(crate) fn request_browse_open(s: &mut App, tx: &mut Tx) {
    let (ui, temp_swapped) = UiOrigin::capture_for_browse(s);
    let was_open = browse::begin_unloaded_projects(s, tx);
    install_browse(s, ui, BrowseRequest::Projects, was_open, temp_swapped, tx);
}

pub(crate) fn request_browse_history(s: &mut App, key: &ServerKey, project: &Project, tx: &mut Tx) {
    let Some(server_origin) = ServerOrigin::capture_for(s, key) else { return };
    let (ui, temp_swapped) = UiOrigin::capture_for_browse(s);
    let was_open = browse::begin_unloaded_history(s, key, project, tx);
    let request = BrowseRequest::History { server_origin, server: key.clone(), project: project.clone() };
    install_browse(s, ui, request, was_open, temp_swapped, tx);
}

pub(crate) fn cancel_pending_browse(s: &mut App) {
    let cleared = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        let had = st.lazy.pending_browse.take().is_some() | st.lazy.stale_browse.take().is_some();
        if had {
            restore_phase_if_idle(st);
        }
        had
    });
    if cleared {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
        schedule_if_eligible(s);
    }
}

pub(crate) fn has_pending_browse(s: &App) -> bool {
    s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT).lazy.has_browse()
}

pub(super) fn retry_browse(s: &mut App, tx: &mut Tx) {
    let valid = s
        .kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .and_then(|st| st.lazy.pending_browse.as_ref())
        .is_some_and(|p| browse_valid(s, p, false));
    if valid {
        request_load_inner(s, true, true, Some(tx));
    } else {
        browse::close(s, tx);
    }
}

pub(crate) fn browse_pending_key(ev: &KeyEvent, tx: &Tx) -> bool {
    consumes_pending_key(ev, tx, BROWSE_BUTTON_KEYS)
}

pub(crate) fn pending_browse_view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    render_browse(s, p, cx)
}

fn take_next_batch(st: &mut WorkspaceToolsSplit, clear: (bool, bool, bool)) -> ReplayBatch {
    if st.lazy.has_sync_state() {
        let sync = SyncState {
            drafts: std::mem::take(&mut st.lazy.pending_drafts),
            worktrees: std::mem::take(&mut st.lazy.pending_worktrees),
            existing: std::mem::take(&mut st.lazy.pending_existing),
        };
        return ReplayBatch::SyncState(Box::new(sync));
    }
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
            st.lazy.last_project_scope_hash = None;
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
        let cleared = if stale {
            mark_stale(st)
        } else {
            st.phase = LoadPhase::Failed { stale: false };
            st.lazy.pending_home_query = false;
            st.lazy.pending_cycle.take().is_some()
        };
        st.lazy.explicit_request = false;
        if transitioned {
            st.lazy.failure_toast_shown |= show_toast;
        }
        return empty_step(changed || cleared || transitioned, closed, Outcome::Failed { stale, show_toast });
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
    let clear = (surface_is_clear(s), surface_clear_for(s, WORKTREE_PICKER_OVERLAY_ID), surface_clear_for(s, browse::OVERLAY_ID));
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
            if loading {
                sync_wake_timer(s, tx.clock());
            }
            step.changed
        }
        Outcome::Failed { stale, show_toast } => {
            if show_toast {
                toast_load_failure(s, SURFACE_NAME, stale);
            }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            let Some(module) = step.module else { return step.changed };
            let mut replayed = false;
            if became_ready
                && let Some(waker) = step.home_search_waker.or_else(|| Tracked::untracked(&s.waker).clone())
            {
                (module.home_search_set_waker)(s, waker);
            }
            replayed |= match step.replay {
                ReplayBatch::None => false,
                ReplayBatch::SyncState(sync) => replay_sync_state(s, module, *sync),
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
