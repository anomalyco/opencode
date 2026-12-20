//! Async loader coordination, `WakeGate` scheduling, key dismissal, and `LazyView` modal
//! fallbacks for `#[rune::split("session_menu")]` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Pending context-menu opens never mount an invisible dismissal scrim; they cancel via `Escape`,
//! popup/overlay changes, route/navigation/settings changes, or server origin invalidation.
//! Pending delete-confirmation and rename dialogs render visible themed `sized_modal` placeholders.

#![deny(unsafe_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_feature_session_menu::{Spot, Target};
use opencode_i18n::t;
use opencode_kernel::{AppEnv, AppOverlays};
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyView};
use rune::split::SplitError;
use rune::{Cx, El, Key, KeyEvent, PopupAnchor, Tracked, Tx, Waker, col, el, row, text};
use rune_kit::ButtonVariant;

use super::super::MENUS;
use super::pending::{
    CommandKind, DropFlags, InteractiveKind, MenuMode, ModalKind, ModalMeta, ModalRequest,
    PendingBulkDelete, PendingCommand, PendingDeleteTarget, PendingInteractive, PendingModal,
    ServerOrigin, StaleModal, UiOrigin, bulk_delete_valid_shallow, interactive_valid_shallow,
    replay_bulk_delete, replay_commands, replay_interactive, replay_modal,
};
use super::{SESSION_MENU_SPLIT, SessionMenuModule, SessionMenuSplit, ready_module};
use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::servers::runtime::same_peer_key;
use crate::surfaces::split::{
    LoadPhase, push_bounded, reload_browser_page, skeleton_bar, slot_failed_stale,
    toast_load_failure, wake_app,
};
use crate::widgets::{self, DialogKind, DialogSize, Fit};

const SURFACE_NAME: &str = "session menu";

#[derive(Default)]
struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

impl WakeGate {
    fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same && (self.armed_gen.load(Ordering::Acquire) != 0 || (self.failed.load(Ordering::Acquire) && !now_past_due)) {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    fn take_fired(&self, id: u64) -> bool {
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

#[derive(Default)]
pub(super) struct State {
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending_modal: Option<PendingModal>,
    stale_modal: Option<StaleModal>,
    pending_interactive: Option<PendingInteractive>,
    pending_bulk_delete: Option<PendingBulkDelete>,
    pending_commands: VecDeque<PendingCommand>,
    explicit_request: bool,
    failure_toast_shown: bool,
}

impl State {
    fn has_replayable_pending(&self) -> bool {
        self.pending_modal.is_some()
            || self.pending_interactive.is_some()
            || self.pending_bulk_delete.is_some()
            || !self.pending_commands.is_empty()
    }

    fn active_modal_kind(&self) -> Option<ModalKind> {
        self.pending_modal.as_ref().map(|m| m.request.kind()).or_else(|| self.stale_modal.as_ref().map(|m| m.kind))
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool },
}

// Keep `SessionMenuModule` and pending payloads outside `Outcome` to avoid `large_enum_variant`.
struct PollStep {
    changed: bool,
    closed_a: Option<ModalKind>,
    closed_b: Option<ModalKind>,
    outcome: Outcome,
    module: Option<SessionMenuModule>,
    pending_modal: Option<PendingModal>,
    pending_interactive: Option<PendingInteractive>,
    pending_bulk_delete: Option<PendingBulkDelete>,
    pending_commands: VecDeque<PendingCommand>,
}

fn empty_step(changed: bool, closed_a: Option<ModalKind>, closed_b: Option<ModalKind>, outcome: Outcome) -> PollStep {
    PollStep {
        changed,
        closed_a,
        closed_b,
        outcome,
        module: None,
        pending_modal: None,
        pending_interactive: None,
        pending_bulk_delete: None,
        pending_commands: VecDeque::new(),
    }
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
    DropFlags {
        modal: st.lazy.pending_modal.as_ref().is_some_and(|m| !m.ui.matches(s, false) || !m.request.server_alive()),
        stale_modal: st.lazy.stale_modal.as_ref().is_some_and(|m| !m.ui.matches(s, false)),
        interactive: st.lazy.pending_interactive.as_ref().is_some_and(|i| !interactive_valid_shallow(s, i)),
        bulk_delete: st.lazy.pending_bulk_delete.as_ref().is_some_and(|b| !bulk_delete_valid_shallow(s, b)),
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
    if flags.bulk_delete && st.lazy.pending_bulk_delete.take().is_some() { changed = true; }
    let before_cmds = st.lazy.pending_commands.len();
    st.lazy.pending_commands.retain(|c| c.fg_server.is_live_and_signed_in() && c.server_origin.is_live_and_signed_in());
    changed |= st.lazy.pending_commands.len() != before_cmds;
    if changed { restore_phase_if_idle(st); }
    (changed, closed_a, closed_b)
}

fn mark_stale(st: &mut SessionMenuSplit) -> (bool, Option<ModalKind>) {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false;
    st.lazy.wake_gate.disarm();
    let cleared = st.lazy.pending_interactive.take().is_some()
        | st.lazy.pending_bulk_delete.take().is_some()
        | !st.lazy.pending_commands.is_empty();
    st.lazy.pending_commands.clear();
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
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = Mutex::new(s.deliverer());
    let schedule: Waker = Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) { return; }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
            clear.store(false, Ordering::Release);
            let _polled = poll(app, tx);
        });
        match deliver.lock() {
            Ok(send) => send(job),
            Err(poisoned) => (poisoned.into_inner())(job),
        }
    });
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn schedule_poll_now(s: &App) {
    if let Some(schedule) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
        schedule();
    } else {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
    }
}

fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT) else { return };
    let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else {
        st.lazy.wake_gate.disarm();
        return;
    };
    let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { return };
    let Some(id) = st.lazy.wake_gate.arm(due.to_bits(), now >= due) else { return };
    let gate = Arc::clone(&st.lazy.wake_gate);
    let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
    let mut scheduled = false;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
            && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
            && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
        {
            scheduled = true;
            return;
        }
        drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
    });
    if !scheduled { gate.mark_failed(id); return; }
    wasm_bindgen_futures::spawn_local(async move {
        drop(wasm_bindgen_futures::JsFuture::from(promise).await);
        if gate.take_fired(id) { schedule(); }
    });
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
    let kind = request.kind();
    let (is_stale, prev_modal, already_pushed) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        let stale = is_slot_stale(st);
        let prev = st.lazy.active_modal_kind();
        let already = prev == Some(kind);
        st.lazy.pending_modal = None;
        st.lazy.stale_modal = None;
        if stale {
            st.lazy.stale_modal = Some(StaleModal { ui, kind });
            drop(mark_stale(st));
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
    let ui = UiOrigin::capture(s);
    install_modal(s, ui, ModalRequest::Delete { server_origin, session: id.to_owned() }, tx);
}

pub(super) fn request_rename_dialog(s: &mut App, target: Target, tx: Option<&mut Tx>) {
    let Some(server_origin) = ServerOrigin::capture_for(s, &target.server) else { return };
    if !server_origin.is_live_and_signed_in() { return; }
    let ui = UiOrigin::capture(s);
    install_modal(s, ui, ModalRequest::Rename { server_origin, target }, tx);
}

fn install_interactive(s: &mut App, server_origin: ServerOrigin, kind: InteractiveKind, tx: Option<&mut Tx>) {
    let ui = UiOrigin::capture(s);
    let (is_stale, closed_modal) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        if is_slot_stale(st) {
            let (_, closed) = mark_stale(st);
            (true, closed)
        } else {
            st.lazy.pending_interactive = Some(PendingInteractive { ui, server_origin, kind });
            (false, None)
        }
    };
    close_modal_overlays(s, closed_modal, None);
    s.kernel.slots.touch(&SESSION_MENU_SPLIT);
    if is_stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, tx); }
}

fn capture_target_origin(s: &mut App, target: &Target, allow_draft_fallback: bool) -> Option<ServerOrigin> {
    let is_draft = allow_draft_fallback
        && target.spot == Spot::Tab
        && Tracked::untracked(&s.tabs).iter().any(|t| t.id == target.id && t.is_draft());
    ServerOrigin::capture_for(s, &target.server)
        .or_else(|| is_draft.then(|| ServerOrigin::capture_active(s)))
        .filter(ServerOrigin::is_live_and_signed_in)
}

pub(super) fn request_menu(s: &mut App, target: Target, anchor: PopupAnchor, mode: MenuMode, tx: &mut Tx) {
    let Some(server_origin) = capture_target_origin(s, &target, true) else { return };
    install_interactive(s, server_origin, InteractiveKind::OpenMenu { target, anchor, mode }, Some(tx));
}

pub(super) fn request_begin_rename(s: &mut App, target: Target, tx: Option<&mut Tx>) {
    let Some(server_origin) = capture_target_origin(s, &target, false) else { return };
    install_interactive(s, server_origin, InteractiveKind::BeginRename { target }, tx);
}

pub(super) fn request_run(s: &mut App, target: Target, id: &str, tx: &mut Tx) {
    let Some(server_origin) = capture_target_origin(s, &target, true) else { return };
    install_interactive(s, server_origin, InteractiveKind::Run { target, id: id.to_owned() }, Some(tx));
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

fn enqueue_command(s: &mut App, server_origin: ServerOrigin, kind: CommandKind, tx: Option<&mut Tx>) {
    if !server_origin.is_live_and_signed_in() { return; }
    let fg_server = ServerOrigin::capture_active(s);
    let (is_stale, closed_modal) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        if is_slot_stale(st) {
            let (_, closed) = mark_stale(st);
            (true, closed)
        } else {
            let dup = st.lazy.pending_commands.iter().any(|c| match (&c.kind, &kind) {
                (CommandKind::Export { session: a }, CommandKind::Export { session: b })
                | (CommandKind::RegenerateTitle { session: a }, CommandKind::RegenerateTitle { session: b }) => {
                    a == b && same_peer_key(&c.server_origin.server, &server_origin.server)
                }
                _ => false,
            });
            if !dup {
                drop(push_bounded(&mut st.lazy.pending_commands, PendingCommand { fg_server, server_origin, kind }));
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
    enqueue_command(s, server_origin, CommandKind::Export { session: id.to_owned() }, tx);
}

pub(super) fn request_regenerate_title(s: &mut App, server: &ServerKey, id: &str, tx: Option<&mut Tx>) {
    let Some(server_origin) = ServerOrigin::capture_for(s, server) else { return };
    enqueue_command(s, server_origin, CommandKind::RegenerateTitle { session: id.to_owned() }, tx);
}

pub(super) fn request_set_title(s: &mut App, id: &str, words: &str, tx: Option<&mut Tx>) {
    let server_origin = ServerOrigin::capture_active(s);
    enqueue_command(s, server_origin, CommandKind::SetTitle { session: id.to_owned(), words: words.to_owned() }, tx);
}

pub(super) fn request_bulk_delete(s: &mut App, targets: Vec<(ServerKey, String)>, tx: &mut Tx) {
    if targets.is_empty() { return; }
    let mut guarded: Vec<PendingDeleteTarget> = Vec::with_capacity(targets.len());
    for (server, session) in targets {
        let Some(server_origin) = ServerOrigin::capture_for(s, &server).filter(ServerOrigin::is_live_and_signed_in) else {
            continue;
        };
        if !guarded.iter().any(|g| g.session == session && same_peer_key(&g.server_origin.server, &server_origin.server)) {
            guarded.push(PendingDeleteTarget { server_origin, session });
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
            st.lazy.pending_bulk_delete = Some(PendingBulkDelete { ui, targets: guarded });
            (false, None)
        }
    };
    close_modal_overlays(s, closed_modal, None);
    s.kernel.slots.touch(&SESSION_MENU_SPLIT);
    if is_stale { toast_load_failure(s, "session delete", true); } else { request_load(s, Some(tx)); }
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
    }
}

fn retry_modal(s: &mut App, kind: ModalKind, tx: &mut Tx) {
    let valid = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).and_then(|st| st.lazy.pending_modal.as_ref())
        .is_some_and(|m| m.request.kind() == kind && m.ui.matches(s, false) && m.request.server_alive());
    if valid { request_load(s, Some(tx)); } else { dismiss_modal(s, kind, tx); }
}

pub(super) fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ready_module(s).is_some() { return false; }
    let modal_info = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).and_then(|st| {
        if let Some(m) = st.lazy.pending_modal.as_ref() {
            Some((m.request.kind(), m.ui.matches(s, false) && m.request.server_alive()))
        } else {
            st.lazy.stale_modal.as_ref().map(|m| (m.kind, m.ui.matches(s, false)))
        }
    });
    if let Some((kind, valid)) = modal_info {
        if ev.key == Key::Escape {
            dismiss_modal(s, kind, tx);
            return valid;
        }
        return false;
    }
    if ev.key == Key::Escape {
        let (any_pending, any_valid) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).map_or((false, false), |st| {
            let pending = st.lazy.pending_interactive.is_some()
                || st.lazy.pending_bulk_delete.is_some()
                || !st.lazy.pending_commands.is_empty();
            let valid = st.lazy.pending_interactive.as_ref().is_some_and(|i| interactive_valid_shallow(s, i))
                || st.lazy.pending_bulk_delete.as_ref().is_some_and(|b| bulk_delete_valid_shallow(s, b));
            (pending, valid)
        });
        if !any_pending { return false; }
        let consume = any_valid && !Tracked::untracked(&s.popup).is_open() && s.kernel.overlays.top().is_none();
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_MENU_SPLIT) {
            st.lazy.pending_interactive = None;
            st.lazy.pending_bulk_delete = None;
            st.lazy.pending_commands.clear();
            restore_phase_if_idle(st);
        }
        s.kernel.slots.touch(&SESSION_MENU_SPLIT);
        if consume { tx.instant(); }
        return consume;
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

fn step_slot(s: &mut App, drops: DropFlags, tx: &mut Tx) -> PollStep {
    let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
    let (mut changed, closed_a, closed_b) = drop_invalid(st, drops);
    changed |= drive_requested(st, tx);
    changed |= st.slot.poll(tx);
    if let Some(module) = st.slot.value().copied() {
        let became_ready = st.phase != LoadPhase::Initialized;
        if became_ready {
            st.phase = LoadPhase::Initialized;
            st.lazy.explicit_request = false;
            st.lazy.failure_toast_shown = false;
            st.lazy.wake_gate.disarm();
        }
        let pending_modal = st.lazy.pending_modal.take();
        let stale_closed = st.lazy.stale_modal.take().map(|m| m.kind);
        let pending_interactive = st.lazy.pending_interactive.take();
        let pending_bulk_delete = st.lazy.pending_bulk_delete.take();
        let pending_commands = std::mem::take(&mut st.lazy.pending_commands);
        let had_any = pending_modal.is_some()
            || stale_closed.is_some()
            || pending_interactive.is_some()
            || pending_bulk_delete.is_some()
            || !pending_commands.is_empty();
        return PollStep {
            changed: changed || became_ready || had_any,
            closed_a: closed_a.or(stale_closed),
            closed_b: if closed_a.is_some() { closed_b.or(stale_closed) } else { closed_b },
            outcome: Outcome::Ready { became_ready },
            module: Some(module),
            pending_modal,
            pending_interactive,
            pending_bulk_delete,
            pending_commands,
        };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.lazy.wake_gate.disarm();
        let had_intent = st.lazy.has_replayable_pending();
        let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_intent && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
        let cleared = st.lazy.pending_interactive.take().is_some()
            | st.lazy.pending_bulk_delete.take().is_some()
            | !st.lazy.pending_commands.is_empty();
        st.lazy.pending_commands.clear();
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
    let Some((needs_step, drops, has_dead_cmd)) = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT).map(|st| {
        let needs_step = st.phase.is_requested()
            || st.slot.is_loading()
            || st.slot.is_waiting_retry()
            || (st.phase != LoadPhase::Initialized && st.slot.value().is_some());
        let dead_cmd = st.lazy.pending_commands.iter().any(|c| {
            !c.fg_server.is_live_and_signed_in() || !c.server_origin.is_live_and_signed_in()
        });
        (needs_step, compute_drops(s, st), dead_cmd)
    }) else { return false };
    if !needs_step {
        if !drops.any() && !has_dead_cmd { return false; }
        let (changed, closed_a, closed_b) = s.kernel.slots.try_get_mut_untracked(&SESSION_MENU_SPLIT)
            .map_or((false, None, None), |st| drop_invalid(st, drops));
        close_modal_overlays(s, closed_a, closed_b);
        if changed { s.kernel.slots.touch(&SESSION_MENU_SPLIT); }
        return changed;
    }
    let step = step_slot(s, drops, tx);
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
            let mut replayed = false;
            if let Some(pm) = step.pending_modal { replayed |= replay_modal(s, module, pm); }
            if let Some(bulk) = step.pending_bulk_delete { replayed |= replay_bulk_delete(s, module, bulk, tx); }
            if let Some(item) = step.pending_interactive { replayed |= replay_interactive(s, module, item, tx); }
            replayed |= replay_commands(s, module, step.pending_commands);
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
    let valid = if let Some(m) = st.lazy.pending_modal.as_ref().filter(|m| m.request.kind() == kind) {
        m.ui.matches(s, true) && m.request.server_alive()
    } else if let Some(m) = st.lazy.stale_modal.as_ref().filter(|m| m.kind == kind) {
        m.ui.matches(s, true)
    } else {
        return false;
    };
    if !valid || st.slot.value().is_some() { schedule_poll_now(s); }
    valid
}

fn modal_skeleton(p: &Pal, meta: &'static ModalMeta) -> El {
    col().key(meta.skeleton).w_full().padding(20.0).gap(12.0)
        .child(skeleton_bar(p, 160.0, 14.0, 0.85))
        .child(skeleton_bar(p, 260.0, 12.0, 0.55))
        .child(skeleton_bar(p, 200.0, 12.0, 0.4))
}

fn modal_failed(p: &Pal, kind: ModalKind, err: &LazyError<SplitError>) -> El {
    let meta = kind.meta();
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load the {}", meta.noun) };
    let detail = if stale {
        format!("Reload the page to open the {} with the latest build.", meta.noun)
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() { toast_load_failure(s, meta.noun, true); }
            })
            .build(k).key(meta.reload)
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); retry_modal(s, kind, tx); })
            .build(k).key(meta.retry)
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut App, tx: &mut Tx| dismiss_modal(s, kind, tx))
        .build(k).key(meta.close);
    col().key(meta.failed).w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}

pub(super) fn render_pending_modal(s: &App, cx: &Cx<App>, kind: ModalKind) -> Vec<El> {
    let split = s.kernel.slots.get(&SESSION_MENU_SPLIT);
    let show = if let Some(m) = split.lazy.pending_modal.as_ref().filter(|m| m.request.kind() == kind) {
        m.ui.matches(s, true) && m.request.server_alive()
    } else if let Some(m) = split.lazy.stale_modal.as_ref().filter(|m| m.kind == kind) {
        m.ui.matches(s, true)
    } else {
        return Vec::new();
    };
    if !show || split.slot.value().is_some() { schedule_poll_now(s); }
    if !show { return Vec::new(); }
    let meta = kind.meta();
    let p = &crate::palette::pal(s.dark(cx));
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = if split.phase.is_requested() && split.slot.is_failed() {
        modal_skeleton(p, meta)
    } else {
        LazyView::new(&split.slot)
            .region(meta.region, kind.title())
            .placeholder(|| modal_skeleton(p, meta))
            .failed(|err| modal_failed(p, kind, err))
            .ready(|_| el())
            .finish().w_full()
    };
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key(meta.card)
        .child(body)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| dismiss_modal(s, kind, tx));
    widgets::sized_modal(meta.modal, p, DialogSize::Normal, Fit::Content, win, card)
}
