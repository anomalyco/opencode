//! Split `wasm32` loader state machine and pending modal coordination for
//! `#[rune::split("switcher")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::cell::Cell;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use opencode_feature_projects::REMOTE_PICKER_OVERLAY_ID;
use opencode_feature_projects::remote_picker::OnCancel;
use opencode_feature_switcher::{OVERLAY_ID, PROJECT_OVERLAY_ID, SwitcherMode, SwitcherPhase};
use opencode_i18n::t;
use opencode_kernel::{AppEnv, AppOverlays};
use rune::lazy::LazyView;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker};
use session_view::dialog::DialogSize;
use super::modal::{self, WakeGate};
use super::origin::UiOrigin;
use super::pending::{self, PendingProjects, PendingRemotePicker};
use super::{ProjectAction, SWITCHER, SWITCHER_SPLIT, SwitcherModule, Target, dismiss, open_mode, ready_module};
use crate::surfaces::split::{LoadPhase, slot_failed_stale, toast_load_failure, wake_app};
use crate::widgets::{self, DialogKind, Fit};
use crate::{App, jobs::Apply, keymap::Bind};

#[derive(Default)]
pub(super) struct State {
    pub(super) schedule_poll: Option<Waker>,
    pub(super) wake_gate: Arc<WakeGate>,
    pending_open: Option<PendingOpen>,
    stale_modal: Option<StaleModal>,
    pub(super) projects: PendingProjects,
    explicit_request: bool,
    failure_toast_shown: bool,
    last_home_hash: Option<u64>,
    queued_home_hash: Cell<Option<u64>>,
}

impl State {
    fn active_modal(&self) -> Option<(Target, &ModalOrigin, Option<&str>)> {
        self.pending_open.as_ref().map(|p| (p.kind.target(), &*p.ctx, p.kind.title()))
            .or_else(|| self.stale_modal.as_ref().map(|m| (m.target, &*m.ctx, m.title.as_deref())))
    }
    pub(super) fn pending_target(&self) -> Option<Target> { self.active_modal().map(|(t, _, _)| t) }
    fn take_modal(&mut self) -> Option<TakenModal> {
        let pending = self.pending_open.take().map(|p| TakenModal {
            target: p.kind.target(), ctx: p.ctx, on_cancel: p.kind.take_cancel(),
        });
        let stale = self.stale_modal.take().map(|m| TakenModal {
            target: m.target, ctx: m.ctx, on_cancel: m.on_cancel,
        });
        pending.or(stale)
    }
}

pub(super) enum PendingKind {
    OpenNow(Target),
    Switcher(SwitcherMode),
    ToggleProject,
    Worktrees(String),
    WorktreeDialog { project: String, omit: String },
    GitLocation(bool),
    RemotePicker(Box<PendingRemotePicker>),
}

impl PendingKind {
    const fn target(&self) -> Target {
        match self {
            Self::OpenNow(target) => *target,
            Self::Switcher(_) => Target::Switcher,
            Self::ToggleProject | Self::Worktrees(_) | Self::WorktreeDialog { .. } | Self::GitLocation(_) => Target::Project,
            Self::RemotePicker(_) => Target::RemotePicker,
        }
    }

    const fn switcher_mode(&self) -> Option<SwitcherMode> {
        match self { Self::OpenNow(Target::Switcher) => Some(SwitcherMode::All), Self::Switcher(mode) => Some(*mode), _ => None }
    }

    fn title(&self) -> Option<&str> {
        match self { Self::RemotePicker(req) => req.title(), _ => None }
    }

    fn into_stale(self) -> (Option<String>, Option<OnCancel>) {
        match self { Self::RemotePicker(req) => req.into_stale(), _ => (None, None) }
    }

    fn take_cancel(self) -> Option<OnCancel> {
        match self { Self::RemotePicker(req) => req.take_cancel(), _ => None }
    }
}

struct ModalOrigin { origin: UiOrigin, restore_composer: bool, restore_focus: Option<String> }
struct PendingOpen { kind: PendingKind, ctx: Box<ModalOrigin> }
struct StaleModal { target: Target, ctx: Box<ModalOrigin>, title: Option<String>, on_cancel: Option<OnCancel> }
struct TakenModal { target: Target, ctx: Box<ModalOrigin>, on_cancel: Option<OnCancel> }

enum Outcome {
    Pending { dropped: Option<TakenModal>, loading: bool },
    Failed { stale: bool, dropped: Option<TakenModal>, toast: Option<&'static str> },
    Ready { became_ready: bool, pending: Option<PendingOpen>, dropped_stale: Option<(Target, Option<OnCancel>)> },
}

// Keep `SwitcherModule` outside `Outcome` to avoid `clippy::large_enum_variant`.
struct PollStep {
    changed: bool,
    module: Option<SwitcherModule>,
    outcome: Outcome,
}

const fn overlay_id(target: Target) -> &'static str {
    match target {
        Target::Switcher => OVERLAY_ID,
        Target::Project => PROJECT_OVERLAY_ID,
        Target::RemotePicker => REMOTE_PICKER_OVERLAY_ID,
    }
}

fn meta(target: Target) -> (&'static str, &'static str, &'static str, &'static str, &'static str) {
    match target {
        Target::Switcher => ("switcher", "switcher-split-dialog", "switcher-split-region", t!("command.session.search"), "Search"),
        Target::Project => ("project-switcher", "project-switcher-split-dialog", "project-switcher-split-region", t!("session.new.project.search"), "Project switcher"),
        Target::RemotePicker => ("directory-picker-modal", "remote-picker-split-dialog", "remote-picker-split-region", t!("command.project.open"), "Folder picker"),
    }
}

pub(super) fn setup_waker(s: &mut App, w: Waker) {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = Mutex::new(s.deliverer());
    let schedule: Waker = Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) { return; }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| { clear.store(false, Ordering::Release); poll(app, tx); });
        match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
    });
    let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
    st.waker = Some(w);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

pub(super) fn is_stale(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| {
        st.phase == LoadPhase::Failed { stale: true } || slot_failed_stale(&st.slot) == Some(true)
    })
}

fn pending_target(s: &App) -> Option<Target> {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.pending_target())
}

pub(super) fn schedule_poll_now(s: &App) {
    if let Some(schedule) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
        schedule();
    } else {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { poll(app, tx); }));
    }
}

pub(super) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
    let (changed, settled, need_later) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        if !matches!(st.phase, LoadPhase::Failed { stale: true }) { st.lazy.explicit_request |= explicit; }
        let mut changed = false;
        match st.phase {
            LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
            LoadPhase::Failed { stale: false } if allow_retry => {
                st.lazy.failure_toast_shown = false;
                st.lazy.wake_gate.disarm();
                st.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            _ => {}
        }
        let mut need_later = false;
        if let LoadPhase::Requested { retry } = st.phase {
            match tx.as_deref_mut() {
                Some(tx) if st.slot.is_idle() => changed |= st.slot.load(tx),
                Some(tx) if retry && st.slot.is_failed() => { st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx); }
                Some(_) => {}
                None => need_later = true,
            }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), need_later)
    };
    if changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    if need_later {
        schedule_poll_now(s);
    } else if let Some(tx) = tx {
        if settled { poll(s, tx); } else { modal::sync_wake_timer(s, tx.clock()); if changed { wake_app(s); } }
    }
}

fn hash_query(q: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in q.bytes() { h ^= u64::from(b); h = h.wrapping_mul(0x0100_0000_01b3); }
    h
}

pub(super) fn home_search_loading(s: &App) -> bool {
    let st = s.kernel.slots.get(&SWITCHER_SPLIT);
    !st.phase.is_failed() || (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.lazy.queued_home_hash.get().is_some())
}

pub(super) fn maybe_schedule_home_query(s: &App, q: &str) {
    let st = s.kernel.slots.get(&SWITCHER_SPLIT);
    let trimmed = q.trim();
    if trimmed.is_empty() { return; }
    let h = hash_query(trimmed);
    let can_start = (st.phase == LoadPhase::Idle && st.slot.is_idle())
        || (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.lazy.last_home_hash != Some(h));
    if can_start && st.lazy.queued_home_hash.get() != Some(h) {
        st.lazy.queued_home_hash.set(Some(h));
        s.later(Box::new(move |app, tx| ensure_home_loaded(app, h, tx)));
    }
}

fn ensure_home_loaded(s: &mut App, query_hash: u64, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    let allow_retry = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        if st.lazy.queued_home_hash.get() == Some(query_hash) { st.lazy.queued_home_hash.set(None); }
        match st.phase {
            LoadPhase::Failed { stale: false } if st.lazy.last_home_hash != Some(query_hash) => { st.lazy.last_home_hash = Some(query_hash); true }
            LoadPhase::Idle => { st.lazy.last_home_hash = Some(query_hash); false }
            _ => return,
        }
    };
    request_load(s, allow_retry, false, Some(tx));
}

pub(super) fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() { return; }
    let q_hash = { let q = Tracked::untracked(&s.search).text.trim(); (!q.is_empty()).then(|| hash_query(q)) };
    if let Some(h) = q_hash { ensure_home_loaded(s, h, tx); return; }
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) { st.lazy.last_home_hash = None; }
    request_load(s, false, false, Some(tx));
}

pub(super) fn request_open(s: &mut App, kind: PendingKind, tx: Option<&mut Tx>) {
    let origin = UiOrigin::capture(s, true);
    request_open_with(s, kind, origin, false, tx);
}

pub(super) fn request_remote_picker(s: &mut App, req: PendingRemotePicker, origin: UiOrigin, stay_in_settings: bool, tx: &mut Tx) {
    request_open_with(s, PendingKind::RemotePicker(Box::new(req)), origin, stay_in_settings, Some(tx));
}

fn request_open_with(s: &mut App, kind: PendingKind, origin: UiOrigin, stay_in_settings: bool, mut tx: Option<&mut Tx>) {
    let target = kind.target();
    let return_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned).filter(|k| {
        !matches!(
            k.as_str(),
            "switcher-input" | "project-switcher-input" | "directory-picker-input"
                | "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"
        )
    });
    let (composer_focused, search_focused) = (Tracked::untracked(&s.composer).focused, Tracked::untracked(&s.search).focused);
    let picker_open = (target == Target::Project || (target == Target::RemotePicker && !stay_in_settings))
        && s.composer_ext.pickers.open().is_some();
    let switcher_restore = target == Target::RemotePicker && !stay_in_settings
        && s.kernel.slots.try_untracked(&SWITCHER).is_some_and(|sw| sw.restore_composer());
    let prev_valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.lazy.active_modal()).is_some_and(|(_, c, _)| c.origin.is_valid(s, false));
    let (stale, prev_target, prev_cancel, overlay_focus) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        let stale = st.phase == LoadPhase::Failed { stale: true } || slot_failed_stale(&st.slot) == Some(true);
        let (prev_target, prev_cancel, prev_ctx) = match st.lazy.take_modal() {
            Some(m) => (Some(m.target), m.on_cancel, prev_valid.then_some(*m.ctx)),
            None => (None, None, None),
        };
        let restore_composer = if target == Target::RemotePicker && stay_in_settings {
            false
        } else {
            composer_focused || picker_open || switcher_restore || prev_ctx.as_ref().is_some_and(|c| c.restore_composer)
        };
        let restore_focus = if target == Target::RemotePicker && stay_in_settings {
            return_focus
        } else {
            prev_ctx.and_then(|c| c.restore_focus).or(return_focus)
        };
        let overlay_focus = restore_focus.clone();
        let ctx = Box::new(ModalOrigin { origin, restore_composer, restore_focus });
        if stale {
            let (title, on_cancel) = kind.into_stale();
            st.phase = LoadPhase::Failed { stale: true };
            st.lazy.explicit_request = false;
            st.lazy.wake_gate.disarm();
            st.lazy.stale_modal = Some(StaleModal { target, ctx, title, on_cancel });
        } else {
            st.lazy.pending_open = Some(PendingOpen { kind, ctx });
        }
        (stale, prev_target, prev_cancel, overlay_focus)
    };
    if composer_focused && !(target == Target::RemotePicker && stay_in_settings) { s.composer.focused = false; }
    if search_focused { s.search.focused = false; }
    if target == Target::RemotePicker { s.project_state.home_menu_open = false; }
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    if let Some(prev) = prev_target && prev != target { AppOverlays::on_overlay_closed(s, overlay_id(prev)); }
    if prev_target != Some(target) {
        AppOverlays::on_overlay_opened(s, overlay_id(target), overlay_focus);
        if stale { toast_load_failure(s, meta(target).4, true); }
    }
    pending::run_cancel(s, prev_cancel, tx.as_deref_mut());
    if !stale { request_load(s, true, true, tx); }
}

fn restore_after_cancel(s: &mut App, target: Target, ctx: ModalOrigin, restore: bool, tx: Option<&mut Tx>) {
    if !restore { return; }
    let can_composer = ctx.restore_composer && s.has_composer()
        && (target == Target::Switcher || (!crate::location_missing::replaces_composer(s) && s.fixture_run.stage.is_none()));
    if can_composer { s.composer.focused = true; }
    else if !ctx.restore_composer && let Some(key) = ctx.restore_focus && let Some(tx) = tx { tx.return_focus(key, tx.focus_visible()); }
}

pub(super) fn cancel_pending(s: &mut App, target: Target, restore: bool, mut tx: Option<&mut Tx>) {
    let removed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) else { return };
        if st.lazy.pending_target() != Some(target) { return; }
        if st.phase.is_failed() { let _cleared = st.lazy.projects.clear(); }
        if !st.lazy.projects.has_pending() { st.lazy.explicit_request = false; }
        if st.phase.is_requested() && !st.slot.is_loading() && !st.lazy.projects.has_pending() {
            st.phase = LoadPhase::Idle;
        }
        st.lazy.take_modal()
    };
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    AppOverlays::on_overlay_closed(s, overlay_id(target));
    if let Some(removed) = removed {
        pending::run_cancel(s, removed.on_cancel, tx.as_deref_mut());
        restore_after_cancel(s, removed.target, *removed.ctx, restore, tx);
    }
}

pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx, target: Target) -> bool {
    if matches!(target, Target::Project | Target::RemotePicker) {
        if pending_target(s) != Some(target) { return false; }
        if ev.key == Key::Escape { dismiss(s, tx, target); return true; }
        return modal::consumes_pending_key(ev, tx);
    }
    let mode = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.lazy.pending_open.as_ref()).and_then(|p| p.kind.switcher_mode());
    let toggle = |app: &mut App, tx: &mut Tx, want: SwitcherMode| {
        if mode == Some(want) { dismiss(app, tx, Target::Switcher); } else { open_mode(app, want, tx); }
        true
    };
    let open = mode.is_some() || pending_target(s) == Some(Target::Switcher);
    if ev.key == Key::Escape && open { dismiss(s, tx, Target::Switcher); return true; }
    if Bind::CommandSearch.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::Commands); }
    if Bind::FileOpen.matches_tx(ev, tx) && s.active_session_id().is_some() && !s.settings_open() { return toggle(s, tx, SwitcherMode::All); }
    if mode.is_some() && Bind::QuickOpen.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::QuickOpen); }
    if Bind::Palette.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::All); }
    if Bind::SessionSearch.matches_tx(ev, tx) { return toggle(s, tx, SwitcherMode::Sessions); }
    open && modal::consumes_pending_key(ev, tx)
}

pub(super) fn project_action(s: &mut App, action: ProjectAction<'_>, tx: &mut Tx) {
    let kind = match action {
        ProjectAction::Toggle if pending_target(s) == Some(Target::Project) => { dismiss(s, tx, Target::Project); return; }
        ProjectAction::Toggle => PendingKind::ToggleProject,
        ProjectAction::Worktrees(id) => PendingKind::Worktrees(id.to_owned()),
        ProjectAction::WorktreeDialog { project, omit } => PendingKind::WorktreeDialog { project: project.to_owned(), omit },
        ProjectAction::DrillWorktrees(id) if pending_target(s) == Some(Target::Project) => PendingKind::Worktrees(id.to_owned()),
        ProjectAction::DrillWorktrees(_) => return,
        ProjectAction::GitLocation(true) if s.draft_creates() => { s.open_branch_picker(tx); return; }
        ProjectAction::GitLocation(base) if s.draft_project().is_some_and(|p| opencode_kit::project::project_git(&p.id)) => PendingKind::GitLocation(base),
        ProjectAction::GitLocation(_) => return,
    };
    tx.instant();
    request_open(s, kind, Some(tx));
}

fn replay(s: &mut App, m: SwitcherModule, kind: PendingKind, tx: &mut Tx) {
    match kind {
        PendingKind::OpenNow(target) => (m.open_now)(s, target),
        PendingKind::Switcher(mode) => (m.open_mode)(s, mode, tx),
        PendingKind::ToggleProject => (m.project_action)(s, ProjectAction::Toggle, tx),
        PendingKind::Worktrees(project) => (m.project_action)(s, ProjectAction::Worktrees(&project), tx),
        PendingKind::WorktreeDialog { project, omit } => (m.project_action)(s, ProjectAction::WorktreeDialog { project: &project, omit }, tx),
        PendingKind::GitLocation(base) => (m.project_action)(s, ProjectAction::GitLocation(base), tx),
        PendingKind::RemotePicker(req) => req.replay(s, m.projects, tx),
    }
}

pub(super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
    let active = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| {
        st.slot.is_loading() || st.phase.is_requested() || st.lazy.active_modal().is_some() || st.lazy.projects.has_pending()
    });
    active && poll(s, tx)
}

fn active_modal_invalid(s: &mut App) -> bool {
    let check = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| {
        let (_, ctx, _) = st.lazy.active_modal()?;
        Some((ctx.origin.is_valid(s, false), ctx.origin.cloned_target()))
    });
    match check {
        None | Some((true, None)) => false,
        Some((false, _)) => true,
        Some((true, Some(srv))) => !srv.matches_server(s),
    }
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let drop_modal = active_modal_invalid(s);
    let (needs_step, has_projects) = match s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
        Some(st) => (st.slot.is_loading() || st.phase.is_requested(), st.lazy.projects.has_pending()),
        None => (false, false),
    };
    if !needs_step {
        let mut changed = false;
        if drop_modal && let Some((removed, toast)) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT).and_then(|st| {
            let removed = st.lazy.take_modal()?;
            let stale = matches!(st.phase, LoadPhase::Failed { stale: true });
            let cleared = st.phase.is_failed() && st.lazy.projects.clear();
            let toast = (cleared && !st.lazy.failure_toast_shown).then_some(stale);
            if toast.is_some() { st.lazy.failure_toast_shown = true; }
            if !st.lazy.projects.has_pending() { st.lazy.explicit_request = false; }
            Some((removed, toast))
        }) {
            s.kernel.slots.touch(&SWITCHER_SPLIT);
            AppOverlays::on_overlay_closed(s, overlay_id(removed.target));
            pending::run_cancel(s, removed.on_cancel, Some(tx));
            if let Some(stale) = toast { toast_load_failure(s, "Projects", stale); }
            changed = true;
        }
        if has_projects {
            if let Some(m) = ready_module(s) { changed |= pending::drain_ready(s, m.projects, tx); }
            else { changed |= pending::prune_only(s); }
        }
        return changed;
    }
    let step = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT);
        let mut changed = false;
        if let LoadPhase::Requested { retry } = st.phase {
            if st.slot.is_idle() { changed |= st.slot.load(tx); }
            else if retry && st.slot.is_failed() { st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx); }
        }
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.lazy.explicit_request = false;
                st.lazy.failure_toast_shown = false;
                st.lazy.wake_gate.disarm();
                st.lazy.last_home_hash = None;
                st.lazy.queued_home_hash.set(None);
            }
            let pending = st.lazy.pending_open.take();
            let dropped_stale = st.lazy.stale_modal.take().map(|m| (m.target, m.on_cancel));
            PollStep {
                changed: changed || became_ready || pending.is_some() || dropped_stale.is_some(),
                module: Some(module),
                outcome: Outcome::Ready { became_ready, pending, dropped_stale },
            }
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm();
            let has_visible_retry = !stale && st.lazy.pending_open.is_some() && !drop_modal;
            let dropped_explicit = st.lazy.projects.drain_on_failure(stale, has_visible_retry);
            let surface = if drop_modal { "Projects" } else { st.lazy.pending_target().map_or("Projects", |t| meta(t).4) };
            let (dropped, moved_stale) = if drop_modal {
                if !dropped_explicit { st.lazy.explicit_request = false; }
                (st.lazy.take_modal(), false)
            } else if stale && let Some(p) = st.lazy.pending_open.take() {
                let target = p.kind.target();
                let (title, on_cancel) = p.kind.into_stale();
                st.lazy.stale_modal = Some(StaleModal { target, ctx: p.ctx, title, on_cancel });
                (None, true)
            } else { (None, false) };
            let transitioned = st.phase != LoadPhase::Failed { stale };
            let show_toast = (st.lazy.pending_target().is_some() && !drop_modal) || dropped_explicit;
            let toast = (transitioned && show_toast && st.lazy.explicit_request && !st.lazy.failure_toast_shown).then_some(surface);
            if transitioned {
                st.phase = LoadPhase::Failed { stale };
                st.lazy.failure_toast_shown |= toast.is_some();
                st.lazy.explicit_request = false;
            }
            PollStep {
                changed: changed || dropped.is_some() || moved_stale || transitioned || dropped_explicit,
                module: None,
                outcome: Outcome::Failed { stale, dropped, toast },
            }
        } else {
            let dropped = drop_modal.then(|| {
                if !st.lazy.projects.has_pending() { st.lazy.explicit_request = false; }
                st.lazy.take_modal()
            }).flatten();
            PollStep {
                changed: changed || dropped.is_some(),
                module: None,
                outcome: Outcome::Pending { dropped, loading: st.slot.is_loading() },
            }
        }
    };
    if step.changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    match step.outcome {
        Outcome::Pending { dropped, loading } => {
            if let Some(d) = dropped {
                AppOverlays::on_overlay_closed(s, overlay_id(d.target));
                pending::run_cancel(s, d.on_cancel, Some(tx));
            }
            let pruned = pending::prune_only(s);
            if loading { modal::sync_wake_timer(s, tx.clock()); }
            step.changed || pruned
        }
        Outcome::Failed { stale, dropped, toast } => {
            if let Some(d) = dropped {
                AppOverlays::on_overlay_closed(s, overlay_id(d.target));
                pending::run_cancel(s, d.on_cancel, Some(tx));
            }
            if let Some(surface) = toast { toast_load_failure(s, surface, stale); }
            step.changed
        }
        Outcome::Ready { became_ready, pending, dropped_stale } => {
            let Some(module) = step.module else { return step.changed };
            if became_ready { (module.init_state)(s); s.session_search.invalidate(); }
            if let Some((t, on_cancel)) = dropped_stale {
                AppOverlays::on_overlay_closed(s, overlay_id(t));
                pending::run_cancel(s, on_cancel, Some(tx));
            }
            let mut replayed = false;
            if let Some(p) = pending {
                AppOverlays::on_overlay_closed(s, overlay_id(p.kind.target()));
                let ctx = *p.ctx;
                if ctx.origin.is_valid(s, false) && ctx.origin.matches_target(s) {
                    let keep_settings = matches!(
                        &p.kind,
                        PendingKind::RemotePicker(req) if matches!(**req, PendingRemotePicker::OpenDialog { stay_in_settings: true })
                    );
                    if !keep_settings {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Dispatching {
                            restore_composer: ctx.restore_composer, restore_focus: ctx.restore_focus,
                        };
                    }
                    replay(s, module, p.kind, tx);
                    if matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Dispatching { .. }) {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Closed;
                    }
                    replayed = true;
                } else {
                    pending::run_cancel(s, p.kind.take_cancel(), Some(tx));
                }
            }
            if !replayed {
                replayed = pending::drain_ready(s, module.projects, tx);
            } else {
                pending::schedule_if_eligible(s);
            }
            step.changed || became_ready || replayed
        }
    }
}

pub(super) fn render_pending_modal(s: &App, cx: &Cx<App>, target: Target) -> Vec<El> {
    let split = s.kernel.slots.get(&SWITCHER_SPLIT);
    let Some((_, ctx, custom_title)) = split.lazy.active_modal().filter(|(t, _, _)| *t == target) else { return Vec::new() };
    if !ctx.origin.is_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
    if split.slot.value().is_some() { schedule_poll_now(s); }
    let p = &crate::palette::pal(s.dark(cx));
    let (modal_key, card_key, region_key, default_title, noun) = meta(target);
    let title = custom_title.unwrap_or(default_title);
    let heading = (target == Target::RemotePicker).then_some(title);
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = if split.phase.is_requested() && split.slot.is_failed() {
        modal::skeleton(p, heading)
    } else {
        LazyView::new(&split.slot).region(region_key, title)
            .placeholder(|| modal::skeleton(p, heading))
            .failed(|err| modal::failed(p, target, noun, err))
            .ready(|_| modal::skeleton(p, heading))
            .finish().w_full()
    };
    let card = widgets::dialog_card(p, DialogKind::List).key(card_key).child(body)
        .modal_tx(true, move |s: &mut App, tx| dismiss(s, tx, target));
    widgets::sized_modal(modal_key, p, DialogSize::Large, Fit::Content, win, card)
}
