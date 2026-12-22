//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("remote_picker")]`) for the
//! Remote Server Directory Picker (`opencode_feature_projects::remote_picker`,
//! `open_project_dialog`, and `ProjectsJob::{Remote, Local}`), decoupled from
//! `#[rune::split("switcher")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds call `opencode_feature_projects::remote_picker::*` directly and initialize
//! `SWITCHER_SPLIT` eagerly before Frame 0 with zero deferral. Per-window state lives inside
//! [`SWITCHER_SPLIT`] (`0` new `App` fields, `0` extra `StateSlots` registrations). `forget_server`,
//! sign-out, removal, route, and server-switch cancellations are enforced through `UiOrigin` and
//! `ServerOrigin` checkout-token checks on every `poll_projects` tick and before replay.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `link_section` / `extern "C"` glue under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::Arc;

use opencode_feature_projects::remote_picker::{self, OnCancel, Picker};
use opencode_feature_projects::{
    FolderDialogDone, ProjectsJob, REMOTE_PICKER_OVERLAY_ID, apply_reply, execute_local,
    execute_remote, open_project_dialog, open_project_dialog_in_settings,
};
use opencode_feature_switcher::SwitcherPhase;
use opencode_i18n::t;
use opencode_kernel::{AppEnv, AppOverlays};
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Cx, El, FileDialogOptions, Key, KeyEvent, Tracked, Tx, WakeKey, Waker, col, row, text};
use rune_kit::ButtonVariant;
use session_view::dialog::DialogSize;
use session_view::palette::Pal;

use super::origin::UiOrigin;
use super::pending::{self, PendingRemotePicker};
use super::projects::PickRemoteFn;
use super::{SWITCHER, SWITCHER_SPLIT, Target, direct_open, lazy};
use crate::App;
use crate::palette::kit;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, reload_browser_page, skeleton_bar,
    slot_failed_stale, toast_load_failure, wake_app,
};
use crate::widgets::{self, DialogKind, Fit};

const SURFACE_NAME: &str = "Folder picker";
/// Unique even ASCII `WakeKey` (`b"rmt_pkr0"`, LSB `0`) for `remote_picker` retry/timeout wakes.
const REMOTE_PICKER_WAKE_KEY: WakeKey = WakeKey::new(0x726d_745f_706b_7230);

/// `Copy` vtable of plain function pointers returned across `#[rune::split("remote_picker")]`.
#[derive(Clone, Copy)]
pub(super) struct RemotePickerModule {
    pub(super) pick_remote: PickRemoteFn,
    pub(super) open_project_dialog: fn(&mut App, bool, &mut Tx),
    close: fn(&mut App, &mut Tx),
    key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    render: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(super) spawn_job: fn(&mut App, ProjectsJob),
    pub(super) open_folder_dialog: fn(FileDialogOptions, &mut Tx, FolderDialogDone),
    pub(super) before_open_project_dialog: fn(&mut App) -> bool,
    pub(super) open_settings_project: fn(&mut App, &str, &mut Tx),
}

fn spawn_remote_job_impl(s: &mut App, job: ProjectsJob) {
    match job {
        ProjectsJob::Remote { server, request } => {
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground_async(async move {
                let reply = execute_remote(&server, request).await;
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)));
            });
        }
        ProjectsJob::Local { home, start, request } => {
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground(move || {
                let reply = execute_local(home, start, request);
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)));
            });
        }
        ProjectsJob::ImportSession { .. } => {}
    }
}

fn build_module() -> RemotePickerModule {
    RemotePickerModule {
        pick_remote: |s, server, title, tx, on_pick, on_cancel| {
            remote_picker::pick_settling(s, server, title, tx, on_pick, on_cancel);
        },
        open_project_dialog: |s, stay_in_settings, tx| {
            if stay_in_settings { open_project_dialog_in_settings(s, tx); } else { open_project_dialog(s, tx); }
        },
        close: |s, tx| remote_picker::close(s, tx),
        key: |s, ev, tx| remote_picker::overlay_key(s, ev, tx),
        render: |s, p, cx| remote_picker::view::view(s, p, cx),
        spawn_job: spawn_remote_job_impl,
        open_folder_dialog: crate::projects::open_folder_dialog_impl,
        before_open_project_dialog: crate::projects::before_open_project_dialog_impl,
        open_settings_project: crate::projects::open_settings_project_impl,
    }
}

mod loader {
    use super::{RemotePickerModule, build_module};

    #[rune::split("remote_picker")]
    pub(super) async fn load_remote_picker_module() -> RemotePickerModule { build_module() }
}

struct ModalOrigin { origin: UiOrigin, restore_composer: bool, restore_focus: Option<String> }
struct PendingModal { req: Box<PendingRemotePicker>, ctx: Box<ModalOrigin> }
struct StaleModal { ctx: Box<ModalOrigin>, title: Option<String>, on_cancel: Option<OnCancel> }
struct TakenModal { ctx: Box<ModalOrigin>, on_cancel: Option<OnCancel> }

/// Deferred remote-picker modal cancelled when a sibling `switcher` or `project` modal opens.
pub(super) struct SiblingModal {
    pub(super) restore: Option<(bool, Option<String>)>,
    on_cancel: Option<OnCancel>,
    wake_reset: bool,
}

enum Outcome {
    Pending { dropped: Option<TakenModal>, due: Option<f64> },
    Failed { stale: bool, dropped: Option<TakenModal>, show_toast: bool },
    Ready {
        became_ready: bool,
        pending: Option<PendingModal>,
        dropped: Option<TakenModal>,
        dropped_stale: Option<Option<OnCancel>>,
    },
}

// Keep `RemotePickerModule` outside `Outcome` to avoid `clippy::large_enum_variant`.
struct PollStep { changed: bool, module: Option<RemotePickerModule>, outcome: Outcome }

/// Per-window loader slot, deferred open request, and wake gate stored inside [`SWITCHER_SPLIT`].
pub(super) struct RemotePickerSplit {
    slot: SplitSlot<RemotePickerModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending: Option<PendingModal>,
    stale: Option<StaleModal>,
    failure_toast_shown: bool,
}

impl Default for RemotePickerSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_remote_picker_module).with_wake_key(REMOTE_PICKER_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            pending: None,
            stale: None,
            failure_toast_shown: false,
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for RemotePickerSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl RemotePickerSplit {
    #[inline]
    fn ready_module(&self) -> Option<RemotePickerModule> {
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

    fn active_modal(&self) -> Option<(&ModalOrigin, Option<&str>)> {
        match &self.pending {
            Some(p) => Some((&p.ctx, p.req.title())),
            None => self.stale.as_ref().map(|m| (&*m.ctx, m.title.as_deref())),
        }
    }

    fn take_modal(&mut self) -> Option<TakenModal> {
        match self.pending.take() {
            Some(p) => Some(TakenModal { ctx: p.ctx, on_cancel: p.req.take_cancel() }),
            None => self.stale.take().map(|m| TakenModal { ctx: m.ctx, on_cancel: m.on_cancel }),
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
    s.kernel.slots.try_untracked(&crate::projects::REMOTE_PICKER).is_some_and(Picker::is_open)
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<RemotePickerModule> {
    s.kernel.slots.try_untracked(&SWITCHER_SPLIT)?.remote.ready_module()
}

pub(super) fn setup_waker(s: &mut App, w: Waker) {
    let rm = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).remote;
    if rm.schedule_poll.is_none() && !rm.is_settled_terminal() { rm.slot.set_waker(w); }
}

fn ensure_waker(s: &mut App) {
    let needs = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .is_none_or(|st| st.remote.schedule_poll.is_none() && !st.remote.is_settled_terminal());
    if !needs { return; }
    let schedule = build_poll_waker(s, poll);
    let rm = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).remote;
    if rm.schedule_poll.is_none() && !rm.is_settled_terminal() {
        rm.schedule_poll = Some(Arc::clone(&schedule));
        rm.slot.set_waker(schedule);
    }
}

fn schedule_poll_now(s: &App) {
    let schedule = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.remote.schedule_poll.clone());
    match schedule {
        Some(wake) => wake(),
        None => s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })),
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
        match st.remote.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.remote.wake_gate, schedule, valid, tx.clock()),
            None => st.remote.wake_gate.disarm(),
        }
    }
    match valid {
        Some(d) => tx.wake_at_key(REMOTE_PICKER_WAKE_KEY, d),
        None => tx.cancel_wake(REMOTE_PICKER_WAKE_KEY),
    }
}

fn close_overlay_and_cancel(s: &mut App, on_cancel: Option<OnCancel>, tx: &mut Tx) {
    AppOverlays::on_overlay_closed(s, REMOTE_PICKER_OVERLAY_ID);
    pending::run_cancel(s, on_cancel, Some(tx));
}

fn active_modal_invalid(s: &mut App) -> bool {
    let check = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| {
        let (ctx, _) = st.remote.active_modal()?;
        Some((ctx.origin.is_valid(s, false), ctx.origin.cloned_target()))
    });
    match check {
        None | Some((true, None)) => false,
        Some((false, _)) => true,
        Some((true, Some(srv))) => !srv.matches_server(s),
    }
}

fn reset_active_slot(s: &mut App, tx: &mut Tx) {
    let direct_open = direct_open_untracked(s);
    let (touched, cancel_wake) = match s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) {
        Some(st) if !st.remote.has_active_modal() && !direct_open && !st.remote.is_settled_terminal() => {
            let rm = &mut st.remote;
            rm.wake_gate.disarm();
            let prev = rm.phase;
            let reset = rm.is_active() && rm.slot.reset(tx);
            if reset { rm.phase = LoadPhase::Idle; } else { rm.restore_unstarted_phase(); }
            (reset || rm.phase != prev, true)
        }
        _ => (false, false),
    };
    if touched { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    if cancel_wake { sync_wake(s, tx, None); }
}

pub(super) fn take_pending_for_sibling(s: &mut App) -> Option<SiblingModal> {
    let valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.remote.active_modal()).is_some_and(|(ctx, _)| ctx.origin.is_valid(s, false));
    let (taken, wake_reset) = {
        let st = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT)?;
        let taken = st.remote.take_modal()?;
        st.remote.wake_gate.disarm();
        st.remote.restore_unstarted_phase();
        (taken, st.remote.is_active())
    };
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    AppOverlays::on_overlay_closed(s, REMOTE_PICKER_OVERLAY_ID);
    let restore = valid.then_some((taken.ctx.restore_composer, taken.ctx.restore_focus));
    Some(SiblingModal { restore, on_cancel: taken.on_cancel, wake_reset })
}

pub(super) fn finish_sibling_cancel(s: &mut App, sib: SiblingModal, mut tx: Option<&mut Tx>) {
    if sib.wake_reset {
        match tx.as_deref_mut() {
            Some(t) => reset_active_slot(s, t),
            None => schedule_poll_now(s),
        }
    }
    pending::run_cancel(s, sib.on_cancel, tx);
}

fn request_load(s: &mut App, tx: &mut Tx) {
    ensure_waker(s);
    let (changed, settled, due) = {
        let rm = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).remote;
        let prev = rm.phase;
        let mut changed = false;
        if !rm.is_settled_terminal() {
            match rm.phase {
                LoadPhase::Idle => rm.phase = LoadPhase::Requested { retry: false },
                LoadPhase::Failed { stale: false } => {
                    rm.failure_toast_shown = false;
                    rm.wake_gate.disarm();
                    rm.phase = LoadPhase::Requested { retry: true };
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { stale: true } => {}
            }
            if rm.phase.is_requested() {
                if rm.slot.is_idle() {
                    changed |= rm.slot.load(tx);
                } else if rm.slot.is_failed() {
                    rm.failure_toast_shown = false;
                    rm.phase = LoadPhase::Requested { retry: false };
                    changed |= rm.slot.retry(tx);
                }
            }
        }
        let settled = rm.slot.value().is_some() || rm.slot.is_failed();
        let due = (!settled && rm.is_active()).then(|| rm.slot.next_wake_at()).flatten();
        (changed || rm.phase != prev, settled, due)
    };
    if changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    if settled {
        let _polled = poll(s, tx);
    } else {
        sync_wake(s, tx, due);
        if changed { wake_app(s); }
    }
}

fn retry_load(s: &mut App, tx: &mut Tx) {
    let has_modal = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.remote.has_active_modal());
    if !has_modal || active_modal_invalid(s) {
        cancel_pending(s, false, Some(tx));
        return;
    }
    request_load(s, tx);
}

pub(super) fn request_remote_picker(s: &mut App, req: PendingRemotePicker, origin: UiOrigin, stay_in_settings: bool, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned).filter(|k| {
        !matches!(
            k.as_str(),
            "switcher-input" | "project-switcher-input" | "directory-picker-input"
                | "switcher-split-retry" | "switcher-split-reload" | "switcher-split-close"
                | "remote-picker-split-retry" | "remote-picker-split-reload" | "remote-picker-split-close"
        )
    });
    let (composer_focused, search_focused) = (Tracked::untracked(&s.composer).focused, Tracked::untracked(&s.search).focused);
    let picker_open = !stay_in_settings && s.composer_ext.pickers.open().is_some();
    let switcher_restore = !stay_in_settings && s.kernel.slots.try_untracked(&SWITCHER).is_some_and(|sw| sw.restore_composer());
    let prev_valid = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
        .and_then(|st| st.remote.active_modal()).is_some_and(|(ctx, _)| ctx.origin.is_valid(s, false));
    let sibling_focus = lazy::cancel_pending_for_sibling(s);
    let (stale, was_open, prev_cancel, overlay_focus) = {
        let rm = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).remote;
        let stale = rm.is_stale();
        let (was_open, prev_cancel, prev_ctx) = match rm.take_modal() {
            Some(m) => (true, m.on_cancel, prev_valid.then_some(*m.ctx)),
            None => (false, None, None),
        };
        let (prev_restore_composer, prev_restore_focus) = match prev_ctx {
            Some(c) => (c.restore_composer, c.restore_focus),
            None => match sibling_focus {
                Some((rc, rf)) => (rc, rf),
                None => (false, None),
            },
        };
        let restore_composer = !stay_in_settings && (composer_focused || picker_open || switcher_restore || prev_restore_composer);
        let restore_focus = if stay_in_settings { return_focus } else { prev_restore_focus.or(return_focus) };
        let overlay_focus = restore_focus.clone();
        let ctx = Box::new(ModalOrigin { origin, restore_composer, restore_focus });
        if stale {
            let (title, on_cancel) = req.into_stale();
            rm.phase = LoadPhase::Failed { stale: true };
            rm.clear_waker();
            rm.stale = Some(StaleModal { ctx, title, on_cancel });
        } else {
            rm.pending = Some(PendingModal { req: Box::new(req), ctx });
        }
        (stale, was_open, prev_cancel, overlay_focus)
    };
    if composer_focused && !stay_in_settings { s.composer.focused = false; }
    if search_focused { s.search.focused = false; }
    s.project_state.home_menu_open = false;
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    if !was_open {
        AppOverlays::on_overlay_opened(s, REMOTE_PICKER_OVERLAY_ID, overlay_focus);
        if stale { toast_load_failure(s, SURFACE_NAME, true); }
    }
    pending::run_cancel(s, prev_cancel, Some(tx));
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
    let (removed, need_reset) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) else { return };
        let Some(removed) = st.remote.take_modal() else { return };
        st.remote.wake_gate.disarm();
        st.remote.restore_unstarted_phase();
        (removed, st.remote.is_active())
    };
    s.kernel.slots.touch(&SWITCHER_SPLIT);
    AppOverlays::on_overlay_closed(s, REMOTE_PICKER_OVERLAY_ID);
    if need_reset {
        match tx.as_deref_mut() {
            Some(t) => reset_active_slot(s, t),
            None => schedule_poll_now(s),
        }
    }
    pending::run_cancel(s, removed.on_cancel, tx.as_deref_mut());
    restore_after_cancel(s, *removed.ctx, restore, tx);
}

pub(super) fn is_open(s: &App) -> bool {
    let split = s.kernel.slots.get(&SWITCHER_SPLIT);
    if split.remote.phase == LoadPhase::Initialized { direct_open(s, Target::RemotePicker) } else { split.remote.has_active_modal() }
}

pub(super) fn dismiss(s: &mut App, tx: &mut Tx) {
    tx.instant();
    match ready_module(s) {
        Some(m) => (m.close)(s, tx),
        None => cancel_pending(s, true, Some(tx)),
    }
}

pub(super) fn close(s: &mut App, restore: bool) {
    match ready_module(s) {
        Some(m) => (m.close)(s, &mut Tx::default()),
        None => cancel_pending(s, restore, None),
    }
}

fn consumes_pending_key(ev: &KeyEvent, tx: &Tx) -> bool {
    let on_btn = matches!(tx.focused(), Some("remote-picker-split-retry" | "remote-picker-split-reload" | "remote-picker-split-close"));
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    match &ev.key {
        Key::Enter => !(ev.mods.alt || ev.mods.logo) && !(on_btn && plain && !ev.mods.shift),
        Key::Text(txt) => plain && !(on_btn && txt == " ") && txt.chars().any(|c| !c.is_control()),
        _ => false,
    }
}

pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) { return (m.key)(s, ev, tx); }
    if !s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.remote.has_active_modal()) { return false; }
    if ev.key == Key::Escape { dismiss(s, tx); return true; }
    consumes_pending_key(ev, tx)
}

/// Polls the `remote_picker` split slot, prunes invalidated intents, resets cancelled in-flight
/// loads, updates `REMOTE_PICKER_WAKE_KEY` / deadline timers, and replays the pending request.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = direct_open_untracked(s);
    let drop_modal = active_modal_invalid(s);
    let (needs_step, need_direct_load) = match s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
        Some(st) => {
            let rm = &st.remote;
            let ready = rm.ready_module().is_some();
            (
                rm.is_active() || rm.phase.is_requested() || (rm.slot.value().is_some() && !ready),
                direct_open && !ready && !rm.phase.is_failed(),
            )
        }
        None => (false, direct_open),
    };
    if !needs_step && !need_direct_load {
        if drop_modal
            && let Some(removed) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT).and_then(|st| st.remote.take_modal())
        {
            s.kernel.slots.touch(&SWITCHER_SPLIT);
            close_overlay_and_cancel(s, removed.on_cancel, tx);
            return true;
        }
        return false;
    }
    let has_pending = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).is_some_and(|st| st.remote.pending.is_some());
    if (has_pending && !drop_modal) || direct_open { ensure_waker(s); }
    let step = step_slot(s, tx, drop_modal, direct_open);
    if step.changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    apply_step(s, step, tx)
}

fn settle_slot(rm: &mut RemotePickerSplit, prev: LoadPhase, changed: bool, dropped: Option<TakenModal>, active: bool) -> PollStep {
    if let Some(module) = rm.slot.value().copied() {
        let became_ready = rm.phase != LoadPhase::Initialized;
        if became_ready {
            rm.phase = LoadPhase::Initialized;
            rm.failure_toast_shown = false;
            rm.clear_waker();
        }
        let pending = if active { rm.pending.take() } else { None };
        let dropped_stale = rm.stale.take().map(|m| m.on_cancel);
        return PollStep {
            changed: changed || dropped.is_some() || rm.phase != prev || pending.is_some() || dropped_stale.is_some(),
            module: Some(module),
            outcome: Outcome::Ready { became_ready, pending, dropped, dropped_stale },
        };
    }
    if let Some(stale) = slot_failed_stale(&rm.slot) {
        rm.wake_gate.disarm();
        let moved_stale = if active && stale && let Some(p) = rm.pending.take() {
            let (title, on_cancel) = p.req.into_stale();
            rm.stale = Some(StaleModal { ctx: p.ctx, title, on_cancel });
            true
        } else {
            false
        };
        if stale { rm.clear_waker(); }
        let next = LoadPhase::Failed { stale };
        let transitioned = rm.phase != next;
        let show_toast = active && transitioned && rm.has_active_modal() && !rm.failure_toast_shown;
        if transitioned {
            rm.phase = next;
            rm.failure_toast_shown |= show_toast;
        }
        return PollStep {
            changed: changed || dropped.is_some() || moved_stale || rm.phase != prev,
            module: None,
            outcome: Outcome::Failed { stale, dropped, show_toast },
        };
    }
    let due = if active && rm.is_active() { rm.slot.next_wake_at() } else { None };
    PollStep { changed: changed || dropped.is_some() || rm.phase != prev, module: None, outcome: Outcome::Pending { dropped, due } }
}

fn step_slot(s: &mut App, tx: &mut Tx, drop_modal: bool, direct_open: bool) -> PollStep {
    let rm = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).remote;
    let prev = rm.phase;
    let keep_loading = (rm.pending.is_some() && !drop_modal) || direct_open;
    if !keep_loading {
        let dropped = drop_modal.then(|| rm.take_modal()).flatten();
        rm.wake_gate.disarm();
        let reset = rm.is_active() && rm.slot.reset(tx);
        if reset { rm.phase = LoadPhase::Idle; } else { rm.restore_unstarted_phase(); }
        return settle_slot(rm, prev, reset, dropped, false);
    }
    let started = match rm.phase {
        LoadPhase::Requested { .. } if rm.slot.is_idle() => {
            rm.phase = LoadPhase::Requested { retry: false };
            rm.slot.load(tx)
        }
        LoadPhase::Requested { retry: true } if rm.slot.is_failed() && !rm.is_stale() => {
            rm.phase = LoadPhase::Requested { retry: false };
            rm.slot.retry(tx)
        }
        LoadPhase::Idle if direct_open && rm.slot.is_idle() => {
            rm.phase = LoadPhase::Requested { retry: false };
            rm.slot.load(tx)
        }
        _ => false,
    };
    let polled = !started && rm.slot.poll(tx);
    settle_slot(rm, prev, started || polled, None, true)
}

fn apply_step(s: &mut App, step: PollStep, tx: &mut Tx) -> bool {
    match step.outcome {
        Outcome::Pending { dropped, due } => {
            if let Some(d) = dropped { close_overlay_and_cancel(s, d.on_cancel, tx); }
            sync_wake(s, tx, due);
            step.changed
        }
        Outcome::Failed { stale, dropped, show_toast } => {
            sync_wake(s, tx, None);
            if let Some(d) = dropped { close_overlay_and_cancel(s, d.on_cancel, tx); }
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            step.changed
        }
        Outcome::Ready { became_ready, pending, dropped, dropped_stale } => {
            sync_wake(s, tx, None);
            if let Some(d) = dropped { close_overlay_and_cancel(s, d.on_cancel, tx); }
            if let Some(on_cancel) = dropped_stale { close_overlay_and_cancel(s, on_cancel, tx); }
            let Some(module) = step.module else { return step.changed || became_ready };
            let mut replayed = false;
            if let Some(p) = pending {
                AppOverlays::on_overlay_closed(s, REMOTE_PICKER_OVERLAY_ID);
                let ctx = *p.ctx;
                if ctx.origin.is_valid(s, false) && ctx.origin.matches_target(s) {
                    let seed_switcher = matches!(&*p.req, PendingRemotePicker::OpenDialog { stay_in_settings: false })
                        && matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Closed);
                    if seed_switcher {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Dispatching {
                            restore_composer: ctx.restore_composer,
                            restore_focus: ctx.restore_focus,
                        };
                    }
                    p.req.replay(s, module, tx);
                    if seed_switcher && matches!(s.kernel.slots.untracked(&SWITCHER).phase, SwitcherPhase::Dispatching { .. }) {
                        s.kernel.slots.get_mut(&SWITCHER).phase = SwitcherPhase::Closed;
                    }
                    replayed = true;
                } else {
                    pending::run_cancel(s, p.req.take_cancel(), Some(tx));
                }
            }
            step.changed || became_ready || replayed
        }
    }
}

fn skeleton(p: &Pal, heading: &str) -> El {
    col().key("remote-picker-split-loading").w_full().padding(20.0).gap(12.0)
        .child(text(heading.to_owned()).font(widgets::BODY_MED).color(p.text).truncate().w_full())
        .child(skeleton_bar(p, 220.0, 14.0, 0.85))
        .child(skeleton_bar(p, 280.0, 12.0, 0.6))
        .child(skeleton_bar(p, 240.0, 12.0, 0.5))
        .child(skeleton_bar(p, 260.0, 12.0, 0.45))
        .child(skeleton_bar(p, 190.0, 12.0, 0.4))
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
            .key("remote-picker-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                retry_load(s, tx);
            })
            .build(k)
            .key("remote-picker-split-retry")
    };
    let close_btn = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .build(k)
        .key("remote-picker-split-close");
    col().key("remote-picker-split-failed").w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close_btn))
}

pub(super) fn render(s: &App, cx: &Cx<App>) -> Vec<El> {
    if let Some(m) = ready_module(s) {
        return if direct_open(s, Target::RemotePicker) { (m.render)(s, &crate::palette::pal(s.dark(cx)), cx) } else { Vec::new() };
    }
    let split = s.kernel.slots.get(&SWITCHER_SPLIT);
    let Some((ctx, custom_title)) = split.remote.active_modal() else { return Vec::new() };
    if !ctx.origin.is_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
    if split.remote.slot.value().is_some() { schedule_poll_now(s); }
    let p = &crate::palette::pal(s.dark(cx));
    let title = match custom_title { Some(custom) => custom, None => t!("command.project.open") };
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = if split.remote.phase.is_requested() && split.remote.slot.is_failed() {
        skeleton(p, title)
    } else {
        LazyView::new(&split.remote.slot).region("remote-picker-split-region", title)
            .placeholder(|| skeleton(p, title))
            .failed(|err| failed(p, err))
            .ready(|_| skeleton(p, title))
            .finish().w_full()
    };
    let card = widgets::dialog_card(p, DialogKind::List).key("remote-picker-split-dialog").child(body)
        .modal_tx(true, |s: &mut App, tx| dismiss(s, tx));
    widgets::sized_modal("directory-picker-modal", p, DialogSize::Large, Fit::Content, win, card)
}
