//! Shared lazy WebAssembly code-splitting boundary (`#[rune::split("shell_dialogs")]`) for
//! `WorkspaceMoveDialog` (`shell/view/move_recovery`) and New navigation's custom row-layout
//! editor modal (`shell/navigation/layout_editor`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds invoke `*_impl` directly with zero deferral or vtable overhead.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_feature_settings::row_layout::RowLayout;
use opencode_i18n::t;
use opencode_kernel::{AppOverlays, OverlayEntry, OverlayEvent, OverlayKind, Slot};
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker, col, row, text};
use rune_kit::ButtonVariant;

use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::servers::runtime::{active, desired, listed, same_peer_key, signed_out, with_server_no_snap};
use crate::settings::SETTINGS_SCREEN;
use crate::shell::navigation::{NEW_NAV, layout_editor};
use crate::surfaces::split::{LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale, toast_load_failure, wake_app};
use crate::widgets::{self, DialogKind, DialogSize, Fit};
use crate::{App, Route, Source};

const RETRY_COOLDOWN_SECS: f64 = 15.0;
const MOVE_BUTTON_KEYS: &[&str] = &["move-recovery-split-retry", "move-recovery-split-reload", "move-recovery-split-keep"];
static SHELL_DIALOGS_SPLIT: Slot<ShellDialogsSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of 7 plain function pointers returned across `#[rune::split("shell_dialogs")]`.
#[derive(Clone, Copy)]
pub(crate) struct ShellDialogsModule {
    pub(super) move_into: fn(&mut App, ServerKey, String, String, String),
    pub(super) move_keep: fn(&mut App, &mut Tx), pub(super) move_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(super) move_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(crate) layout_open: fn(&mut App, &mut Tx), pub(crate) layout_close: fn(&mut App, &mut Tx),
    pub(crate) layout_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
}
fn build_module() -> ShellDialogsModule {
    ShellDialogsModule {
        move_into: super::move_into_impl, move_keep: super::keep_impl, move_key: super::key_impl, move_view: super::view_impl,
        layout_open: layout_editor::open_impl, layout_close: layout_editor::close_impl, layout_view: layout_editor::view_impl,
    }
}
#[rune::split("shell_dialogs")]
pub(crate) async fn load_shell_dialogs_module() -> ShellDialogsModule { build_module() }
struct ShellDialogsSplit { slot: SplitSlot<ShellDialogsModule>, lazy: State, phase: LoadPhase }
impl Default for ShellDialogsSplit {
    fn default() -> Self { Self { slot: slot(load_shell_dialogs_module), lazy: State::default(), phase: LoadPhase::Idle } }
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
        self.bits.store(bits, Ordering::Release); self.failed.store(false, Ordering::Release); self.armed_gen.store(id, Ordering::Release);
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
    let Some(window) = web_sys::window() else { return; };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return; };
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

fn base_of(s: &App) -> Option<&str> { match Tracked::untracked(&s.source) { Source::Live { server, .. } => Some(server.base.as_str()), Source::Fixture => None } }
fn server_signed_out(key: &ServerKey) -> bool {
    signed_out(key) || listed().iter().any(|e| same_peer_key(&e.key, key) && (e.signed_out || signed_out(&e.key)))
}

struct ServerOrigin { requested: ServerKey, resolved: ServerKey, base: Option<String>, token: Weak<()> }
impl ServerOrigin {
    fn capture_checked_out(s: &App, requested: ServerKey, resolved: ServerKey) -> Self {
        Self { requested, resolved, base: base_of(s).map(str::to_owned), token: s.server_jobs_token() }
    }
    fn capture_for(s: &mut App, server: &ServerKey) -> Option<Self> {
        if server_signed_out(server) { return None; }
        let resolved = s.checkout.resolve_server(server)?;
        if server_signed_out(&resolved) || !same_peer_key(server, &resolved) || *server != resolved { return None; }
        let requested = server.clone();
        let origin = if *s.checkout.active_untracked() == resolved {
            Self::capture_checked_out(s, requested, resolved)
        } else {
            let copy = resolved.clone();
            with_server_no_snap(s, &resolved, move |app| Self::capture_checked_out(app, requested, copy))?
        };
        origin.token.upgrade().is_some().then_some(origin)
    }
    fn is_live_and_signed_in(&self) -> bool {
        self.token.upgrade().is_some() && !signed_out(&self.requested) && !signed_out(&self.resolved)
            && self.requested == self.resolved && same_peer_key(&self.requested, &self.resolved)
            && (self.base.is_none() || (!server_signed_out(&self.requested) && !server_signed_out(&self.resolved)))
    }
    fn matches_active(&self, s: &App) -> bool {
        let cur = s.checkout.active_untracked();
        self.is_live_and_signed_in() && !signed_out(cur) && (self.base.is_none() || !server_signed_out(cur))
            && base_of(s).map(|b| b.trim_end_matches('/')) == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && *cur == self.requested && *cur == self.resolved && same_peer_key(&self.resolved, cur)
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }
    fn matches_shallow(&self, s: &App) -> bool {
        let Some(cur) = self.is_live_and_signed_in().then(|| s.checkout.resolve_server(&self.requested)).flatten() else { return false; };
        let ok = !signed_out(&cur) && (self.base.is_none() || !server_signed_out(&cur))
            && cur == self.requested && cur == self.resolved && same_peer_key(&self.requested, &cur);
        ok && (*s.checkout.active_untracked() != cur || self.matches_active(s))
    }
    fn matches_server(&self, s: &mut App) -> bool {
        if !self.matches_shallow(s) { return false; }
        if *s.checkout.active_untracked() == self.requested { self.matches_active(s) }
        else { with_server_no_snap(s, &self.requested, |app| self.matches_active(app)) == Some(true) }
    }
}

fn active_session_dir(s: &App, tracked: bool) -> Option<String> {
    let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
    let Route::Session { server, id } = route else { return None; };
    if *server != *s.checkout.active_untracked() { return None; }
    s.session_untracked(id).map(|info| info.directory.as_str()).filter(|d| !d.is_empty()).map(str::to_owned)
}

struct UiOrigin { server: ServerOrigin, route: Route, nav_index: usize, session_dir: Option<String> }
impl UiOrigin {
    fn capture_for_page(s: &mut App) -> Option<Box<Self>> {
        s.sync_history();
        let page = { let _paused = Paused::new(); if s.live() { desired(s) } else { s.checkout.active_untracked().clone() } };
        let server = ServerOrigin::capture_for(s, &page)?;
        let session_dir = if *s.checkout.active_untracked() != page {
            with_server_no_snap(s, &page, |app| active_session_dir(app, false))?
        } else { active_session_dir(s, false) };
        Some(Box::new(Self { server, route: Tracked::untracked(&s.route).clone(), nav_index: Tracked::untracked(&s.nav).index(), session_dir }))
    }
    fn nav_matches(&self, s: &App, tracked: bool, settings_open: bool) -> bool {
        if settings_open { return true; }
        let nav = if tracked { &*s.nav } else { Tracked::untracked(&s.nav) };
        let cur = nav.index();
        if cur == self.nav_index { return true; }
        let Some(span) = nav.places().get(cur.min(self.nav_index)..=cur.max(self.nav_index)) else { return false; };
        span.iter().any(|place| place.settings.is_some()) && span.iter().all(|place| place.route == self.route)
    }
    fn matches(&self, s: &App, tracked: bool) -> bool {
        if tracked { let _src = &*s.source; let _act = active(s); }
        let settings_open = is_settings_open(s, tracked);
        let server_ok = if settings_open { self.server.matches_shallow(s) } else { self.server.matches_active(s) };
        let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
        if !server_ok || !same_route || !self.nav_matches(s, tracked, settings_open) { return false; }
        if settings_open && *s.checkout.active_untracked() != self.server.requested { return true; }
        active_session_dir(s, tracked) == self.session_dir
    }
}

struct PendingMove {
    ui: Box<UiOrigin>, server_origin: ServerOrigin, server: ServerKey,
    session: String, project: String, directory: String, show_modal: bool,
}
struct StaleMove { ui: Box<UiOrigin>, server_origin: ServerOrigin }

#[derive(Default)]
struct State {
    schedule_poll: Option<Waker>, stale_waker_set: bool, wake_gate: Arc<WakeGate>,
    pending_move: Option<PendingMove>, stale_move: Option<StaleMove>,
    pending_layout: bool, stale_layout: bool,
    explicit_request: bool, failure_toast_shown: bool, retry_due: Option<f64>,
}
impl State {
    fn has_active_intent(&self) -> bool { self.pending_move.is_some() || self.pending_layout }
    fn has_auto_retry_intent(&self) -> bool { self.pending_move.as_ref().is_some_and(|p| !p.show_modal) }
    fn has_stale_ui(&self) -> bool { self.stale_move.is_some() || self.stale_layout }
    fn has_move(&self) -> bool { self.pending_move.is_some() || self.stale_move.is_some() }
    fn has_move_modal(&self) -> bool { self.pending_move.as_ref().is_some_and(|p| p.show_modal) || self.stale_move.is_some() }
    fn has_layout(&self) -> bool { self.pending_layout || self.stale_layout }
    fn has_eligible(&self, move_ok: bool, layout_ok: bool) -> bool { (move_ok && self.pending_move.is_some()) || (layout_ok && self.pending_layout) }
    fn check_move(&self, s: &App, tracked: bool) -> Option<(bool, bool)> {
        self.pending_move.as_ref().map(|p| (move_origin_valid(s, &p.ui, &p.server_origin, tracked), p.show_modal))
            .or_else(|| self.stale_move.as_ref().map(|p| (move_origin_valid(s, &p.ui, &p.server_origin, tracked), true)))
    }
}

#[derive(Clone, Copy, Default)]
struct DropFlags { move_pending: bool, move_stale: bool, layout_pending: bool, layout_stale: bool, orphan_layout: bool }
impl DropFlags { fn any(self) -> bool { self.move_pending || self.move_stale || self.layout_pending || self.layout_stale || self.orphan_layout } }
#[derive(Clone, Copy, Default)]
struct CloseFlags { move_modal: bool, layout: bool }
impl CloseFlags { fn or(self, o: Self) -> Self { Self { move_modal: self.move_modal || o.move_modal, layout: self.layout || o.layout } } }
#[derive(Clone, Copy)]
enum Outcome { Pending { loading: bool }, Failed { stale: bool, surface: &'static str, show_toast: bool, retry_wake: Option<f64> }, Ready { became_ready: bool } }
enum ReplayBatch { None, Move(Box<PendingMove>), Layout }
struct PollStep { changed: bool, closed: CloseFlags, outcome: Outcome, module: Option<ShellDialogsModule>, replay: ReplayBatch }

fn empty_step(changed: bool, closed: CloseFlags, outcome: Outcome) -> PollStep { PollStep { changed, closed, outcome, module: None, replay: ReplayBatch::None } }
fn is_settings_open(s: &App, tracked: bool) -> bool { if tracked { s.settings_open() } else { s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open()) } }
fn popup_is_open(s: &App, tracked: bool) -> bool { if tracked { s.popup.is_open() } else { Tracked::untracked(&s.popup).is_open() } }
fn move_blocked(s: &App, tracked: bool) -> bool { if tracked { is_settings_open(s, true) || s.dock_shown() } else { let _p = Paused::new(); is_settings_open(s, false) || s.dock_shown() } }
fn move_clear(s: &App, tracked: bool) -> bool { !move_blocked(s, tracked) && !popup_is_open(s, tracked) && s.kernel.overlays.top().is_none_or(|e| e.id == super::OVERLAY_ID) }
fn layout_has_draft(s: &App, tracked: bool) -> bool { if tracked { s.kernel.slots.try_get(&NEW_NAV) } else { s.kernel.slots.try_untracked(&NEW_NAV) }.is_some_and(|n| n.layout_editor.is_some()) }
fn layout_valid(s: &App, tracked: bool) -> bool { is_settings_open(s, tracked) && layout_has_draft(s, tracked) }
fn layout_clear(s: &App, tracked: bool) -> bool {
    is_settings_open(s, tracked) && !popup_is_open(s, tracked)
        && s.kernel.overlays.top().is_none_or(|e| e.id == layout_editor::OVERLAY_ID || e.id == crate::settings::OVERLAY_ID)
}
fn move_origin_valid(s: &App, ui: &UiOrigin, origin: &ServerOrigin, tracked: bool) -> bool { ui.matches(s, tracked) && origin.matches_shallow(s) }
fn is_slot_stale(st: &ShellDialogsSplit) -> bool { matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) }
fn retry_cooldown_elapsed(due: f64, now: f64) -> bool { due.is_finite() && now.is_finite() && (now >= due || due - now > RETRY_COOLDOWN_SECS) }
fn failure_surface(st: &ShellDialogsSplit) -> &'static str {
    match (st.lazy.pending_move.is_some(), st.lazy.pending_layout) { (true, false) => "move recovery", (false, true) => "row layout editor", _ => "shell dialogs" }
}
fn clear_layout_draft(s: &mut App) { if layout_has_draft(s, false) { s.kernel.slots.get_mut(&NEW_NAV).layout_editor = None; } AppOverlays::on_overlay_closed(s, layout_editor::OVERLAY_ID); }
fn apply_closes(s: &mut App, closed: CloseFlags) { if closed.move_modal { AppOverlays::on_overlay_closed(s, super::OVERLAY_ID); } if closed.layout { clear_layout_draft(s); } }
fn push_pending_overlay(s: &mut App, id: &'static str, dismiss_on_escape: bool) {
    let mut entry = OverlayEntry::new(id, OverlayKind::Dialog);
    entry.dismiss_on_escape = dismiss_on_escape;
    let _effects = s.kernel.step_overlay(OverlayEvent::Push(entry));
}
fn sync_overlay_escape(s: &mut App, id: &'static str, allow: bool) { if s.kernel.overlays.top().is_some_and(|t| t.id == id && t.dismiss_on_escape != allow) { push_pending_overlay(s, id, allow); } }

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
fn schedule_if_eligible(s: &App) {
    let (move_ok, layout_ok) = (move_clear(s, false), layout_clear(s, false));
    if slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized && st.lazy.has_eligible(move_ok, layout_ok)) { schedule_poll_now(s); }
}
fn sync_wake_timer_at(s: &App, due: Option<f64>, now: f64) {
    let Some(st) = slot_ref(s) else { return; };
    match st.lazy.schedule_poll.as_ref() { Some(schedule) => arm_deadline(&st.lazy.wake_gate, schedule, due, now), None => st.lazy.wake_gate.disarm() }
}

fn restore_phase_if_idle(st: &mut ShellDialogsSplit) {
    if st.lazy.has_active_intent() || st.lazy.has_stale_ui() || st.phase == LoadPhase::Initialized || matches!(st.phase, LoadPhase::Failed { stale: true }) {
        if !st.lazy.has_auto_retry_intent() {
            st.lazy.retry_due = None;
            if matches!(st.phase, LoadPhase::Failed { .. }) { st.lazy.wake_gate.disarm(); }
        }
        return;
    }
    st.lazy.explicit_request = false; st.lazy.retry_due = None;
    if !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.lazy.wake_gate.disarm();
        st.phase = match slot_failed_stale(&st.slot) {
            Some(true) => LoadPhase::Failed { stale: true },
            Some(false) | None => { st.lazy.failure_toast_shown = false; LoadPhase::Idle }
        };
    }
}
fn mark_stale(st: &mut ShellDialogsSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false; st.lazy.retry_due = None; st.lazy.wake_gate.disarm();
    let mut changed = false;
    if let Some(item) = st.lazy.pending_move.take() {
        if item.show_modal { st.lazy.stale_move = Some(StaleMove { ui: item.ui, server_origin: item.server_origin }); }
        changed = true;
    }
    if std::mem::take(&mut st.lazy.pending_layout) { st.lazy.stale_layout = true; changed = true; }
    !was_stale || changed
}
fn compute_drops(s: &App, st: &ShellDialogsSplit) -> DropFlags {
    let layout_ok = layout_valid(s, false);
    DropFlags {
        move_pending: st.lazy.pending_move.as_ref().is_some_and(|p| !move_origin_valid(s, &p.ui, &p.server_origin, false)),
        move_stale: st.lazy.stale_move.as_ref().is_some_and(|p| !move_origin_valid(s, &p.ui, &p.server_origin, false)),
        layout_pending: st.lazy.pending_layout && !layout_ok,
        layout_stale: st.lazy.stale_layout && !layout_ok,
        orphan_layout: st.phase != LoadPhase::Initialized && !st.lazy.has_layout() && layout_has_draft(s, false),
    }
}
fn drop_invalid(st: &mut ShellDialogsSplit, flags: DropFlags) -> (bool, CloseFlags) {
    let mut changed = false;
    let mut closed = CloseFlags { move_modal: false, layout: flags.orphan_layout };
    if flags.move_pending && let Some(item) = st.lazy.pending_move.take() { changed = true; closed.move_modal |= item.show_modal; }
    if flags.move_stale && st.lazy.stale_move.take().is_some() { changed = true; closed.move_modal = true; }
    if flags.layout_pending && std::mem::take(&mut st.lazy.pending_layout) { changed = true; closed.layout = true; }
    if flags.layout_stale && std::mem::take(&mut st.lazy.stale_layout) { changed = true; closed.layout = true; }
    if changed { restore_phase_if_idle(st); }
    (changed || flags.orphan_layout, closed)
}
fn drive_requested(st: &mut ShellDialogsSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false; };
    if st.slot.is_idle() { st.phase = LoadPhase::Requested { retry: false }; return st.slot.load(tx); }
    if retry && slot_failed_stale(&st.slot) == Some(false) { st.phase = LoadPhase::Requested { retry: false }; return st.slot.retry(tx); }
    false
}

fn request_load(s: &mut App, mut tx: Option<&mut Tx>) {
    if ready_module(s).is_some() { return; }
    ensure_waker(s);
    let (changed, settled, became_stale, surface) = {
        let st = slot_init(s);
        let (mut changed, mut became_stale, surface) = (false, false, failure_surface(st));
        if is_slot_stale(st) {
            became_stale = mark_stale(st);
            changed |= became_stale;
        } else {
            st.lazy.explicit_request = true;
            let retry_now = match st.phase {
                LoadPhase::Idle => Some(slot_failed_stale(&st.slot) == Some(false)),
                LoadPhase::Failed { stale: false } => Some(true),
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => None,
            };
            if let Some(retry) = retry_now {
                if retry { st.lazy.failure_toast_shown = false; st.lazy.retry_due = None; st.lazy.wake_gate.disarm(); }
                st.phase = LoadPhase::Requested { retry };
                changed = true;
            }
            if let Some(tx_ref) = tx.as_deref_mut() { changed |= drive_requested(st, tx_ref); }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale, surface)
    };
    if changed { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
    if became_stale { toast_load_failure(s, surface, true); return; }
    let stay_idle = slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Idle);
    if let Some(tx_ref) = tx {
        if settled && !stay_idle { let _polled = poll(s, tx_ref); } else {
            sync_wake_timer_at(s, slot_ref(s).and_then(|st| st.slot.next_wake_at()), tx_ref.clock());
            if changed { wake_app(s); }
        }
    } else if changed || (settled && !stay_idle) {
        schedule_poll_now(s);
        wake_app(s);
    }
}

fn step_slot(s: &mut App, drops: DropFlags, move_ok: bool, layout_ok: bool, tx: &mut Tx) -> PollStep {
    let st = slot_init(s);
    let (mut changed, closed) = drop_invalid(st, drops);
    if matches!(st.phase, LoadPhase::Failed { stale: false }) && slot_failed_stale(&st.slot) == Some(false)
        && st.lazy.has_auto_retry_intent() && st.lazy.retry_due.is_some_and(|due| retry_cooldown_elapsed(due, tx.clock()))
    {
        st.lazy.retry_due = None; st.phase = LoadPhase::Requested { retry: true }; changed = true;
    }
    if st.phase != LoadPhase::Initialized { changed |= drive_requested(st, tx); changed |= st.slot.poll(tx); }
    if let Some(module) = st.slot.value().copied() {
        let became_ready = st.phase != LoadPhase::Initialized;
        if became_ready {
            st.phase = LoadPhase::Initialized;
            st.lazy.explicit_request = false; st.lazy.failure_toast_shown = false; st.lazy.retry_due = None;
            st.lazy.wake_gate.disarm();
        }
        let stale_closed = CloseFlags { move_modal: st.lazy.stale_move.take().is_some(), layout: std::mem::take(&mut st.lazy.stale_layout) };
        let replay = if layout_ok && std::mem::take(&mut st.lazy.pending_layout) { ReplayBatch::Layout }
            else if move_ok && let Some(item) = st.lazy.pending_move.take() { ReplayBatch::Move(Box::new(item)) }
            else { ReplayBatch::None };
        let had_any = !matches!(replay, ReplayBatch::None) || stale_closed.move_modal || stale_closed.layout;
        return PollStep { changed: changed || became_ready || had_any, closed: closed.or(stale_closed), outcome: Outcome::Ready { became_ready }, module: Some(module), replay };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.lazy.wake_gate.disarm();
        let (had_intent, surface) = (st.lazy.has_active_intent(), failure_surface(st));
        let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_intent && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
        let mut retry_wake = None;
        let cleared = if stale { mark_stale(st) } else {
            st.phase = LoadPhase::Failed { stale: false };
            let now = tx.clock();
            if st.lazy.has_auto_retry_intent() && now.is_finite() {
                let due = if transitioned { now + RETRY_COOLDOWN_SECS } else { st.lazy.retry_due.unwrap_or(now + RETRY_COOLDOWN_SECS) };
                st.lazy.retry_due = Some(due);
                retry_wake = Some(due);
            } else {
                st.lazy.retry_due = None;
            }
            false
        };
        st.lazy.explicit_request = false;
        if transitioned { st.lazy.failure_toast_shown |= show_toast; }
        return empty_step(changed || cleared || transitioned, closed, Outcome::Failed { stale, surface, show_toast, retry_wake });
    }
    let loading = st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
    empty_step(changed, closed, Outcome::Pending { loading })
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if slot_ref(s).is_some_and(|st| st.lazy.has_move_modal()) {
        sync_overlay_escape(s, super::OVERLAY_ID, !move_blocked(s, false));
    }
    let (move_ok, layout_ok, now) = (move_clear(s, false), layout_clear(s, false), tx.clock());
    let Some((needs_step, drops, pending_retry_due)) = slot_ref(s).map(|st| {
        let retry_due = (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.lazy.has_auto_retry_intent())
            .then_some(st.lazy.retry_due).flatten();
        let retry_ready = retry_due.is_some_and(|due| retry_cooldown_elapsed(due, now));
        let needs_step = st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
            || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
            || (st.phase == LoadPhase::Initialized && st.lazy.has_eligible(move_ok, layout_ok))
            || retry_ready;
        (needs_step, compute_drops(s, st), retry_due.filter(|_| !retry_ready))
    }) else { return false; };
    if !needs_step {
        let changed = if drops.any() {
            let (dropped, closed) = slot_mut(s).map_or((false, CloseFlags::default()), |st| drop_invalid(st, drops));
            apply_closes(s, closed);
            if dropped { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
            dropped
        } else { false };
        if let Some(due) = pending_retry_due.filter(|_| !drops.move_pending) { sync_wake_timer_at(s, Some(due), now); tx.wake_at(due); }
        if changed { schedule_if_eligible(s); }
        return changed;
    }
    let step = step_slot(s, drops, move_ok, layout_ok, tx);
    apply_closes(s, step.closed);
    if step.changed { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); }
    match step.outcome {
        Outcome::Pending { loading } => {
            if loading { sync_wake_timer_at(s, slot_ref(s).and_then(|st| st.slot.next_wake_at()), tx.clock()); }
            step.changed
        }
        Outcome::Failed { stale, surface, show_toast, retry_wake } => {
            sync_wake_timer_at(s, retry_wake, tx.clock());
            if let Some(due) = retry_wake { tx.wake_at(due); }
            if show_toast { toast_load_failure(s, surface, stale); }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            let Some(m) = step.module else { return step.changed; };
            let replayed = match step.replay {
                ReplayBatch::None => false,
                ReplayBatch::Move(item) => {
                    if item.show_modal { AppOverlays::on_overlay_closed(s, super::OVERLAY_ID); }
                    if item.ui.matches(s, false) && item.server_origin.matches_server(s) {
                        (m.move_into)(s, item.server, item.session, item.project, item.directory);
                        true
                    } else { false }
                }
                ReplayBatch::Layout => {
                    if layout_valid(s, false) { (m.layout_open)(s, tx); true } else { clear_layout_draft(s); false }
                }
            };
            schedule_if_eligible(s);
            step.changed || became_ready || replayed
        }
    }
}

pub(super) fn has_pending_move(s: &App) -> bool { slot_tracked(s).is_some_and(|st| st.lazy.has_move()) }
pub(super) fn has_pending_move_modal_untracked(s: &App) -> bool { slot_ref(s).is_some_and(|st| st.lazy.has_move_modal()) }
pub(crate) fn has_pending_layout(s: &App) -> bool { slot_tracked(s).is_some_and(|st| st.lazy.has_layout()) }

pub(super) fn request_move_into(s: &mut App, server: ServerKey, sid: String, project: String, directory: String) {
    let Some(show_modal) = with_server_no_snap(s, &server, |app| app.busy(&sid)) else { clear_pending_move(s); return; };
    let Some(server_origin) = ServerOrigin::capture_for(s, &server) else { clear_pending_move(s); return; };
    let Some(ui) = UiOrigin::capture_for_page(s) else { clear_pending_move(s); return; };
    let (is_stale, was_modal, toast_stale) = {
        let st = slot_init(s);
        let (was_modal, was_stale) = (st.lazy.has_move_modal(), matches!(st.phase, LoadPhase::Failed { stale: true }));
        st.lazy.pending_move = None; st.lazy.stale_move = None;
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            if show_modal { st.lazy.stale_move = Some(StaleMove { ui, server_origin }); }
            (true, was_modal, !show_modal || !was_modal || !was_stale)
        } else {
            st.lazy.pending_move = Some(PendingMove { ui, server_origin, server, session: sid, project, directory, show_modal });
            (false, was_modal, false)
        }
    };
    s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT);
    if show_modal {
        let allow_escape = !move_blocked(s, false);
        if was_modal { sync_overlay_escape(s, super::OVERLAY_ID, allow_escape); } else { push_pending_overlay(s, super::OVERLAY_ID, allow_escape); }
    } else if was_modal {
        AppOverlays::on_overlay_closed(s, super::OVERLAY_ID);
    }
    if is_stale { if toast_stale { toast_load_failure(s, "move recovery", true); } return; }
    request_load(s, None);
}

fn remove_pending_move(s: &mut App, modal_only: bool) -> bool {
    let outcome = slot_mut(s).map(|st| {
        let pending = if modal_only { st.lazy.pending_move.take_if(|p| p.show_modal) } else { st.lazy.pending_move.take() };
        let had_stale = st.lazy.stale_move.take().is_some();
        let (had_any, had_modal) = (pending.is_some() || had_stale, pending.is_some_and(|p| p.show_modal) || had_stale);
        if had_any { restore_phase_if_idle(st); }
        (had_any, had_modal)
    });
    let Some((true, had_modal)) = outcome else { return false; };
    s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT);
    if had_modal { AppOverlays::on_overlay_closed(s, super::OVERLAY_ID); }
    had_modal
}
pub(super) fn clear_pending_move(s: &mut App) { let _had_modal = remove_pending_move(s, false); }
pub(super) fn dismiss_pending_move(s: &mut App, tx: &mut Tx) -> bool {
    let had_modal = remove_pending_move(s, true);
    if had_modal { tx.instant(); schedule_if_eligible(s); }
    had_modal
}

pub(crate) fn request_layout_open(s: &mut App, tx: &mut Tx) {
    if !is_settings_open(s, false) { return; }
    let Some(was_draft) = s.kernel.slots.try_untracked(&NEW_NAV).map(|n| n.layout_editor.is_some()) else { return; };
    if !was_draft { s.kernel.slots.get_mut(&NEW_NAV).layout_editor = Some(RowLayout::default()); }
    let (is_stale, was_open, toast_stale) = {
        let st = slot_init(s);
        let (was_open, was_stale) = (st.lazy.has_layout(), matches!(st.phase, LoadPhase::Failed { stale: true }));
        st.lazy.pending_layout = false; st.lazy.stale_layout = false;
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            st.lazy.stale_layout = true;
            (true, was_open, !was_open || !was_stale)
        } else {
            st.lazy.pending_layout = true;
            (false, was_open, false)
        }
    };
    s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT);
    if !was_open || !s.kernel.overlays.contains(layout_editor::OVERLAY_ID) { push_pending_overlay(s, layout_editor::OVERLAY_ID, true); }
    tx.instant();
    if is_stale { if toast_stale { toast_load_failure(s, "row layout editor", true); } return; }
    request_load(s, Some(tx));
}
pub(crate) fn cancel_pending_layout(s: &mut App) -> bool {
    let cleared = slot_mut(s).is_some_and(|st| {
        let had = std::mem::take(&mut st.lazy.pending_layout) | std::mem::take(&mut st.lazy.stale_layout);
        if had { restore_phase_if_idle(st); }
        had
    });
    if cleared { s.kernel.slots.touch(&SHELL_DIALOGS_SPLIT); schedule_if_eligible(s); }
    cleared
}

fn retry_move(s: &mut App, tx: &mut Tx) {
    let valid = slot_ref(s).and_then(|st| st.lazy.pending_move.as_ref()).is_some_and(|p| move_origin_valid(s, &p.ui, &p.server_origin, false));
    if valid { request_load(s, Some(tx)); } else { super::keep(s, tx); }
}
fn retry_layout(s: &mut App, tx: &mut Tx) {
    if slot_ref(s).is_some_and(|st| st.lazy.pending_layout) && layout_valid(s, false) { request_load(s, Some(tx)); }
    else { layout_editor::close(s, tx); }
}

pub(super) fn move_pending_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some((valid, show_modal)) = slot_ref(s).and_then(|st| st.lazy.check_move(s, false)) else { return false; };
    if !valid { clear_pending_move(s); return false; }
    if !show_modal { return false; }
    if move_blocked(s, false) || popup_is_open(s, false) || s.kernel.overlays.top().is_some_and(|top| top.id != super::OVERLAY_ID) {
        sync_overlay_escape(s, super::OVERLAY_ID, !move_blocked(s, false));
        return false;
    }
    if ev.key == Key::Escape { let _dismissed = dismiss_pending_move(s, tx); return true; }
    let on_btn = tx.focused().is_some_and(|k| MOVE_BUTTON_KEYS.contains(&k));
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    match &ev.key {
        Key::Enter => !(ev.mods.alt || ev.mods.logo) && !(on_btn && plain && !ev.mods.shift),
        Key::Text(txt) => plain && !(on_btn && txt == " ") && txt.chars().any(|c| !c.is_control()),
        _ => false,
    }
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
fn render_modal(p: &Pal, win: [f32; 2], split: &ShellDialogsSplit, spec: &'static ModalSpec, title: &'static str, close_label: &'static str) -> Vec<El> {
    let body = if split.phase == LoadPhase::Initialized || (split.phase.is_requested() && split.slot.is_failed()) {
        modal_skeleton(p, spec.skeleton_key)
    } else {
        LazyView::new(&split.slot).region(spec.region_key, title)
            .placeholder(|| modal_skeleton(p, spec.skeleton_key))
            .failed(|err| failed_body(p, spec, close_label, err))
            .ready(|_| modal_skeleton(p, spec.skeleton_key))
            .finish().w_full()
    };
    let mut card = widgets::dialog_card(p, DialogKind::Form)
        .key(spec.card_key).label_static(title).padding(16.0).gap(10.0).modal_tx(true, spec.on_close)
        .child(text(title).font(widgets::BODY_MED).color(p.text)).child(body);
    if spec.fill_card { card = card.w_full().h_full(); }
    widgets::sized_modal(spec.modal_key, p, spec.size, spec.fit, win, card)
}

pub(super) fn render_move_recovery(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(split) = slot_tracked(s) else { return Vec::new(); };
    let Some((valid, show_modal)) = split.lazy.check_move(s, true) else { return Vec::new(); };
    if !valid { schedule_poll_now(s); return Vec::new(); }
    let blocked = move_blocked(s, true);
    if show_modal && s.kernel.overlays.top().is_some_and(|t| t.id == super::OVERLAY_ID && t.dismiss_on_escape == blocked) { schedule_poll_now(s); }
    let clear = !blocked && !popup_is_open(s, true) && s.kernel.overlays.top().is_none_or(|e| e.id == super::OVERLAY_ID);
    if (split.phase != LoadPhase::Initialized && split.slot.value().is_some())
        || (split.phase == LoadPhase::Initialized && clear && split.lazy.pending_move.is_some()) { schedule_poll_now(s); }
    if !show_modal || blocked { return Vec::new(); }
    render_modal(p, widgets::dialog_window(cx, s.effective_zoom()), split, &MOVE_MODAL, t!("plugin.details.move.recovery.title"), t!("plugin.details.move.recovery.keep"))
}
pub(crate) fn render_layout_editor(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(split) = slot_tracked(s) else { return Vec::new(); };
    if !split.lazy.has_layout() { return Vec::new(); }
    if !layout_valid(s, true) { schedule_poll_now(s); return Vec::new(); }
    if (split.phase != LoadPhase::Initialized && split.slot.value().is_some())
        || (split.phase == LoadPhase::Initialized && layout_clear(s, true) && split.lazy.pending_layout) { schedule_poll_now(s); }
    render_modal(p, widgets::dialog_window(cx, s.effective_zoom()), split, &LAYOUT_MODAL, t!("navigation.layout.title"), t!("common.cancel"))
}
