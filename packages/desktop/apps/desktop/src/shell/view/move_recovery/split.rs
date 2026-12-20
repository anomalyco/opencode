//! Shared lazy WebAssembly code-splitting boundary (`#[rune::split("shell_dialogs")]`) for
//! `WorkspaceMoveDialog`'s UI/key handler (`shell/view/move_recovery`) and New navigation's custom
//! row-layout editor modal (`shell/navigation/layout_editor`).
//!
//! `move_recovery::move_into`, `keep`, `clear_for`, and the recovery state machine remain eager in
//! `move_recovery.rs` so every "Move to new worktree" runs immediately without waiting on or
//! dropping behind a chunk load. Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_feature_settings::row_layout::RowLayout;
use opencode_i18n::t;
use opencode_kernel::{AppOverlays, OverlayEntry, OverlayEvent, OverlayKind, Slot};
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, WakeKey, Waker, col, row, text};
use rune_kit::ButtonVariant;

use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::settings::SETTINGS_SCREEN;
use crate::shell::navigation::{NEW_NAV, layout_editor};
use crate::surfaces::split::{LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale, toast_load_failure, wake_app};
use crate::widgets::{self, DialogKind, DialogSize, Fit};

const SHELL_DIALOGS_WAKE_KEY: WakeKey = WakeKey::new(0x7368_656c_6c5f_646c);
const MOVE_BUTTON_KEYS: &[&str] = &["move-recovery-split-retry", "move-recovery-split-reload", "move-recovery-split-keep"];
static SHELL_DIALOGS_SPLIT: Slot<ShellDialogsSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of 5 plain function pointers returned across `#[rune::split("shell_dialogs")]`.
#[derive(Clone, Copy)]
pub(crate) struct ShellDialogsModule {
    pub(super) move_recovery_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(super) move_recovery_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) layout_editor_open: fn(&mut App, &mut Tx),
    pub(crate) layout_editor_close: fn(&mut App, &mut Tx),
    pub(crate) layout_editor_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
}

fn build_module() -> ShellDialogsModule {
    ShellDialogsModule {
        move_recovery_view: super::view_impl,
        move_recovery_key: super::key_impl,
        layout_editor_open: layout_editor::open_impl,
        layout_editor_close: layout_editor::close_impl,
        layout_editor_view: layout_editor::view_impl,
    }
}

#[rune::split("shell_dialogs")]
pub(crate) async fn load_shell_dialogs_module() -> ShellDialogsModule { build_module() }

struct ShellDialogsSplit { slot: SplitSlot<ShellDialogsModule>, lazy: State, phase: LoadPhase }
impl Default for ShellDialogsSplit {
    fn default() -> Self {
        Self { slot: slot(load_shell_dialogs_module).with_wake_key(SHELL_DIALOGS_WAKE_KEY), lazy: State::default(), phase: LoadPhase::Idle }
    }
}

#[derive(Default)]
struct State {
    schedule_poll: Option<Waker>,
    stale_waker_set: bool,
    wake_gate: Arc<WakeGate>,
    pending_layout: bool,
    stale_layout: bool,
    failure_toast_shown: bool,
}
impl State { fn has_layout(&self) -> bool { self.pending_layout || self.stale_layout } }

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, surface: &'static str, show_toast: bool },
    Ready { became_ready: bool },
}

fn slot_ref(s: &App) -> Option<&ShellDialogsSplit> { s.kernel.slots.try_untracked(&SHELL_DIALOGS_SPLIT) }
fn slot_tracked(s: &App) -> Option<&ShellDialogsSplit> { s.kernel.slots.try_get(&SHELL_DIALOGS_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut ShellDialogsSplit> { s.kernel.slots.try_get_mut_untracked(&SHELL_DIALOGS_SPLIT) }
fn slot_init(s: &mut App) -> &mut ShellDialogsSplit { s.kernel.slots.get_or_default_mut_untracked(&SHELL_DIALOGS_SPLIT) }
fn ready_of(st: Option<&ShellDialogsSplit>) -> Option<ShellDialogsModule> {
    let st = st?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}
#[inline] pub(crate) fn ready_module(s: &App) -> Option<ShellDialogsModule> { ready_of(slot_ref(s)) }
#[inline] pub(crate) fn ready_tracked(s: &App) -> Option<ShellDialogsModule> { ready_of(slot_tracked(s)) }

#[derive(Default)]
struct WakeGate { next_gen: AtomicU64, armed_gen: AtomicU64, bits: AtomicU64, failed: AtomicBool }
impl WakeGate {
    fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same && (self.armed_gen.load(Ordering::Acquire) != 0 || (self.failed.load(Ordering::Acquire) && !now_past_due)) {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 { id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1); }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }
    fn mark_failed(&self, id: u64) { if self.take_fired(id) { self.failed.store(true, Ordering::Release); } }
    fn disarm(&self) { self.armed_gen.store(0, Ordering::Release); self.failed.store(false, Ordering::Release); }
    fn take_fired(&self, id: u64) -> bool { self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() }
}

fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = Mutex::new(s.deliverer());
    Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) { return; }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
            clear.store(false, Ordering::Release);
            let _polled = on_poll(app, tx);
        });
        match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
    })
}

fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
    let Some(due) = due.filter(|d| d.is_finite()) else { gate.disarm(); return; };
    if !now.is_finite() { return; }
    let Some(window) = web_sys::window() else { return };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
    let (gate_clone, schedule) = (Arc::clone(gate), Arc::clone(schedule));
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
        let _resolved = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
    });
    if !scheduled { gate.mark_failed(id); return; }
    wasm_bindgen_futures::spawn_local(async move {
        let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) { schedule(); }
    });
}

fn move_dialog_open(s: &App) -> bool { Tracked::untracked(&s.location).recovery.as_ref().and_then(super::dialog).is_some() }
pub(crate) fn is_settings_open(s: &App, tracked: bool) -> bool {
    if tracked { s.settings_open() } else { s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open()) }
}
pub(crate) fn dock_shown(s: &App, tracked: bool) -> bool {
    if tracked { s.dock_shown() } else { let _paused = Paused::new(); s.dock_shown() }
}
fn popup_is_open(s: &App, tracked: bool) -> bool { if tracked { s.popup.is_open() } else { Tracked::untracked(&s.popup).is_open() } }
fn layout_has_draft(s: &App, tracked: bool) -> bool {
    if tracked { s.kernel.slots.try_get(&NEW_NAV) } else { s.kernel.slots.try_untracked(&NEW_NAV) }.is_some_and(|n| n.layout_editor.is_some())
}
fn layout_valid(s: &App, tracked: bool) -> bool { is_settings_open(s, tracked) && layout_has_draft(s, tracked) }
fn layout_clear(s: &App, tracked: bool) -> bool {
    is_settings_open(s, tracked) && !dock_shown(s, tracked) && !popup_is_open(s, tracked)
        && s.kernel.overlays.top().is_none_or(|e| e.id == layout_editor::OVERLAY_ID || e.id == crate::settings::OVERLAY_ID)
}
fn is_slot_stale(st: &ShellDialogsSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}
fn failure_surface(move_open: bool, pending_layout: bool) -> &'static str {
    match (move_open, pending_layout) { (true, false) => "move recovery", (false, true) => "row layout editor", _ => "shell dialogs" }
}
fn move_blocked(s: &App) -> bool { is_settings_open(s, false) || dock_shown(s, false) }
fn close_layout_now(s: &mut App, tx: &mut Tx) {
    layout_editor::close(s, tx);
    AppOverlays::on_overlay_closed(s, layout_editor::OVERLAY_ID);
}
fn push_overlay(s: &mut App, id: &'static str, dismiss_on_escape: bool) {
    let mut entry = OverlayEntry::new(id, OverlayKind::Dialog);
    entry.dismiss_on_escape = dismiss_on_escape;
    let _effects = s.kernel.step_overlay(OverlayEvent::Push(entry));
}
fn sync_overlay_escape(s: &mut App, id: &'static str, allow: bool) {
    if s.kernel.overlays.top().is_some_and(|t| t.id == id && t.dismiss_on_escape != allow) { push_overlay(s, id, allow); }
}
pub(crate) fn maybe_sync_layout_escape(s: &App, blocked: bool) {
    if s.kernel.overlays.top().is_some_and(|t| t.id == layout_editor::OVERLAY_ID && t.dismiss_on_escape == blocked) { schedule_poll_now(s); }
}
pub(crate) fn schedule_layout_close(s: &App) { schedule_poll_now(s); }
fn sync_layout_overlay(s: &mut App) {
    let (has_pending, has_draft) = (slot_ref(s).is_some_and(|st| st.lazy.has_layout()), layout_has_draft(s, false));
    if !has_pending && !has_draft { return; }
    let allow = is_settings_open(s, false) && !dock_shown(s, false);
    if has_pending && allow && has_draft && !s.kernel.overlays.contains(layout_editor::OVERLAY_ID) {
        push_overlay(s, layout_editor::OVERLAY_ID, true);
    } else { sync_overlay_escape(s, layout_editor::OVERLAY_ID, allow); }
}

fn ensure_waker(s: &mut App) {
    let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.lazy.schedule_poll.is_none(), !st.lazy.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).lazy.stale_waker_set = true;
    }
    if !needs_poll { return; }
    let schedule = build_poll_waker(s, poll);
    let st = slot_init(s);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}
fn schedule_poll_now(s: &App) {
    if let Some(schedule) = slot_ref(s).and_then(|st| st.lazy.schedule_poll.clone()) { schedule(); }
    else { s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })); }
}
fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.lazy.schedule_poll.as_ref() { Some(schedule) => arm_deadline(&st.lazy.wake_gate, schedule, valid, now), None => st.lazy.wake_gate.disarm() }
    }
    if let Some(d) = valid { tx.wake_at_key(SHELL_DIALOGS_WAKE_KEY, d); } else { tx.cancel_wake(SHELL_DIALOGS_WAKE_KEY); }
}
fn restore_phase_if_idle(st: &mut ShellDialogsSplit, active: bool) {
    if !active { st.lazy.wake_gate.disarm(); }
    if active || st.lazy.stale_layout || st.phase == LoadPhase::Initialized || matches!(st.phase, LoadPhase::Failed { stale: true }) { return; }
    if !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = match slot_failed_stale(&st.slot) {
            Some(true) => LoadPhase::Failed { stale: true },
            Some(false) | None => { st.lazy.failure_toast_shown = false; LoadPhase::Idle }
        };
    } else if st.phase.is_requested() { st.phase = LoadPhase::Idle; }
}
fn mark_stale(st: &mut ShellDialogsSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.wake_gate.disarm();
    let moved = std::mem::take(&mut st.lazy.pending_layout);
    if moved { st.lazy.stale_layout = true; }
    !was_stale || moved
}
fn drive_requested(st: &mut ShellDialogsSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false };
    if st.slot.is_idle() { st.phase = LoadPhase::Requested { retry: false }; return st.slot.load(tx); }
    if retry && slot_failed_stale(&st.slot) == Some(false) { st.phase = LoadPhase::Requested { retry: false }; return st.slot.retry(tx); }
    false
}

fn request_load(s: &mut App, mut tx: Option<&mut Tx>) {
    if ready_module(s).is_some() { return; }
    ensure_waker(s);
    let move_open = move_dialog_open(s);
    let (changed, settled, became_stale, surface) = {
        let st = slot_init(s);
        let (mut changed, mut became_stale, surface) = (false, false, failure_surface(move_open, st.lazy.pending_layout));
        if is_slot_stale(st) {
            became_stale = mark_stale(st);
            changed |= became_stale;
        } else {
            let slot_failed = slot_failed_stale(&st.slot) == Some(false);
            let retry_now = if slot_failed && matches!(st.phase, LoadPhase::Idle | LoadPhase::Failed { stale: false } | LoadPhase::Requested { .. }) {
                Some(true)
            } else if st.phase == LoadPhase::Idle { Some(false) } else { None };
            st.lazy.failure_toast_shown = false;
            if let Some(retry) = retry_now {
                if retry { st.lazy.wake_gate.disarm(); }
                st.phase = LoadPhase::Requested { retry };
                changed = true;
            }
            if let Some(tx_ref) = tx.as_deref_mut() { changed |= drive_requested(st, tx_ref); }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale, surface)
    };
    if changed { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
    if became_stale {
        if let Some(tx_ref) = tx { tx_ref.cancel_wake(SHELL_DIALOGS_WAKE_KEY); }
        toast_load_failure(s, surface, true);
        return;
    }
    let has_intent = move_dialog_open(s) || slot_ref(s).is_some_and(|st| st.lazy.pending_layout);
    let stay_idle = slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Idle);
    if let Some(tx_ref) = tx {
        if settled && !stay_idle { let _polled = poll(s, tx_ref); } else {
            let due = has_intent.then(|| slot_ref(s).and_then(|st| st.slot.next_wake_at())).flatten();
            sync_wake(s, tx_ref, due, tx_ref.clock());
            if changed { wake_app(s); }
        }
    } else if changed || (settled && !stay_idle) {
        schedule_poll_now(s);
        wake_app(s);
    }
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    sync_layout_overlay(s);
    let (move_open, layout_ok_valid, layout_ok_clear, has_draft, now) =
        (move_dialog_open(s), layout_valid(s, false), layout_clear(s, false), layout_has_draft(s, false), tx.clock());
    let Some((needs_step, drop_layout, orphan_layout)) = slot_ref(s).map(|st| {
        let drop_layout = st.lazy.has_layout() && !layout_ok_valid;
        let orphan_layout = !st.lazy.has_layout() && has_draft && (st.phase != LoadPhase::Initialized || !layout_ok_valid);
        let has_intent = move_open || (st.lazy.pending_layout && !drop_layout);
        let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
        let backoff_due = st.slot.is_waiting_retry() && st.slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d));
        let needs_drive = st.phase.is_requested() && (st.slot.is_idle() || st.slot.is_failed());
        let needs_step = (has_intent && (needs_drive || active_load || backoff_due))
            || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
            || (st.phase == LoadPhase::Initialized && layout_ok_clear && st.lazy.pending_layout && !drop_layout);
        (needs_step, drop_layout, orphan_layout)
    }) else {
        if has_draft && !layout_ok_valid { close_layout_now(s, tx); }
        tx.cancel_wake(SHELL_DIALOGS_WAKE_KEY);
        return has_draft && !layout_ok_valid;
    };
    if !needs_step {
        let changed = drop_layout || orphan_layout;
        if changed { close_layout_now(s, tx); }
        let rearm = slot_ref(s).filter(|st| (move_open || st.lazy.pending_layout) && st.slot.is_waiting_retry()).and_then(|st| st.slot.next_wake_at());
        sync_wake(s, tx, rearm, now);
        return changed;
    }
    let (changed, close_layout, outcome, module, replay_layout) = {
        let st = slot_init(s);
        let (mut changed, mut close_layout) = (false, orphan_layout);
        if drop_layout && (std::mem::take(&mut st.lazy.pending_layout) | std::mem::take(&mut st.lazy.stale_layout)) {
            changed = true;
            close_layout = true;
            restore_phase_if_idle(st, move_open);
        }
        if st.phase != LoadPhase::Initialized { changed |= drive_requested(st, tx); changed |= st.slot.poll(tx); }
        if let Some(m) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready { st.phase = LoadPhase::Initialized; st.lazy.failure_toast_shown = false; st.lazy.wake_gate.disarm(); }
            let cleared_stale = std::mem::take(&mut st.lazy.stale_layout);
            close_layout |= cleared_stale;
            let replay = layout_ok_clear && std::mem::take(&mut st.lazy.pending_layout);
            (changed || became_ready || cleared_stale || replay, close_layout, Outcome::Ready { became_ready }, Some(m), replay)
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm();
            let (active, surface) = (move_open || st.lazy.pending_layout, failure_surface(move_open, st.lazy.pending_layout));
            let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
            let show_toast = transitioned && active && !st.lazy.failure_toast_shown;
            let cleared = if stale { mark_stale(st) } else { st.phase = LoadPhase::Failed { stale: false }; false };
            if transitioned { st.lazy.failure_toast_shown |= show_toast; }
            (changed || cleared || transitioned, close_layout, Outcome::Failed { stale, surface, show_toast }, None, false)
        } else {
            let loading = (move_open || st.lazy.pending_layout) && (st.slot.is_loading() || st.slot.next_wake_at().is_some());
            (changed, close_layout, Outcome::Pending { loading }, None, false)
        }
    };
    if close_layout { close_layout_now(s, tx); }
    if changed { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
    match outcome {
        Outcome::Pending { loading } => {
            let due = loading.then(|| slot_ref(s).filter(|st| move_dialog_open(s) || st.lazy.pending_layout).and_then(|st| st.slot.next_wake_at())).flatten();
            sync_wake(s, tx, due, tx.clock());
            changed
        }
        Outcome::Failed { stale, surface, show_toast } => {
            sync_wake(s, tx, None, tx.clock());
            if show_toast { toast_load_failure(s, surface, stale); }
            changed
        }
        Outcome::Ready { became_ready } => {
            if became_ready { tx.cancel_wake(SHELL_DIALOGS_WAKE_KEY); }
            let Some(m) = module else { return changed };
            let replayed = if !replay_layout { false }
                else if !layout_valid(s, false) { close_layout_now(s, tx); false }
                else if dock_shown(s, false) {
                    if slot_mut(s).is_some_and(|st| { st.lazy.pending_layout = true; true }) { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
                    false
                } else { (m.layout_editor_open)(s, tx); true };
            changed || became_ready || replayed
        }
    }
}

pub(crate) fn has_pending_layout(s: &App) -> bool { slot_tracked(s).is_some_and(|st| st.lazy.has_layout()) }
pub(super) fn request_move_load(s: &mut App) { if move_dialog_open(s) { request_load(s, None); } }

pub(super) fn on_move_closed(s: &mut App, tx: Option<&mut Tx>) {
    let active = move_dialog_open(s) || slot_ref(s).is_some_and(|st| st.lazy.pending_layout);
    let (changed, needs_poll) = slot_mut(s).map_or((false, false), |st| {
        let prev = st.phase;
        restore_phase_if_idle(st, active);
        (st.phase != prev, !active && st.slot.next_wake_at().is_some())
    });
    if changed { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
    if !active {
        if let Some(tx_ref) = tx { tx_ref.cancel_wake(SHELL_DIALOGS_WAKE_KEY); }
        else if needs_poll { schedule_poll_now(s); }
    }
}

pub(crate) fn request_layout_open(s: &mut App, tx: &mut Tx) {
    if !is_settings_open(s, false) { return; }
    let Some(was_draft) = s.kernel.slots.try_untracked(&NEW_NAV).map(|n| n.layout_editor.is_some()) else { return };
    if !was_draft { s.kernel.slots.get_mut(&NEW_NAV).layout_editor = Some(RowLayout::default()); }
    let (is_stale, toast_stale) = {
        let st = slot_init(s);
        let (was_open, was_stale) = (st.lazy.has_layout(), matches!(st.phase, LoadPhase::Failed { stale: true }));
        let already_ready = st.phase == LoadPhase::Initialized && st.slot.value().is_some();
        st.lazy.pending_layout = false;
        st.lazy.stale_layout = false;
        if !already_ready && is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_layout = true;
            (true, !was_open || !was_stale)
        } else {
            st.lazy.pending_layout = true;
            (false, false)
        }
    };
    s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT);
    sync_layout_overlay(s);
    tx.instant();
    if is_stale {
        if toast_stale { toast_load_failure(s, "row layout editor", true); }
        return;
    }
    request_load(s, Some(tx));
}

pub(crate) fn cancel_pending_layout(s: &mut App, tx: Option<&mut Tx>) -> bool {
    let move_open = move_dialog_open(s);
    let cleared = slot_mut(s).is_some_and(|st| {
        let had = std::mem::take(&mut st.lazy.pending_layout) | std::mem::take(&mut st.lazy.stale_layout);
        if had { restore_phase_if_idle(st, move_open); }
        had
    });
    if let Some(tx_ref) = tx && !move_open && !slot_ref(s).is_some_and(|st| st.lazy.pending_layout) {
        tx_ref.cancel_wake(SHELL_DIALOGS_WAKE_KEY);
    }
    if cleared { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
    cleared
}

fn retry_move(s: &mut App, tx: &mut Tx) {
    if move_dialog_open(s) { request_load(s, Some(tx)); } else { on_move_closed(s, Some(tx)); }
}
fn retry_layout(s: &mut App, tx: &mut Tx) {
    if slot_ref(s).is_some_and(|st| st.lazy.pending_layout) && layout_valid(s, false) { request_load(s, Some(tx)); }
    else { layout_editor::close(s, tx); }
}

pub(super) fn move_pending_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !move_dialog_open(s) || move_blocked(s) || s.kernel.overlays.top().is_some_and(|t| t.id != super::OVERLAY_ID) {
        return false;
    }
    if ev.key == Key::Escape { super::keep(s, tx); return true; }
    let no_accel = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    if ev.key == Key::Tab && no_accel { return false; }
    let on_btn = tx.focused().is_some_and(|k| MOVE_BUTTON_KEYS.contains(&k));
    let activate = on_btn && no_accel && !ev.mods.shift && match &ev.key {
        Key::Enter => true,
        Key::Text(txt) => txt == " ",
        _ => false,
    };
    !activate
}

struct ModalSpec {
    modal_key: &'static str, card_key: &'static str, region_key: &'static str, skeleton_key: &'static str,
    fail_key: &'static str, noun: &'static str, reload_key: &'static str, retry_key: &'static str,
    close_key: &'static str, size: DialogSize, fit: Fit, fill_card: bool,
    on_retry: fn(&mut App, &mut Tx), on_close: fn(&mut App, &mut Tx),
}
const MOVE_MODAL: ModalSpec = ModalSpec {
    modal_key: "move-recovery", card_key: "move-recovery-split-card", region_key: "move-recovery-split-region",
    skeleton_key: "move-recovery-split-skeleton", fail_key: "move-recovery-split-failed", noun: "move recovery",
    reload_key: "move-recovery-split-reload", retry_key: "move-recovery-split-retry", close_key: "move-recovery-split-keep",
    size: DialogSize::Normal, fit: Fit::Content, fill_card: false, on_retry: retry_move, on_close: super::keep,
};
const LAYOUT_MODAL: ModalSpec = ModalSpec {
    modal_key: "navigation-layout-modal", card_key: "navigation-layout-split-card", region_key: "navigation-layout-split-region",
    skeleton_key: "navigation-layout-split-skeleton", fail_key: "navigation-layout-split-failed", noun: "row layout editor",
    reload_key: "navigation-layout-split-reload", retry_key: "navigation-layout-split-retry", close_key: "navigation-layout-split-close",
    size: DialogSize::XLarge, fit: Fit::Fixed, fill_card: true, on_retry: retry_layout, on_close: layout_editor::close,
};

fn failed_body(p: &Pal, spec: &'static ModalSpec, close_label: &'static str, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load {}", spec.noun) };
    let detail = if stale { format!("Reload the page to open {} with the latest build.", spec.noun) }
        else if matches!(err, LazyError::TimedOut) { "Loading timed out. Check your connection and try again.".to_owned() }
        else { "Check your connection and try again.".to_owned() };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { toast_load_failure(s, spec.noun, true); } })
            .build(k).key(spec.reload_key)
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); (spec.on_retry)(s, tx); })
            .build(k).key(spec.retry_key)
    };
    let close = widgets::button(close_label, ButtonVariant::Neutral).on_press(spec.on_close).build(k).key(spec.close_key);
    col().key(spec.fail_key).w_full().gap(10.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(2.0).child(primary).child(close))
}

fn modal_skeleton(p: &Pal, key: &'static str) -> El {
    col().key(key).w_full().py(8.0).gap(10.0)
        .child(skeleton_bar(p, 200.0, 12.0, 0.8)).child(skeleton_bar(p, 260.0, 10.0, 0.55)).child(skeleton_bar(p, 180.0, 10.0, 0.4))
}

fn render_modal(p: &Pal, win: [f32; 2], split: Option<&ShellDialogsSplit>, spec: &'static ModalSpec, title: &'static str, close_label: &'static str) -> Vec<El> {
    let body = match split {
        Some(st) if st.phase != LoadPhase::Initialized && !(st.phase.is_requested() && st.slot.is_failed()) => {
            LazyView::new(&st.slot).region(spec.region_key, title)
                .placeholder(|| modal_skeleton(p, spec.skeleton_key))
                .failed(|err| failed_body(p, spec, close_label, err))
                .ready(|_| modal_skeleton(p, spec.skeleton_key))
                .finish().w_full()
        }
        _ => modal_skeleton(p, spec.skeleton_key),
    };
    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key(spec.card_key).label_static(title).padding(16.0).gap(10.0).modal_tx(true, spec.on_close)
        .child(text(title).font(widgets::BODY_MED).color(p.text)).child(body);
    if spec.fill_card { card = card.w_full().h_full(); }
    widgets::sized_modal(spec.modal_key, p, spec.size, spec.fit, win, card)
}

pub(super) fn render_move_recovery(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let split = slot_tracked(s);
    if split.is_none_or(|st| st.phase == LoadPhase::Idle && st.slot.is_idle()) {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { if move_dialog_open(app) { request_load(app, Some(tx)); } }));
    } else if split.is_some_and(|st| st.phase != LoadPhase::Initialized && st.slot.value().is_some()) {
        schedule_poll_now(s);
    }
    render_modal(p, widgets::dialog_window(cx, s.effective_zoom()), split, &MOVE_MODAL, t!("plugin.details.move.recovery.title"), t!("plugin.details.move.recovery.keep"))
}

pub(crate) fn render_layout_editor(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(split) = slot_tracked(s) else { return Vec::new() };
    if !split.lazy.has_layout() { return Vec::new(); }
    if !layout_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
    let blocked = dock_shown(s, true);
    if !blocked && !s.kernel.overlays.contains(layout_editor::OVERLAY_ID) { schedule_poll_now(s); }
    maybe_sync_layout_escape(s, blocked);
    let clear = !blocked && !popup_is_open(s, true)
        && s.kernel.overlays.top().is_none_or(|e| e.id == layout_editor::OVERLAY_ID || e.id == crate::settings::OVERLAY_ID);
    if (split.phase != LoadPhase::Initialized && split.slot.value().is_some())
        || (split.phase == LoadPhase::Initialized && clear && split.lazy.pending_layout) { schedule_poll_now(s); }
    if blocked { return Vec::new(); }
    render_modal(p, widgets::dialog_window(cx, s.effective_zoom()), Some(split), &LAYOUT_MODAL, t!("navigation.layout.title"), t!("common.cancel"))
}
