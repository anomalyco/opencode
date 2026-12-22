//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("project_switcher")]`) for
//! the Project / Worktree switcher (`Target::Project`, `opencode_feature_switcher::project`) and
//! the project-management / session-import vtable (`ProjectsVtable`), decoupled from
//! `#[rune::split("switcher")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds keep `project::*` and `ProjectsVtable` on the eager `SwitcherModule` returned
//! synchronously before Frame 0 with zero deferral. Per-window state lives inside
//! [`SWITCHER_SPLIT`] (`0` new `App` fields, `0` extra `StateSlots` registrations). `forget_server`,
//! sign-out, removal, route, and server-switch cancellations are enforced through `UiOrigin` and
//! `ServerOrigin` checkout-token checks on every `poll_projects` tick and before replay.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `link_section` / `extern "C"` glue under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::Arc;

use opencode_feature_switcher::project::{self, ProjectSwitcher};
use opencode_feature_switcher::{PROJECT_OVERLAY_ID, SwitcherPhase};
use opencode_i18n::t;
use opencode_kernel::{AppEnv, AppOverlays};
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, WakeKey, Waker, col, row, text};
use rune_kit::ButtonVariant;
use session_view::dialog::DialogSize;
use session_view::palette::Pal;

use super::modal;
use super::origin::UiOrigin;
use super::pending::{self, PendingProjectOpen, PendingProjects};
use super::projects::{self, ProjectsVtable};
use super::{
    PROJECT_SWITCHER, ProjectAction, SWITCHER, SWITCHER_SPLIT, Target, begin_replace_siblings,
    direct_open, end_replace_siblings, lazy, remote_split,
};
use crate::App;
use crate::palette::kit;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, reload_browser_page, slot_failed_stale,
    toast_load_failure, wake_app,
};
use crate::widgets::{self, DialogKind, Fit};

const SURFACE_NAME: &str = "Project switcher";
const PROJECTS_SURFACE: &str = "Projects";
/// Unique even ASCII `WakeKey` (`b"prj_swt0"`, LSB `0`) for `project_switcher` retry/timeout wakes.
const PROJECT_SWITCHER_WAKE_KEY: WakeKey = WakeKey::new(0x7072_6a5f_7377_7430);

/// `Copy` vtable of plain function pointers returned across `#[rune::split("project_switcher")]`.
#[derive(Clone, Copy)]
pub(super) struct ProjectSwitcherModule {
    pub(super) open_now: fn(&mut App),
    close: fn(&mut App, bool),
    close_with_tx: fn(&mut App, bool, &mut Tx),
    key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    render: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(super) action: fn(&mut App, ProjectAction<'_>, &mut Tx),
    pub(super) poll: fn(&mut App) -> bool,
    blur: fn(&mut App) -> bool,
    pub(super) projects: ProjectsVtable,
}

fn project_action_impl(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    match action {
        ProjectAction::Toggle => project::toggle(s, tx),
        ProjectAction::Worktrees(id) => project::open_worktrees(s, id, tx),
        ProjectAction::WorktreeDialog { project: id, omit } => project::open_worktree_dialog(s, id, omit, tx),
        ProjectAction::DrillWorktrees(id) => project::drill_worktrees(s, id, tx),
        ProjectAction::GitLocation(base) => project::open_git_location(s, base, tx),
    }
}

fn blur_impl(s: &mut App) -> bool {
    if !s.kernel.slots.try_untracked(&PROJECT_SWITCHER).is_some_and(|ps| ps.search.focused) { return false; }
    s.kernel.slots.try_get_mut(&PROJECT_SWITCHER).is_some_and(|ps| { ps.search.focused = false; true })
}

fn build_module() -> ProjectSwitcherModule {
    ProjectSwitcherModule {
        open_now: |s| project::open(s),
        close: |s, r| project::close(s, r),
        close_with_tx: |s, r, tx| project::close_with_tx(s, r, tx),
        key: |s, ev, tx| project::key(s, ev, tx),
        render: |s, p, cx| project::view(s, p, cx).into(),
        action: project_action_impl,
        poll: |s| project::poll(s),
        blur: blur_impl,
        projects: projects::build_vtable(),
    }
}

mod loader {
    use super::{ProjectSwitcherModule, build_module};

    #[rune::split("project_switcher")]
    pub(super) async fn load_project_switcher_module() -> ProjectSwitcherModule { build_module() }
}

struct ModalOrigin { origin: UiOrigin, restore_composer: bool, restore_focus: Option<String> }
struct PendingModal { kind: Box<PendingProjectOpen>, ctx: Box<ModalOrigin> }
struct StaleModal { ctx: Box<ModalOrigin> }

enum Outcome {
    Pending { dropped: bool, due: Option<f64> },
    Failed { stale: bool, dropped: bool, toast: Option<&'static str> },
    Ready { became_ready: bool, pending: Option<PendingModal>, dropped: bool, dropped_stale: bool },
}

// Keep `ProjectSwitcherModule` outside `Outcome` to avoid `clippy::large_enum_variant`.
struct PollStep { changed: bool, module: Option<ProjectSwitcherModule>, outcome: Outcome }

/// Per-window loader slot, deferred open/action queues, and wake gate inside [`SWITCHER_SPLIT`].
pub(super) struct ProjectSwitcherSplit {
    slot: SplitSlot<ProjectSwitcherModule>,
    pub(super) phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending: Option<PendingModal>,
    stale: Option<StaleModal>,
    pub(super) projects: PendingProjects,
    failure_toast_shown: bool,
}

impl Default for ProjectSwitcherSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_project_switcher_module).with_wake_key(PROJECT_SWITCHER_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            pending: None,
            stale: None,
            projects: PendingProjects::default(),
            failure_toast_shown: false,
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for ProjectSwitcherSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl ProjectSwitcherSplit {
    #[inline]
    fn ready_module(&self) -> Option<ProjectSwitcherModule> {
        (self.phase == LoadPhase::Initialized).then(|| self.slot.value().copied()).flatten()
    }
    #[inline]
    fn is_active(&self) -> bool { self.slot.is_loading() || self.slot.is_waiting_retry() }
    #[inline]
    fn is_stale(&self) -> bool {
        matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true)
    }
    #[inline]
    fn is_settled_terminal(&self) -> bool {
        self.phase == LoadPhase::Initialized || self.slot.value().is_some() || self.is_stale()
    }
    #[inline]
    fn has_active_modal(&self) -> bool { self.pending.is_some() || self.stale.is_some() }

    fn active_modal(&self) -> Option<&ModalOrigin> {
        match &self.pending {
            Some(p) => Some(&p.ctx),
            None => self.stale.as_ref().map(|m| &*m.ctx),
        }
    }

    fn take_modal(&mut self) -> Option<Box<ModalOrigin>> {
        match self.pending.take() {
            Some(p) => Some(p.ctx),
            None => self.stale.take().map(|m| m.ctx),
        }
    }

    fn clear_waker(&mut self) {
        self.wake_gate.disarm();
        self.schedule_poll = None;
        self.slot.clear_waker();
    }

    fn restore_unstarted_phase(&mut self) {
        if self.phase.is_requested() && !self.is_active() {
            self.phase = match slot_failed_stale(&self.slot) {
                Some(stale) => LoadPhase::Failed { stale },
                None => LoadPhase::Idle,
            };
        }
    }
}

#[inline]
fn direct_open_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&PROJECT_SWITCHER).is_some_and(ProjectSwitcher::is_open)
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<ProjectSwitcherModule> {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT)?.project.ready_module()
}

#[inline]
pub(super) fn is_stale(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.project.is_stale())
}

#[inline]
pub(super) fn has_pending(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.project.has_active_modal())
}

pub(super) fn setup_waker(s: &mut App, w: Waker) {
    let pr = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).project;
    if pr.schedule_poll.is_none() && !pr.is_settled_terminal() { pr.slot.set_waker(w); }
}

fn ensure_waker(s: &mut App) {
    let needs = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .is_none_or(|st| st.project.schedule_poll.is_none() && !st.project.is_settled_terminal());
    if !needs { return; }
    let schedule = build_poll_waker(s, poll);
    let pr = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).project;
    if pr.schedule_poll.is_none() && !pr.is_settled_terminal() {
        pr.schedule_poll = Some(Arc::clone(&schedule));
        pr.slot.set_waker(schedule);
    }
}

pub(super) fn schedule_poll_now(s: &App) {
    let schedule = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.project.schedule_poll.clone());
    match schedule {
        Some(wake) => wake(),
        None => {
            let _paused = Paused::new();
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
        }
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
        match st.project.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.project.wake_gate, schedule, valid, tx.clock()),
            None => st.project.wake_gate.disarm(),
        }
    }
    match valid {
        Some(d) => tx.wake_at_key(PROJECT_SWITCHER_WAKE_KEY, d),
        None => tx.cancel_wake(PROJECT_SWITCHER_WAKE_KEY),
    }
}

fn active_modal_invalid(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.project.active_modal())
        .is_some_and(|ctx| !ctx.origin.is_valid(s, false))
}

fn reset_active_slot(s: &mut App, tx: &mut Tx) {
    let direct_open = direct_open_untracked(s);
    let (touched, cancel_wake) = match s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) {
        Some(st) if !st.project.has_active_modal() && !st.project.projects.has_pending()
            && !direct_open && !st.project.is_settled_terminal() =>
        {
            let pr = &mut st.project;
            pr.wake_gate.disarm();
            let prev = pr.phase;
            let reset = pr.is_active() && pr.slot.reset(tx);
            if reset { pr.phase = LoadPhase::Idle; } else { pr.restore_unstarted_phase(); }
            (reset || pr.phase != prev, true)
        }
        _ => (false, false),
    };
    if touched { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    if cancel_wake { sync_wake(s, tx, None); }
}

fn take_modal_for_cancel(s: &mut App) -> Option<(Box<ModalOrigin>, bool)> {
    let (removed, need_reset) = {
        let st = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT)?;
        let removed = st.project.take_modal()?;
        if st.project.phase.is_failed() { let _cleared = st.project.projects.clear(); }
        let keep = st.project.projects.has_pending();
        if !keep {
            st.project.wake_gate.disarm();
            st.project.restore_unstarted_phase();
        }
        (removed, !keep && st.project.is_active())
    };
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    AppOverlays::on_overlay_closed(s, PROJECT_OVERLAY_ID);
    Some((removed, need_reset))
}

pub(super) fn cancel_pending_for_sibling(s: &mut App) -> Option<(bool, Option<String>)> {
    let valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.project.active_modal())
        .is_some_and(|ctx| ctx.origin.is_valid(s, false));
    let (removed, need_reset) = take_modal_for_cancel(s)?;
    if need_reset { schedule_poll_now(s); }
    valid.then_some((removed.restore_composer, removed.restore_focus))
}

pub(super) fn request_load(s: &mut App, mut tx: Option<&mut Tx>) {
    ensure_waker(s);
    let (changed, settled, need_later, due) = {
        let pr = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).project;
        let prev = pr.phase;
        let mut changed = false;
        let mut need_later = false;
        if !pr.is_settled_terminal() {
            match pr.phase {
                LoadPhase::Idle => {
                    let retry = pr.slot.is_failed();
                    if retry { pr.failure_toast_shown = false; pr.wake_gate.disarm(); }
                    pr.phase = LoadPhase::Requested { retry };
                }
                LoadPhase::Failed { stale: false } => {
                    pr.failure_toast_shown = false;
                    pr.wake_gate.disarm();
                    pr.phase = LoadPhase::Requested { retry: true };
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { stale: true } => {}
            }
            if pr.phase.is_requested() {
                match tx.as_deref_mut() {
                    Some(t) if pr.slot.is_idle() => changed |= pr.slot.load(t),
                    Some(t) if pr.slot.is_failed() => {
                        pr.failure_toast_shown = false;
                        pr.phase = LoadPhase::Requested { retry: false };
                        changed |= pr.slot.retry(t);
                    }
                    Some(_) => {}
                    None => {
                        if pr.slot.is_failed() {
                            pr.failure_toast_shown = false;
                            pr.phase = LoadPhase::Requested { retry: true };
                        }
                        need_later = true;
                    }
                }
            }
        }
        let settled = pr.slot.value().is_some() || pr.slot.is_failed();
        let due = (!settled && pr.is_active()).then(|| pr.slot.next_wake_at()).flatten();
        (changed || pr.phase != prev, settled, need_later, due)
    };
    if changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    match tx {
        Some(t) if settled => { let _polled = poll(s, t); }
        Some(t) => { sync_wake(s, t, due); if changed { wake_app(s); } }
        None if need_later || settled => schedule_poll_now(s),
        None => {}
    }
}

fn retry_load(s: &mut App, tx: &mut Tx) {
    if !has_pending(s) || active_modal_invalid(s) { cancel_pending(s, false, Some(tx)); return; }
    request_load(s, Some(tx));
}

fn request_open(s: &mut App, kind: PendingProjectOpen, mut tx: Option<&mut Tx>) {
    let origin = { let _paused = Paused::new(); UiOrigin::capture(s, true) };
    let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned).filter(|k| {
        !matches!(
            k.as_str(),
            "switcher-input" | "project-switcher-input" | "directory-picker-input"
                | "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"
                | "remote-picker-split-retry" | "remote-picker-split-reload" | "remote-picker-split-close"
        )
    });
    let (composer_focused, search_focused) = (Tracked::untracked(&s.composer).focused, Tracked::untracked(&s.search).focused);
    let picker_open = s.composer_ext.pickers.open().is_some();
    let (switcher_origin, switcher_open) = match s.kernel.slots.try_untracked(&SWITCHER) {
        Some(sw) => (sw.restore_origin(), sw.is_open()),
        None => (None, false),
    };
    let prev_valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.project.active_modal()).is_some_and(|ctx| ctx.origin.is_valid(s, false));
    let switcher_pending_focus = lazy::cancel_switcher_for_sibling(s);
    let mut remote_sibling = remote_split::take_pending_for_sibling(s);
    let remote_focus = remote_sibling.as_mut().and_then(|sib| sib.restore.take());
    let (stale, was_open, overlay_focus) = {
        let pr = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).project;
        let stale = pr.is_stale();
        let (was_open, prev_ctx) = match pr.take_modal() {
            Some(ctx) => (true, prev_valid.then_some(*ctx)),
            None => (false, None),
        };
        let (prev_restore_composer, prev_restore_focus) = match prev_ctx {
            Some(c) => (c.restore_composer, c.restore_focus),
            None => match switcher_origin.or(switcher_pending_focus).or(remote_focus) {
                Some((rc, rf)) => (rc, rf),
                None => (false, None),
            },
        };
        let restore_composer = composer_focused || picker_open || prev_restore_composer;
        let restore_focus = prev_restore_focus.or(return_focus);
        let overlay_focus = restore_focus.clone();
        let ctx = Box::new(ModalOrigin { origin, restore_composer, restore_focus });
        if stale {
            pr.phase = LoadPhase::Failed { stale: true };
            pr.clear_waker();
            let _cleared = pr.projects.clear();
            pr.stale = Some(StaleModal { ctx });
        } else {
            pr.pending = Some(PendingModal { kind: Box::new(kind), ctx });
        }
        (stale, was_open, overlay_focus)
    };
    if switcher_open && let Some(m) = super::ready_module(s) { (m.close)(s, false, Target::Switcher); }
    if composer_focused { s.composer.focused = false; }
    if search_focused { s.search.focused = false; }
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    if !was_open {
        AppOverlays::on_overlay_opened(s, PROJECT_OVERLAY_ID, overlay_focus);
        if stale { toast_load_failure(s, SURFACE_NAME, true); }
    }
    if let Some(sib) = remote_sibling {
        remote_split::finish_sibling_cancel(s, sib, tx.as_deref_mut());
        if Tracked::untracked(&s.composer).focused { s.composer.focused = false; }
    }
    if !stale { request_load(s, tx); }
}

fn restore_after_cancel(s: &mut App, ctx: ModalOrigin, restore: bool, tx: Option<&mut Tx>) {
    if !restore { return; }
    let can_composer = ctx.restore_composer && s.has_composer()
        && !crate::location_missing::replaces_composer(s) && s.fixture_run.stage.is_none();
    if can_composer {
        s.composer.focused = true;
    } else if !ctx.restore_composer && let Some(key) = ctx.restore_focus && let Some(tx) = tx {
        tx.return_focus(key, tx.focus_visible());
    }
}

fn cancel_pending(s: &mut App, restore: bool, mut tx: Option<&mut Tx>) {
    let Some((removed, need_reset)) = take_modal_for_cancel(s) else { return };
    if need_reset {
        match tx.as_deref_mut() {
            Some(t) => reset_active_slot(s, t),
            None => schedule_poll_now(s),
        }
    }
    restore_after_cancel(s, *removed, restore, tx);
}

fn project_action_opens(s: &App, action: &ProjectAction<'_>) -> bool {
    match action {
        ProjectAction::Toggle => !direct_open_untracked(s),
        ProjectAction::Worktrees(_) | ProjectAction::WorktreeDialog { .. } => true,
        ProjectAction::DrillWorktrees(_) => false,
        ProjectAction::GitLocation(true) if s.draft_creates() => false,
        ProjectAction::GitLocation(_) => s.draft_project().is_some_and(|p| opencode_kit::project::project_git(&p.id)),
    }
}

pub(super) fn is_open(s: &App) -> bool {
    let split = s.kernel.slots.get(&SWITCHER_SPLIT);
    if split.project.phase == LoadPhase::Initialized { direct_open(s, Target::Project) } else { split.project.has_active_modal() }
}

pub(super) fn open_now(s: &mut App) {
    match ready_module(s) {
        Some(m) => {
            let seeded = begin_replace_siblings(s, Target::Project, true, None);
            (m.open_now)(s);
            end_replace_siblings(s, seeded, true);
        }
        None => request_open(s, PendingProjectOpen::OpenNow, None),
    }
}

pub(super) fn project_action(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        let seeded = if (remote_split::has_pending(s) || lazy::has_pending(s)) && project_action_opens(s, &action) {
            begin_replace_siblings(s, Target::Project, true, Some(tx))
        } else {
            None
        };
        (m.action)(s, action, tx);
        end_replace_siblings(s, seeded, true);
        return;
    }
    let kind = match action {
        ProjectAction::Toggle if has_pending(s) => { dismiss(s, tx); return; }
        ProjectAction::Toggle => PendingProjectOpen::Toggle,
        ProjectAction::Worktrees(id) => PendingProjectOpen::Worktrees(id.to_owned()),
        ProjectAction::WorktreeDialog { project, omit } => PendingProjectOpen::WorktreeDialog { project: project.to_owned(), omit },
        ProjectAction::DrillWorktrees(id) if has_pending(s) => PendingProjectOpen::Worktrees(id.to_owned()),
        ProjectAction::DrillWorktrees(_) => return,
        ProjectAction::GitLocation(true) if s.draft_creates() => { s.open_branch_picker(tx); return; }
        ProjectAction::GitLocation(base) if s.draft_project().is_some_and(|p| opencode_kit::project::project_git(&p.id)) => {
            PendingProjectOpen::GitLocation(base)
        }
        ProjectAction::GitLocation(_) => return,
    };
    tx.instant();
    request_open(s, kind, Some(tx));
}

pub(super) fn dismiss(s: &mut App, tx: &mut Tx) {
    tx.instant();
    match ready_module(s) {
        Some(m) => (m.close_with_tx)(s, true, tx),
        None => cancel_pending(s, true, Some(tx)),
    }
}

pub(super) fn close(s: &mut App, restore: bool) {
    match ready_module(s) {
        Some(m) => (m.close)(s, restore),
        None => cancel_pending(s, restore, None),
    }
}

pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) { return (m.key)(s, ev, tx); }
    if !has_pending(s) { return false; }
    if ev.key == Key::Escape { dismiss(s, tx); return true; }
    modal::consumes_pending_key(ev, tx)
}

pub(super) fn blur(s: &mut App) -> bool { ready_module(s).is_some_and(|m| (m.blur)(s)) }

/// Polls the `project_switcher` split slot, prunes invalidated intents, resets cancelled in-flight
/// loads, updates `PROJECT_SWITCHER_WAKE_KEY` / deadline timers, and replays pending requests.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let had_projects = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.project.projects.has_pending());
    let pruned = had_projects && pending::prune_only(s);
    let direct_open = direct_open_untracked(s);
    let drop_modal = active_modal_invalid(s);
    let (needs_step, need_direct_load, has_projects) = match s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
        Some(st) => {
            let pr = &st.project;
            let ready = pr.ready_module().is_some();
            (
                pr.is_active() || pr.phase.is_requested() || (pr.slot.value().is_some() && !ready),
                direct_open && !ready && !pr.phase.is_failed(),
                pr.projects.has_pending(),
            )
        }
        None => (false, direct_open, false),
    };
    if !needs_step && !need_direct_load {
        let mut changed = pruned;
        if drop_modal && let Some(toast) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT).and_then(|st| {
            let _removed = st.project.take_modal()?;
            let stale = matches!(st.project.phase, LoadPhase::Failed { stale: true });
            let cleared = st.project.phase.is_failed() && st.project.projects.clear();
            let toast = (cleared && !st.project.failure_toast_shown).then_some(stale);
            if toast.is_some() { st.project.failure_toast_shown = true; }
            Some(toast)
        }) {
            s.kernel.slots.touch(&SWITCHER_SPLIT);
            AppOverlays::on_overlay_closed(s, PROJECT_OVERLAY_ID);
            if let Some(stale) = toast { toast_load_failure(s, PROJECTS_SURFACE, stale); }
            changed = true;
        }
        if has_projects && let Some(m) = ready_module(s) { changed |= pending::drain_ready(s, m.projects, tx); }
        return changed;
    }
    let want_waker = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .is_some_and(|st| (st.project.pending.is_some() && !drop_modal) || st.project.projects.has_pending());
    if want_waker || direct_open { ensure_waker(s); }
    let step = step_slot(s, tx, drop_modal, direct_open);
    if step.changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    apply_step(s, step, tx) || pruned
}

fn settle_slot(pr: &mut ProjectSwitcherSplit, prev: LoadPhase, changed: bool, dropped: bool, active: bool) -> PollStep {
    if let Some(module) = pr.slot.value().copied() {
        let became_ready = pr.phase != LoadPhase::Initialized;
        if became_ready {
            pr.phase = LoadPhase::Initialized;
            pr.failure_toast_shown = false;
            pr.clear_waker();
        }
        let pending = if active { pr.pending.take() } else { None };
        let dropped_stale = pr.stale.take().is_some();
        return PollStep {
            changed: changed || dropped || pr.phase != prev || pending.is_some() || dropped_stale,
            module: Some(module),
            outcome: Outcome::Ready { became_ready, pending, dropped, dropped_stale },
        };
    }
    if let Some(stale) = slot_failed_stale(&pr.slot) {
        pr.wake_gate.disarm();
        let has_visible_retry = active && !stale && pr.pending.is_some();
        let dropped_explicit = pr.projects.drain_on_failure(stale, has_visible_retry);
        let moved_stale = if active && stale && let Some(p) = pr.pending.take() {
            pr.stale = Some(StaleModal { ctx: p.ctx });
            true
        } else {
            false
        };
        if stale { pr.clear_waker(); }
        let next = LoadPhase::Failed { stale };
        let transitioned = pr.phase != next;
        let has_modal = pr.has_active_modal();
        let surface = if has_modal { SURFACE_NAME } else { PROJECTS_SURFACE };
        let toast = (transitioned && ((active && has_modal) || dropped_explicit) && !pr.failure_toast_shown).then_some(surface);
        if transitioned {
            pr.phase = next;
            pr.failure_toast_shown |= toast.is_some();
        }
        return PollStep {
            changed: changed || dropped || moved_stale || dropped_explicit || pr.phase != prev,
            module: None,
            outcome: Outcome::Failed { stale, dropped, toast },
        };
    }
    let due = if active && pr.is_active() { pr.slot.next_wake_at() } else { None };
    PollStep { changed: changed || dropped || pr.phase != prev, module: None, outcome: Outcome::Pending { dropped, due } }
}

fn step_slot(s: &mut App, tx: &mut Tx, drop_modal: bool, direct_open: bool) -> PollStep {
    let pr = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).project;
    let prev = pr.phase;
    let dropped = drop_modal && pr.take_modal().is_some();
    let keep_loading = pr.pending.is_some() || pr.projects.has_pending() || direct_open;
    if !keep_loading {
        pr.wake_gate.disarm();
        let reset = pr.is_active() && pr.slot.reset(tx);
        if reset { pr.phase = LoadPhase::Idle; } else { pr.restore_unstarted_phase(); }
        return settle_slot(pr, prev, reset, dropped, false);
    }
    let started = match pr.phase {
        LoadPhase::Requested { .. } if pr.slot.is_idle() => {
            pr.phase = LoadPhase::Requested { retry: false };
            pr.slot.load(tx)
        }
        LoadPhase::Requested { retry: true } if pr.slot.is_failed() && !pr.is_stale() => {
            pr.phase = LoadPhase::Requested { retry: false };
            pr.slot.retry(tx)
        }
        LoadPhase::Idle if direct_open && pr.slot.is_idle() => {
            pr.phase = LoadPhase::Requested { retry: false };
            pr.slot.load(tx)
        }
        _ => false,
    };
    let polled = !started && pr.slot.poll(tx);
    settle_slot(pr, prev, started || polled, dropped, true)
}

fn apply_step(s: &mut App, step: PollStep, tx: &mut Tx) -> bool {
    match step.outcome {
        Outcome::Pending { dropped, due } => {
            if dropped { AppOverlays::on_overlay_closed(s, PROJECT_OVERLAY_ID); }
            sync_wake(s, tx, due);
            step.changed
        }
        Outcome::Failed { stale, dropped, toast } => {
            sync_wake(s, tx, None);
            if dropped { AppOverlays::on_overlay_closed(s, PROJECT_OVERLAY_ID); }
            if let Some(surface) = toast { toast_load_failure(s, surface, stale); }
            step.changed
        }
        Outcome::Ready { became_ready, pending, dropped, dropped_stale } => {
            sync_wake(s, tx, None);
            if dropped || dropped_stale { AppOverlays::on_overlay_closed(s, PROJECT_OVERLAY_ID); }
            let Some(module) = step.module else { return step.changed || became_ready };
            let mut replayed = false;
            if let Some(p) = pending {
                AppOverlays::on_overlay_closed(s, PROJECT_OVERLAY_ID);
                let ctx = *p.ctx;
                if ctx.origin.is_valid(s, false) {
                    let seed_switcher = matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Closed);
                    if seed_switcher {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Dispatching {
                            restore_composer: ctx.restore_composer,
                            restore_focus: ctx.restore_focus,
                        };
                    }
                    p.kind.replay(s, module, tx);
                    if seed_switcher && matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Dispatching { .. }) {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Closed;
                    }
                    replayed = true;
                }
            }
            if !replayed { replayed = pending::drain_ready(s, module.projects, tx); } else { pending::schedule_if_eligible(s); }
            step.changed || became_ready || replayed
        }
    }
}

fn failed(p: &Pal, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load {SURFACE_NAME}") };
    let detail = if stale {
        format!("Reload the page to open {SURFACE_NAME} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); }
            })
            .build(k)
            .key("switcher-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_load(s, tx); })
            .build(k)
            .key("switcher-split-retry")
    };
    let close_btn = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .build(k)
        .key("switcher-split-close");
    col().key("switcher-split-failed").w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close_btn))
}

pub(super) fn render(s: &App, cx: &Cx<App>) -> Vec<El> {
    if let Some(m) = ready_module(s) {
        return if direct_open(s, Target::Project) { (m.render)(s, &crate::palette::pal(s.dark(cx)), cx) } else { Vec::new() };
    }
    let split = s.kernel.slots.get(&SWITCHER_SPLIT);
    let Some(ctx) = split.project.active_modal() else { return Vec::new() };
    if !ctx.origin.is_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
    if split.project.slot.value().is_some() { schedule_poll_now(s); }
    let p = &crate::palette::pal(s.dark(cx));
    let title = t!("session.new.project.search");
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = if split.project.phase.is_requested() && split.project.slot.is_failed() {
        modal::skeleton(p, None)
    } else {
        LazyView::new(&split.project.slot).region("project-switcher-split-region", title)
            .placeholder(|| modal::skeleton(p, None))
            .failed(|err| failed(p, err))
            .ready(|_| modal::skeleton(p, None))
            .finish().w_full()
    };
    let card = widgets::dialog_card(p, DialogKind::List).key("project-switcher-split-dialog").child(body)
        .modal_tx(true, |s: &mut App, tx| dismiss(s, tx));
    widgets::sized_modal("project-switcher", p, DialogSize::Large, Fit::Content, win, card)
}
