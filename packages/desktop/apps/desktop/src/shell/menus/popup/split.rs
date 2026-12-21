//! Lazy Wasm split loader (`#[rune::split("popup_menus")]`) for `opencode_ui::popup` drawn
//! rendering/submenu stepping and `shell::menus::popup` fallback and timeline context menus.
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. `TipsFeature::register`
//! wires [`setup_waker`] before Frame 0 with zero new `App` fields and zero per-frame polling.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::{cell::RefCell, mem::discriminant, sync::Arc};
use opencode_kernel::Slot;
use opencode_ui::popup::{self, split::LoadState};
use rune::split::{SplitSlot, slot};
use rune::{FieldMenuRequest, PopupAnchor, PopupMenuRequest, Tracked, Tx, WakeKey, Waker};
use session_view::images::menu::MenuAt;
use crate::App;
use crate::surfaces::split::{ActionOrigin, LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, toast_load_failure, wake_app};

/// Unique even ASCII `WakeKey` (`b"popup_mp"`, LSB `0`, disjoint from `cold_pack` odd `| 1`
/// hashed keys, dynamic `fetch_add(2)` allocators, and all other split wake keys).
const POPUP_MENUS_WAKE_KEY: WakeKey = WakeKey::new(0x706f_7075_705f_6d70);
const SURFACE_NAME: &str = "popup menus";
static POPUP_MENUS_SPLIT: Slot<PopupMenusSplit> = Slot::new_untracked_mut();
thread_local! { static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) }; }

#[derive(Clone, Copy)]
pub(super) struct PopupMenusModule {
    install_ui_hooks: fn() -> bool,
    on_rune_popup_menu: fn(&mut App, PopupMenuRequest, &mut Tx),
    on_rune_field_menu: fn(&mut App, FieldMenuRequest, &mut Tx),
    show_context: fn(&mut App, MenuAt, PopupAnchor, bool, bool, &mut Tx),
}

fn build_module() -> PopupMenusModule {
    PopupMenusModule {
        install_ui_hooks: popup::split::install_hooks::<App>,
        on_rune_popup_menu: super::on_rune_popup_menu_impl,
        on_rune_field_menu: super::on_rune_field_menu_impl,
        show_context: super::context::show_with,
    }
}

mod loader {
    use super::{PopupMenusModule, build_module};
    #[rune::split("popup_menus")]
    pub(super) async fn load_popup_menus_module() -> PopupMenusModule { build_module() }
}

enum PendingKind { Popup(PopupMenuRequest), Field(FieldMenuRequest), Context(MenuAt, PopupAnchor, bool) }
struct PendingOpen { kind: PendingKind, origin: ActionOrigin, settings_open: bool, popup_ver: u64 }
struct PopupMenusSplit {
    slot: SplitSlot<PopupMenusModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker_set: bool,
    failure_toast_shown: bool,
    pending: Option<PendingOpen>,
}
impl Default for PopupMenusSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_popup_menus_module).with_wake_key(POPUP_MENUS_WAKE_KEY),
            phase: LoadPhase::Idle, schedule_poll: None, wake_gate: Arc::default(),
            stale_waker_set: false, failure_toast_shown: false, pending: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready(PopupMenusModule) }

fn slot_ref(s: &App) -> Option<&PopupMenusSplit> { s.kernel.slots.try_untracked(&POPUP_MENUS_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut PopupMenusSplit> { s.kernel.slots.try_get_mut_untracked(&POPUP_MENUS_SPLIT) }
fn slot_init(s: &mut App) -> &mut PopupMenusSplit { s.kernel.slots.get_or_default_mut_untracked(&POPUP_MENUS_SPLIT) }
fn ready_module(s: &App) -> Option<PopupMenusModule> { slot_ref(s).filter(|st| st.phase == LoadPhase::Initialized).and_then(|st| st.slot.value().copied()) }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
fn wake_from_ui() { if let Some(w) = HOST_WAKE.with(|c| c.borrow().clone()) { w(); } }

fn resolve_pending(kind: PendingKind, tx: &mut Tx) {
    match kind {
        PendingKind::Popup(req) if req.is_open() => tx.resolve_popup_menu(None),
        PendingKind::Field(_) => tx.resolve_field_menu(None),
        PendingKind::Popup(_) | PendingKind::Context(..) => {}
    }
}
fn dismiss_and_drain(s: &mut App, tx: &mut Tx) {
    if let Some(old) = slot_mut(s).and_then(|st| st.pending.take()) {
        resolve_pending(old.kind, tx);
        popup::split::clear_host_request(false);
    }
    if Tracked::untracked(&s.popup).is_open() { super::dismiss(s, tx); }
}
fn prune_superseded_pending(s: &mut App, tx: &mut Tx) {
    let (ver, open) = (Tracked::version(&s.popup), Tracked::untracked(&s.popup).is_open());
    let taken = slot_mut(s).and_then(|st| st.pending.take_if(|p| p.popup_ver != ver));
    if let Some(old) = taken { resolve_pending(old.kind, tx); popup::split::clear_host_request(open); }
}
fn queue_pending(s: &mut App, kind: PendingKind, tx: &mut Tx) {
    if slot_ref(s).is_some_and(|st| matches!(st.phase, LoadPhase::Failed { stale: true })) {
        resolve_pending(kind, tx); toast_load_failure(s, SURFACE_NAME, true); return;
    }
    ensure_waker(s);
    if Tracked::untracked(&s.popup).is_open() { super::dismiss(s, tx); }
    let next_tag = discriminant(&kind);
    let item = PendingOpen { kind, origin: ActionOrigin::capture(s), settings_open: s.settings_open(), popup_ver: Tracked::version(&s.popup) };
    if let Some(old) = slot_init(s).pending.replace(item) && discriminant(&old.kind) != next_tag { resolve_pending(old.kind, tx); }
    popup::split::request_host_load_or_retry();
}

pub(super) fn on_rune_popup_menu(s: &mut App, req: PopupMenuRequest, tx: &mut Tx) {
    match ready_module(s) { Some(m) => (m.on_rune_popup_menu)(s, req, tx), None => queue_pending(s, PendingKind::Popup(req), tx) }
}
pub(super) fn on_rune_field_menu(s: &mut App, req: FieldMenuRequest, tx: &mut Tx) {
    match ready_module(s) { Some(m) => (m.on_rune_field_menu)(s, req, tx), None => queue_pending(s, PendingKind::Field(req), tx) }
}
pub(super) fn show_context(s: &mut App, at: MenuAt, anchor: PopupAnchor, drawn: bool, from_refresh: bool, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.show_context)(s, at, anchor, drawn, from_refresh, tx); }
    else if !from_refresh { queue_pending(s, PendingKind::Context(at, anchor, drawn), tx); }
}
pub(super) fn clear_pending_fallback(s: &mut App, is_popup: bool) {
    let open = Tracked::untracked(&s.popup).is_open();
    let taken = slot_mut(s).and_then(|st| st.pending.take_if(|p| matches!((&p.kind, is_popup), (PendingKind::Popup(_), true) | (PendingKind::Field(_), false))));
    if taken.is_some() { popup::split::clear_host_request(open); }
}
pub(super) fn cancel_pending_fallback(s: &mut App, tx: &mut Tx) {
    let open = Tracked::untracked(&s.popup).is_open();
    let taken = slot_mut(s).and_then(|st| st.pending.take_if(|p| !matches!(p.kind, PendingKind::Context(..))));
    if let Some(old) = taken { resolve_pending(old.kind, tx); popup::split::clear_host_request(open); }
}

/// Wires the coalesced `App::deliverer()` waker before Frame 0 without allocating the split slot.
pub(crate) fn setup_waker(s: &mut App, waker: Waker) {
    if slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized) { return; }
    rune::split::set_stale_build_waker(waker);
    let sched = build_poll_waker(s, poll);
    HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&sched)));
    let pending = slot_mut(s).is_some_and(|st| {
        st.schedule_poll = Some(Arc::clone(&sched)); st.stale_waker_set = true; st.slot.set_waker(Arc::clone(&sched));
        if let LoadPhase::Failed { stale } = st.phase { popup::split::set_load_state(LoadState::Failed { stale }); }
        st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some()
    });
    popup::split::register_wake(wake_from_ui);
    if pending || popup::split::has_request() { sched(); }
}

fn ensure_waker(s: &mut App) {
    popup::split::register_wake(wake_from_ui);
    let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() { rune::split::set_stale_build_waker(w); slot_init(s).stale_waker_set = true; }
    if !needs_poll { return; }
    let sched = HOST_WAKE.with(|c| c.borrow().clone()).unwrap_or_else(|| {
        let built = build_poll_waker(s, poll); HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&built))); built
    });
    let st = slot_init(s); st.schedule_poll = Some(Arc::clone(&sched)); st.slot.set_waker(sched);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        if let Some(sched) = st.schedule_poll.as_ref() { arm_deadline(&st.wake_gate, sched, valid, now); } else { st.wake_gate.disarm(); }
    }
    if let Some(d) = valid { tx.wake_at_key(POPUP_MENUS_WAKE_KEY, d); } else { tx.cancel_wake(POPUP_MENUS_WAKE_KEY); }
}

fn record_failure(st: &mut PopupMenusSplit, stale: bool, changed: bool) -> (bool, Outcome) {
    let moved = st.phase != LoadPhase::Failed { stale };
    st.phase = LoadPhase::Failed { stale }; st.wake_gate.disarm();
    popup::split::set_load_state(LoadState::Failed { stale });
    let show_toast = moved && !st.failure_toast_shown;
    st.failure_toast_shown |= show_toast;
    (changed || moved, Outcome::Failed { stale, show_toast })
}

fn step_slot(s: &mut App, load_req: bool, retry_req: bool, tx: &mut Tx) -> (bool, Outcome) {
    let st = slot_init(s);
    if matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) { return record_failure(st, true, false); }
    let mut changed = false;
    if (st.phase == LoadPhase::Idle && load_req) || (retry_req && matches!(st.phase, LoadPhase::Failed { stale: false })) {
        let retry = retry_req && st.phase != LoadPhase::Idle;
        st.failure_toast_shown &= !retry; st.wake_gate.disarm(); st.phase = LoadPhase::Requested { retry };
        popup::split::set_load_state(LoadState::Loading); changed = true;
    }
    let drove = match st.phase {
        LoadPhase::Requested { .. } if !st.slot.is_waiting_retry() && st.slot.is_idle() => { st.phase = LoadPhase::Requested { retry: false }; st.slot.load(tx) }
        LoadPhase::Requested { retry: true } if !st.slot.is_waiting_retry() && slot_failed_stale(&st.slot) == Some(false) => { st.phase = LoadPhase::Requested { retry: false }; st.slot.retry(tx) }
        _ => false,
    };
    changed |= drove;
    let wait = st.slot.is_waiting_retry();
    if !drove && ((!wait && st.slot.is_loading()) || (wait && is_due(st.slot.next_wake_at(), tx.clock())) || st.slot.value().is_some()) { changed |= st.slot.poll(tx); }
    if let Some(m) = st.slot.value().copied() {
        st.phase = LoadPhase::Initialized; st.failure_toast_shown = false; st.wake_gate.disarm(); return (true, Outcome::Ready(m));
    }
    slot_failed_stale(&st.slot).map_or((changed, Outcome::Pending), |stale| record_failure(st, stale, changed))
}

fn replay_pending(s: &mut App, m: PopupMenusModule, it: PendingOpen, popup_ver: u64, tx: &mut Tx) {
    let ok = it.popup_ver == popup_ver && !Tracked::untracked(&s.popup).is_open()
        && if it.settings_open { it.origin.matches_server(s) && s.settings_open() } else { it.origin.matches_foreground(s) };
    if !ok { resolve_pending(it.kind, tx); return; }
    match it.kind {
        PendingKind::Popup(req) if req.is_open() => (m.on_rune_popup_menu)(s, req, tx),
        PendingKind::Popup(_) => {}
        PendingKind::Field(req) => (m.on_rune_field_menu)(s, req, tx),
        PendingKind::Context(at, anchor, drawn) => (m.show_context)(s, at, anchor, drawn, false, tx),
    }
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    prune_superseded_pending(s, tx);
    let (raw_load, raw_retry, ui_req) = popup::split::take_requests();
    let demand = ui_req || Tracked::untracked(&s.popup).is_open() || slot_ref(s).is_some_and(|st| st.pending.is_some());
    let (load_req, retry_req) = (raw_load && demand, raw_retry && demand);
    if retry_req && slot_ref(s).is_some_and(|st| matches!(st.phase, LoadPhase::Failed { stale: true })) {
        dismiss_and_drain(s, tx); toast_load_failure(s, SURFACE_NAME, true); wake_app(s); return true;
    }
    let now = tx.clock();
    let needs = slot_ref(s).map_or(load_req || retry_req, |st| {
        if st.phase == LoadPhase::Initialized { return false; }
        let (wait, failed) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
        let rec = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
        let drive = !wait && ((load_req && st.phase == LoadPhase::Idle) || (retry_req && rec == Some(false)) || (st.phase.is_requested() && (st.slot.is_idle() || failed == Some(false))));
        drive || (!wait && st.slot.is_loading()) || (wait && is_due(st.slot.next_wake_at(), now)) || (failed.is_some() && failed != rec) || st.slot.value().is_some()
    });
    if !needs {
        if let Some(st) = slot_ref(s) { sync_wake(s, tx, (st.phase != LoadPhase::Initialized && st.slot.is_waiting_retry()).then(|| st.slot.next_wake_at()).flatten(), now); }
        return false;
    }
    ensure_waker(s);
    let (changed, outcome) = step_slot(s, load_req, retry_req, tx);
    let done = tx.clock();
    match outcome {
        Outcome::Ready(m) => {
            let popup_ver = Tracked::version(&s.popup);
            let deferred = (m.install_ui_hooks)();
            popup::split::set_load_state(LoadState::Ready);
            HOST_WAKE.with(|c| *c.borrow_mut() = None);
            let pending = slot_mut(s).and_then(|st| st.pending.take());
            if pending.is_some() { popup::split::clear_host_request(false); }
            if deferred { Tracked::touch(&s.popup); tx.invalidate_memos_by_prefix(""); tx.instant(); }
            if let Some(it) = pending { replay_pending(s, m, it, popup_ver, tx); }
            sync_wake(s, tx, None, done); wake_app(s); true
        }
        Outcome::Failed { stale, show_toast } => {
            sync_wake(s, tx, None, done); dismiss_and_drain(s, tx);
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            if changed { wake_app(s); }
            changed
        }
        Outcome::Pending => {
            let due = slot_ref(s).filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry()).and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, done); if changed { wake_app(s); } changed
        }
    }
}
