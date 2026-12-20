//! Async loader coordination, `WakeGate` scheduling, and key dismissal for
//! `#[rune::split("session_menu")]` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Pending context-menu opens never mount an invisible dismissal scrim; they cancel via `Escape`,
//! popup/overlay changes, route/navigation/settings changes, or server origin invalidation.
//! Pending delete-confirmation and rename dialogs render visible themed `sized_modal` placeholders
//! via [`super::modal`].

#![deny(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use opencode_feature_session_menu::{Spot, Target};
use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::{Key, KeyEvent, PopupAnchor, Tracked, Tx, Waker};

use super::super::MENUS;
use super::pending::{
    CommandKind, DropFlags, InteractiveKind, MAX_PENDING_BULK_DELETES, MenuMode, ModalKind,
    ModalRequest, PendingBulkDelete, PendingCommand, PendingDeleteTarget, PendingInteractive,
    PendingModal, ServerOrigin, StaleModal, TargetOrigin, UiOrigin, bulk_delete_valid_shallow,
    collect_valid_bulk_targets, command_valid_shallow, interactive_valid_shallow,
    modal_valid_shallow, replay_bulk_deletes, replay_commands, replay_interactive, replay_modal,
    stale_modal_valid, surface_is_clear,
};
use super::wake::{WakeGate, arm_deadline, build_poll_waker};
use super::{SESSION_MENU_SPLIT, SessionMenuModule, SessionMenuSplit, ready_module};
use crate::App;
use crate::surfaces::split::{
    LoadPhase, push_bounded, slot_failed_stale, toast_load_failure, wake_app,
};

const SURFACE_NAME: &str = "session menu";

#[derive(Default)]
pub(super) struct State {
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending_modal: Option<PendingModal>,
    stale_modal: Option<StaleModal>,
    pending_interactive: Option<PendingInteractive>,
    pending_bulk_deletes: VecDeque<PendingBulkDelete>,
    pending_commands: VecDeque<PendingCommand>,
    explicit_request: bool,
    failure_toast_shown: bool,
}

impl State {
    fn has_replayable_pending(&self) -> bool {
        self.pending_modal.is_some()
            || self.pending_interactive.is_some()
            || !self.pending_bulk_deletes.is_empty()
            || !self.pending_commands.is_empty()
    }

    fn has_eligible_pending(&self, surface_clear: bool) -> bool {
        self.pending_modal.is_some()
            || (surface_clear
                && (!self.pending_bulk_deletes.is_empty()
                    || self.pending_interactive.is_some()
                    || !self.pending_commands.is_empty()))
    }

    fn active_modal_kind(&self) -> Option<ModalKind> {
        self.pending_modal.as_ref().map(|m| m.request.kind()).or_else(|| self.stale_modal.as_ref().map(|m| m.kind))
    }

    /// Returns `Some(is_valid)` when `kind` is currently the pending or stale modal, or `None`.
    pub(super) fn check_modal(&self, s: &App, kind: ModalKind, tracked: bool) -> Option<bool> {
        if let Some(m) = self.pending_modal.as_ref().filter(|m| m.request.kind() == kind) {
            Some(modal_valid_shallow(s, m, tracked))
        } else {
            self.stale_modal.as_ref().filter(|m| m.kind == kind).map(|m| stale_modal_valid(s, m, tracked))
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
    Modal(Box<PendingModal>),
    BulkDeletes(VecDeque<PendingBulkDelete>),
    Interactive(Box<PendingInteractive>),
    Commands(VecDeque<PendingCommand>),
}

// Keep `SessionMenuModule` and pending payloads outside `Outcome` to avoid `large_enum_variant`.
struct PollStep {
    changed: bool,
    closed_a: Option<ModalKind>,
    closed_b: Option<ModalKind>,
    outcome: Outcome,
    module: Option<SessionMenuModule>,
    replay: ReplayBatch,
}

fn empty_step(changed: bool, closed_a: Option<ModalKind>, closed_b: Option<ModalKind>, outcome: Outcome) -> PollStep {
    PollStep { changed, closed_a, closed_b, outcome, module: None, replay: ReplayBatch::None }
}

fn close_modal_overlays(s: &mut App, a: Option<ModalKind>, b: Option<ModalKind>) {
    if let Some(kind) = a {
        AppOverlays::on_overlay_closed(s, kind.meta().overlay_id);
    }
    if let Some(kind) = b && b != a {
        AppOverlays::on_overlay_closed(s, kind.meta().overlay_id);
    }
}

fn is_slot_stale(st: &SessionMenuSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}

fn compute_drops(s: &App, st: &SessionMenuSplit) -> DropFlags {
    let mut dead_bulk = 0u16;
    for (idx, bulk) in st.lazy.pending_bulk_deletes.iter().enumerate() {
        if idx < MAX_PENDING_BULK_DELETES && !bulk_delete_valid_shallow(s, bulk) {
            dead_bulk |= 1u16 << idx;
        }
    }
    let mut dead_cmds = 0u32;
    for (idx, cmd) in st.lazy.pending_commands.iter().enumerate() {
        if idx < 32 && !command_valid_shallow(s, cmd) {
            dead_cmds |= 1u32 << idx;
        }
    }
    DropFlags {
        modal: st.lazy.pending_modal.as_ref().is_some_and(|m| !modal_valid_shallow(s, m, false)),
        stale_modal: st.lazy.stale_modal.as_ref().is_some_and(|m| !stale_modal_valid(s, m, false)),
        interactive: st.lazy.pending_interactive.as_ref().is_some_and(|i| !interactive_valid_shallow(s, i)),
        dead_bulk,
        dead_cmds,
    }
}

fn restore_phase_if_idle(st: &mut SessionMenuSplit) {
    if st.lazy.has_replayable_pending() {
        return;
    }
    st.lazy.explicit_request = false;
    if st.phase.is_requested() && !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = slot_failed_stale(&st.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
    }
}

fn drop_invalid(st: &mut SessionMenuSplit, flags: DropFlags) -> (bool, Option<ModalKind>, Option<ModalKind>) {
    let mut changed = false;
    let closed_a = if flags.modal {
        st.lazy.pending_modal.take().map(|m| { changed = true; m.request.kind() })
    } else {
        None
    };
    let closed_b = if flags.stale_modal {
        st.lazy.stale_modal.take().map(|m| { changed = true; m.kind })
    } else {
        None
    };
    if flags.interactive && st.lazy.pending_interactive.take().is_some() { changed = true; }
    if flags.dead_bulk != 0 {
        let mut idx = 0usize;
        let before = st.lazy.pending_bulk_deletes.len();
        st.lazy.pending_bulk_deletes.retain(|_| {
            let keep = idx >= MAX_PENDING_BULK_DELETES || (flags.dead_bulk & (1u16 << idx)) == 0;
            idx += 1;
            keep
        });
        changed |= st.lazy.pending_bulk_deletes.len() != before;
    }
    if flags.dead_cmds != 0 {
        let mut idx = 0usize;
        let before = st.lazy.pending_commands.len();
        st.lazy.pending_commands.retain(|_| {
            let keep = idx >= 32 || (flags.dead_cmds & (1u32 << idx)) == 0;
            idx += 1;
            keep
        });
        changed |= st.lazy.pending_commands.len() != before;
    }
    if changed { restore_phase_if_idle(st); }
    (changed, closed_a, closed_b)
}

fn clear_transient_pending(st: &mut SessionMenuSplit) -> bool {
    let had_interactive = st.lazy.pending_interactive.take().is_some();
    let had_cmds = !st.lazy.pending_commands.is_empty();
    st.lazy.pending_commands.clear();
    had_interactive || had_cmds
}

fn clear_all_non_modal_pending(st: &mut SessionMenuSplit) -> bool {
    let had_bulk = !st.lazy.pending_bulk_deletes.is_empty();
    st.lazy.pending_bulk_deletes.clear();
    clear_transient_pending(st) || had_bulk
}

fn mark_stale(st: &mut SessionMenuSplit) -> (bool, Option<ModalKind>) {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false;
    st.lazy.wake_gate.disarm();
    let cleared = clear_all_non_modal_pending(st);
    let (moved_modal, closed) = if let Some(pm) = st.lazy.pending_modal.take() {
        let kind = pm.request.kind();
        let prev = st.lazy.stale_modal.replace(StaleModal { ui: pm.ui, kind }).map(|m| m.kind).filter(|k| *k != kind);
        (true, prev)
    } else {
        (false, None)
    };
    (!was_stale || cleared || moved_modal, closed)
}

fn drive_requested(st: &mut SessionMenuSplit, tx: &mut Tx) -> bool {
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

pub(super) fn ready_tracked(s: &App) -> Option<SessionMenuModule> {
    let st = s.kernel.slots.get(&SESSION_MENU_SPLIT);
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

pub(super) fn setup_waker(s: &mut App) {
    let schedule = build_poll_waker(s, poll);
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

pub(super) fn schedule_if_eligible(s: &App) {
    let surface_clear = surface_is_clear(s);
    let eligible = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).is_some_and(|st| {
        st.phase == LoadPhase::Initialized && st.lazy.has_eligible_pending(surface_clear)
    });
    if eligible { schedule_poll_now(s); }
}

pub(super) fn schedule_poll_now(s: &App) {
    if let Some(schedule) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
        schedule();
    } else {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
    }
}

fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT) else { return };
    let Some(schedule) = st.lazy.schedule_poll.as_ref() else {
        st.lazy.wake_gate.disarm();
        return;
    };
    arm_deadline(&st.lazy.wake_gate, schedule, st.slot.next_wake_at(), now);
}

fn request_load(s: &mut App, mut tx: Option<&mut Tx>) {
    let needs_waker = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).is_none_or(|st| st.lazy.schedule_poll.is_none());
    if needs_waker && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        setup_waker(s);
    }
    let (changed, settled, became_stale, closed_modal) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        let (mut changed, mut became_stale, mut closed_modal) = (false, false, None);
        if is_slot_stale(st) {
            let (stale_changed, closed) = mark_stale(st);
            became_stale = stale_changed;
            changed |= stale_changed;
            closed_modal = closed;
        } else {
            st.lazy.explicit_request = true;
            match st.phase {
                LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                LoadPhase::Failed { stale: false } => {
                    st.lazy.failure_toast_shown = false;
                    st.lazy.wake_gate.disarm();
                    st.phase = LoadPhase::Requested { retry: true };
                    changed = true;
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { stale: true } => {}
            }
            if let Some(tx_ref) = tx.as_mut() { changed |= drive_requested(st, tx_ref); }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale, closed_modal)
    };
    close_modal_overlays(s, closed_modal, None);
    if changed { s.kernel.slots.touch(&SESSION_MENU_SPLIT); }
    if became_stale { toast_load_failure(s, SURFACE_NAME, true); return; }
    if let Some(tx_ref) = tx {
        if settled { let _polled = poll(s, tx_ref); }
        else {
            sync_wake_timer(s, tx_ref.clock());
            if changed { wake_app(s); }
        }
    } else {
        schedule_poll_now(s);
        if changed { wake_app(s); }
    }
}

fn install_modal(s: &mut App, ui: Box<UiOrigin>, request: ModalRequest, tx: Option<&mut Tx>) {
    if Tracked::untracked(&s.popup).is_open() { return; }
    let kind = request.kind();
    let (is_stale, prev_modal, already_pushed) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        let stale = is_slot_stale(st);
        let prev = st.lazy.active_modal_kind();
        let already = prev == Some(kind);
        st.lazy.pending_modal = None;
        st.lazy.stale_modal = None;
        let _cleared = clear_transient_pending(st);
        if stale {
            st.lazy.stale_modal = Some(StaleModal { ui, kind });
            let (_, _) = mark_stale(st);
        } else {
            st.lazy.pending_modal = Some(PendingModal { ui, request });
        }
        (stale, prev.filter(|k| *k != kind), already)
    };
    close_modal_overlays(s, prev_modal, None);
    if !already_pushed { AppOverlays::on_overlay_opened(s, kind.meta().overlay_id, None); }
    s.kernel.slots.touch(&SESSION_MENU_SPLIT);
    if is_stale { toast_load_failure(s, kind.meta().noun, true); } else { request_load(s, tx); }
}

pub(super) fn request_delete_modal(s: &mut App, server: &ServerKey, id: &str, tx: Option<&mut Tx>) {
    let Some(server_origin) = ServerOrigin::capture_for(s, server) else { return };
    if !server_origin.is_live_and_signed_in() { return; }
    let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, id) else { return };
    let ui = UiOrigin::capture(s);
    install_modal(s, ui, ModalRequest::Delete { server_origin, target_origin, session: id.to_owned() }, tx);
}

pub(super) fn request_rename_dialog(s: &mut App, target: Target, tx: Option<&mut Tx>) {
    let Some(server_origin) = ServerOrigin::capture_for(s, &target.server) else { return };
    if !server_origin.is_live_and_signed_in() { return; }
    let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, &target.id) else { return };
    let ui = UiOrigin::capture(s);
    install_modal(s, ui, ModalRequest::Rename { server_origin, target_origin, target }, tx);
}

fn install_interactive(
    s: &mut App,
    server_origin: ServerOrigin,
    target_origin: TargetOrigin,
    kind: InteractiveKind,
    tx: Option<&mut Tx>,
) {
    if Tracked::untracked(&s.popup).is_open() || s.kernel.overlays.top().is_some() { return; }
    let ui = UiOrigin::capture(s);
    let (is_stale, closed_modal) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        if is_slot_stale(st) {
            let (_, closed) = mark_stale(st);
            (true, closed)
        } else {
            st.lazy.pending_interactive = Some(PendingInteractive { ui, server_origin, target_origin, kind });
            (false, None)
        }
    };
    close_modal_overlays(s, closed_modal, None);
    s.kernel.slots.touch(&SESSION_MENU_SPLIT);
    if is_stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, tx); }
}

fn capture_target_origin(s: &mut App, target: &Target, allow_draft_fallback: bool) -> Option<ServerOrigin> {
    if allow_draft_fallback && target.spot == Spot::Tab {
        let draft_server = Tracked::untracked(&s.tabs)
            .iter()
            .find(|t| t.id == target.id && t.is_draft())
            .map(|t| t.server.clone());
        if let Some(draft_server) = draft_server {
            if let Some(origin) = ServerOrigin::capture_for(s, &draft_server) {
                return origin.is_live_and_signed_in().then_some(origin);
            }
            if crate::servers::runtime::signed_out(&draft_server) || s.checkout.resolve_server(&draft_server).is_some() {
                return None;
            }
            let active = ServerOrigin::capture_active(s);
            return active.is_live_and_signed_in().then_some(active);
        }
    }
    ServerOrigin::capture_for(s, &target.server).filter(ServerOrigin::is_live_and_signed_in)
}

pub(super) fn request_menu(s: &mut App, target: Target, anchor: PopupAnchor, mode: MenuMode, tx: &mut Tx) {
    let Some(server_origin) = capture_target_origin(s, &target, true) else { return };
    let Some(target_origin) = TargetOrigin::capture_menu_target(s, &target) else { return };
    install_interactive(s, server_origin, target_origin, InteractiveKind::OpenMenu { target, anchor, mode }, Some(tx));
}

pub(super) fn request_begin_rename(s: &mut App, target: Target, tx: Option<&mut Tx>) {
    let Some(server_origin) = capture_target_origin(s, &target, false) else { return };
    let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, &target.id) else { return };
    install_interactive(s, server_origin, target_origin, InteractiveKind::BeginRename { target }, tx);
}

pub(super) fn request_run(s: &mut App, target: Target, id: &str, tx: &mut Tx) {
    let Some(server_origin) = capture_target_origin(s, &target, true) else { return };
    let Some(target_origin) = TargetOrigin::capture_menu_target(s, &target) else { return };
    install_interactive(s, server_origin, target_origin, InteractiveKind::Run { target, id: id.to_owned() }, Some(tx));
}

pub(super) fn cancel_pending_begin_rename(s: &mut App) {
    let cleared = s.kernel.slots.try_get_mut_untracked(&SESSION_MENU_SPLIT).is_some_and(|st| {
        if !matches!(st.lazy.pending_interactive.as_ref().map(|i| &i.kind), Some(InteractiveKind::BeginRename { .. })) {
            return false;
        }
        st.lazy.pending_interactive = None;
        restore_phase_if_idle(st);
        true
    });
    if cleared { s.kernel.slots.touch(&SESSION_MENU_SPLIT); }
}

fn enqueue_command(
    s: &mut App,
    server_origin: ServerOrigin,
    target_origin: TargetOrigin,
    kind: CommandKind,
    tx: Option<&mut Tx>,
) {
    if !server_origin.is_live_and_signed_in()
        || Tracked::untracked(&s.popup).is_open()
        || s.kernel.overlays.top().is_some()
    {
        return;
    }
    let ui = UiOrigin::capture(s);
    let (is_stale, closed_modal) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        if is_slot_stale(st) {
            let (_, closed) = mark_stale(st);
            (true, closed)
        } else {
            let dup = st.lazy.pending_commands.iter().any(|c| match (&c.kind, &kind) {
                (CommandKind::Export { session: a }, CommandKind::Export { session: b })
                | (CommandKind::RegenerateTitle { session: a }, CommandKind::RegenerateTitle { session: b }) => {
                    a == b && c.server_origin.requested == server_origin.requested
                }
                _ => false,
            });
            if !dup {
                drop(push_bounded(
                    &mut st.lazy.pending_commands,
                    PendingCommand { ui, server_origin, target_origin, kind },
                ));
            }
            (false, None)
        }
    };
    close_modal_overlays(s, closed_modal, None);
    s.kernel.slots.touch(&SESSION_MENU_SPLIT);
    if is_stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, tx); }
}

pub(super) fn request_export(s: &mut App, server: &ServerKey, id: &str, tx: Option<&mut Tx>) {
    let Some(server_origin) = ServerOrigin::capture_for(s, server) else { return };
    let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, id) else { return };
    enqueue_command(s, server_origin, target_origin, CommandKind::Export { session: id.to_owned() }, tx);
}

pub(super) fn request_regenerate_title(s: &mut App, server: &ServerKey, id: &str, tx: Option<&mut Tx>) {
    let Some(server_origin) = ServerOrigin::capture_for(s, server) else { return };
    let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, id) else { return };
    enqueue_command(s, server_origin, target_origin, CommandKind::RegenerateTitle { session: id.to_owned() }, tx);
}

pub(super) fn request_set_title(s: &mut App, id: &str, words: &str, tx: Option<&mut Tx>) {
    let server_origin = ServerOrigin::capture_active(s);
    if !server_origin.is_live_and_signed_in() { return; }
    let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, id) else { return };
    enqueue_command(s, server_origin, target_origin, CommandKind::SetTitle { session: id.to_owned(), words: words.to_owned() }, tx);
}

pub(super) fn request_bulk_delete(s: &mut App, targets: Vec<(ServerKey, String)>, tx: &mut Tx) {
    if targets.is_empty() || Tracked::untracked(&s.popup).is_open() || s.kernel.overlays.top().is_some() {
        return;
    }
    let mut guarded: Vec<PendingDeleteTarget> = Vec::with_capacity(targets.len());
    for (server, session) in targets {
        let Some(server_origin) = ServerOrigin::capture_for(s, &server).filter(ServerOrigin::is_live_and_signed_in) else {
            continue;
        };
        let Some(target_origin) = TargetOrigin::capture_session(s, &server_origin.requested, &session) else {
            continue;
        };
        if !guarded.iter().any(|g| g.session == session && g.server_origin.requested == server_origin.requested) {
            guarded.push(PendingDeleteTarget { server_origin, target_origin, session });
        }
    }
    if guarded.is_empty() { return; }
    let ui = UiOrigin::capture(s);
    let (is_stale, closed_modal) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        if is_slot_stale(st) {
            let (_, closed) = mark_stale(st);
            (true, closed)
        } else {
            if st.lazy.pending_bulk_deletes.len() >= MAX_PENDING_BULK_DELETES {
                let _evicted = st.lazy.pending_bulk_deletes.pop_front();
            }
            st.lazy.pending_bulk_deletes.push_back(PendingBulkDelete { ui, targets: guarded });
            (false, None)
        }
    };
    close_modal_overlays(s, closed_modal, None);
    s.kernel.slots.touch(&SESSION_MENU_SPLIT);
    if is_stale { toast_load_failure(s, "session delete", true); } else { request_load(s, Some(tx)); }
}

pub(super) fn drain_pending_bulk_into(
    s: &mut App,
    m: SessionMenuModule,
    targets: Vec<(ServerKey, String)>,
    tx: &mut Tx,
) {
    let has_queued = s
        .kernel
        .slots
        .try_untracked(&SESSION_MENU_SPLIT)
        .is_some_and(|st| !st.lazy.pending_bulk_deletes.is_empty());
    if !has_queued || !surface_is_clear(s) {
        if !targets.is_empty() { (m.delete_sessions_bulk)(s, targets, tx); }
        return;
    }
    let batches = s
        .kernel
        .slots
        .try_get_mut_untracked(&SESSION_MENU_SPLIT)
        .map_or_else(VecDeque::new, |st| std::mem::take(&mut st.lazy.pending_bulk_deletes));
    if !batches.is_empty() { s.kernel.slots.touch(&SESSION_MENU_SPLIT); }
    let mut merged = collect_valid_bulk_targets(s, batches);
    for entry in targets {
        if !merged.contains(&entry) { merged.push(entry); }
    }
    if !merged.is_empty() { (m.delete_sessions_bulk)(s, merged, tx); }
}

pub(super) fn dismiss_modal(s: &mut App, kind: ModalKind, tx: &mut Tx) {
    let cleared = s.kernel.slots.try_get_mut_untracked(&SESSION_MENU_SPLIT).is_some_and(|st| {
        let mut changed = false;
        if st.lazy.pending_modal.as_ref().is_some_and(|m| m.request.kind() == kind) {
            st.lazy.pending_modal = None;
            changed = true;
        }
        if st.lazy.stale_modal.as_ref().is_some_and(|m| m.kind == kind) {
            st.lazy.stale_modal = None;
            changed = true;
        }
        if changed { restore_phase_if_idle(st); }
        changed
    });
    if cleared {
        tx.instant();
        s.kernel.slots.touch(&SESSION_MENU_SPLIT);
        AppOverlays::on_overlay_closed(s, kind.meta().overlay_id);
        schedule_if_eligible(s);
    }
}

pub(super) fn retry_modal(s: &mut App, kind: ModalKind, tx: &mut Tx) {
    let valid = s
        .kernel
        .slots
        .try_untracked(&SESSION_MENU_SPLIT)
        .and_then(|st| st.lazy.pending_modal.as_ref())
        .is_some_and(|m| m.request.kind() == kind && modal_valid_shallow(s, m, false));
    if valid { request_load(s, Some(tx)); } else { dismiss_modal(s, kind, tx); }
}

pub(super) fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ready_module(s).is_some() { return false; }
    let modal_info = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).and_then(|st| {
        let kind = st.lazy.active_modal_kind()?;
        st.lazy.check_modal(s, kind, false).map(|valid| (kind, valid))
    });
    if let Some((kind, valid)) = modal_info {
        if ev.key == Key::Escape {
            dismiss_modal(s, kind, tx);
            return valid;
        }
        return false;
    }
    if ev.key == Key::Escape {
        if !surface_is_clear(s) { return false; }
        let (any_transient, any_valid) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).map_or((false, false), |st| {
            let transient = st.lazy.pending_interactive.is_some() || !st.lazy.pending_commands.is_empty();
            let valid = st.lazy.pending_interactive.as_ref().is_some_and(|i| interactive_valid_shallow(s, i));
            (transient, valid)
        });
        if !any_transient { return false; }
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_MENU_SPLIT) {
            let _cleared = clear_transient_pending(st);
            restore_phase_if_idle(st);
        }
        s.kernel.slots.touch(&SESSION_MENU_SPLIT);
        if any_valid { tx.instant(); }
        return any_valid;
    }
    let pane_owns = s.kernel.slots.get(&crate::panels::SIDE).focus.is_focused()
        && opencode_ui::keymap::BROWSER_RELOAD_PAGE.matches_tx(ev, tx);
    if !crate::keymap::Bind::Rename.matches_tx(ev, tx) || pane_owns || s.fixture_run.stage.is_some() {
        return false;
    }
    let Some(id) = s.active_session_id().map(str::to_owned) else { return false };
    if super::super::session_lookup(s, &id).is_none_or(|i| i.parent.is_some()) { return false; }
    tx.instant();
    let server = crate::servers::runtime::active(s).clone();
    let target = Target::on(&server, &id, Spot::Header);
    if s.narrow() { request_rename_dialog(s, target, Some(tx)); } else { request_begin_rename(s, target, Some(tx)); }
    true
}

fn step_slot(s: &mut App, drops: DropFlags, surface_clear: bool, tx: &mut Tx) -> PollStep {
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
    let (mut changed, closed_a, closed_b) = drop_invalid(st, drops);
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
            st.lazy.wake_gate.disarm();
        }
        let stale_closed = st.lazy.stale_modal.take().map(|m| m.kind);
        // Take only the single highest-priority eligible category; lower-priority queues remain in
        // `st.lazy` and drain on a follow-up poll so valid actions are not silently dropped.
        let replay = if let Some(pm) = st.lazy.pending_modal.take() {
            ReplayBatch::Modal(Box::new(pm))
        } else if surface_clear && !st.lazy.pending_bulk_deletes.is_empty() {
            ReplayBatch::BulkDeletes(std::mem::take(&mut st.lazy.pending_bulk_deletes))
        } else if surface_clear && let Some(item) = st.lazy.pending_interactive.take() {
            ReplayBatch::Interactive(Box::new(item))
        } else if surface_clear && !st.lazy.pending_commands.is_empty() {
            ReplayBatch::Commands(std::mem::take(&mut st.lazy.pending_commands))
        } else {
            ReplayBatch::None
        };
        let had_any = !matches!(replay, ReplayBatch::None) || stale_closed.is_some();
        return PollStep {
            changed: changed || became_ready || had_any,
            closed_a: closed_a.or(stale_closed),
            closed_b: if closed_a.is_some() { closed_b.or(stale_closed) } else { closed_b },
            outcome: Outcome::Ready { became_ready },
            module: Some(module),
            replay,
        };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.lazy.wake_gate.disarm();
        let had_intent = st.lazy.has_replayable_pending();
        let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_intent && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
        // Drop pending non-modal actions on load failure (including bulk deletes, which have no
        // inline retry card and must not fire later on an unrelated action); user sees the toast.
        let cleared = clear_all_non_modal_pending(st);
        let (moved_stale, extra_closed) = if stale {
            mark_stale(st)
        } else {
            st.phase = LoadPhase::Failed { stale: false };
            (false, None)
        };
        st.lazy.explicit_request = false;
        if transitioned { st.lazy.failure_toast_shown |= show_toast; }
        return empty_step(
            changed || cleared || moved_stale || transitioned,
            closed_a.or(extra_closed),
            if closed_a.is_some() { closed_b.or(extra_closed) } else { closed_b },
            Outcome::Failed { stale, show_toast },
        );
    }
    let loading = st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
    empty_step(changed, closed_a, closed_b, Outcome::Pending { loading })
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let surface_clear = surface_is_clear(s);
    let Some((needs_step, drops)) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).map(|st| {
        let has_eligible = st.phase == LoadPhase::Initialized && st.lazy.has_eligible_pending(surface_clear);
        let needs_step = st.phase.is_requested()
            || st.slot.is_loading()
            || st.slot.is_waiting_retry()
            || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
            || has_eligible;
        (needs_step, compute_drops(s, st))
    }) else { return false };
    if !needs_step {
        if !drops.any() { return false; }
        let (changed, closed_a, closed_b) = s.kernel.slots.try_get_mut_untracked(&SESSION_MENU_SPLIT)
            .map_or((false, None, None), |st| drop_invalid(st, drops));
        close_modal_overlays(s, closed_a, closed_b);
        if changed { s.kernel.slots.touch(&SESSION_MENU_SPLIT); }
        schedule_if_eligible(s);
        return changed;
    }
    let step = step_slot(s, drops, surface_clear, tx);
    close_modal_overlays(s, step.closed_a, step.closed_b);
    if step.changed { s.kernel.slots.touch(&SESSION_MENU_SPLIT); }
    match step.outcome {
        Outcome::Pending { loading } => {
            if loading { sync_wake_timer(s, tx.clock()); }
            step.changed
        }
        Outcome::Failed { stale, show_toast } => {
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            let Some(module) = step.module else { return step.changed };
            let replayed = match step.replay {
                ReplayBatch::None => false,
                ReplayBatch::Modal(pm) => replay_modal(s, module, *pm),
                ReplayBatch::BulkDeletes(batches) => replay_bulk_deletes(s, module, batches, tx),
                ReplayBatch::Interactive(item) => replay_interactive(s, module, *item, tx),
                ReplayBatch::Commands(commands) => replay_commands(s, module, commands),
            };
            schedule_if_eligible(s);
            step.changed || became_ready || replayed
        }
    }
}

pub(super) fn modal_is_open(s: &App, kind: ModalKind) -> bool {
    let st = s.kernel.slots.get(&SESSION_MENU_SPLIT);
    if st.phase == LoadPhase::Initialized {
        let menus = s.kernel.slots.get(&MENUS);
        return match kind {
            ModalKind::Delete => menus.asked().is_some(),
            ModalKind::Rename => menus.rename_dialog_open(),
        };
    }
    let Some(valid) = st.lazy.check_modal(s, kind, true) else { return false };
    if !valid || st.slot.value().is_some() { schedule_poll_now(s); }
    valid
}
