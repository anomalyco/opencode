//! Lazy WebAssembly code-splitting boundary (`#[rune::split("notifications")]`) for
//! `opencode-feature-notifications`, `<App as NotificationsHost>`, `NOTIFIER` slot
//! initialization, `rune-notify` calls, and the Service Worker `showNotification` fallback.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds bypass this module completely. `NotificationsFeature::register` installs
//! only the lightweight Service Worker `message` listener plus `setup_waker` / `on_close` hooks
//! before Frame 0, leaving [`NOTIFICATIONS_SPLIT`] and `NOTIFIER` unallocated while idle.
//!
//! Cleanup hooks (`seen`, `seen_if_shown`, `seen_routed`, `answered`, `forget_server`, `quitting`,
//! `has_ready_wait`) stay zero-load while unloaded, pruning matching queued items and closing
//! matching Service Worker tags when permission is granted. Loading starts only when an eligible
//! notification event or resync item arrives (permission granted, window unfocused) or when a
//! Service Worker `NOTIFICATION_CLICK` message arrives.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kernel::Slot;
use opencode_kit::model::Pending;
use opencode_kit::servers::ServerKey;
use opencode_runtime::NotifyKinds;
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tracked, Tx, WakeKey, Waker};
use serde_json::Value;

use crate::App;
use crate::events::{Claim, StreamEvent};
use crate::jobs::Apply;
use crate::servers::runtime::{same_peer_key, with_server_no_snap};
use crate::surfaces::split::{LoadPhase, push_bounded, slot_failed_stale, toast_load_failure, wake_app};

/// Unique even ASCII `WakeKey` (`b"notify_p"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1`
/// hashed keys, dynamic `0x0100_...`/`0x0200_...` allocators, `actions::WAIT_WAKE_KEY`, and all
/// other split wake keys).
const NOTIFICATIONS_WAKE_KEY: WakeKey = WakeKey::new(0x6e6f_7469_6679_5f70);
const SURFACE_NAME: &str = "notifications";
/// Matches `rune_notify::model::ACTION` without referencing `rune_notify` while unloaded.
const ACTION_INFO_KEY: &str = "rune.action";
const RETRY_BASE_SECS: f64 = 5.0;
const RETRY_MAX_SECS: f64 = 60.0;

/// Per-window split slot (`0` new `App` fields; allocated lazily on first eligible demand).
static NOTIFICATIONS_SPLIT: Slot<NotificationsSplit> = Slot::new_untracked_mut();

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static SW_CLICKS: RefCell<VecDeque<PendingSwClick>> = const { RefCell::new(VecDeque::new()) };
    static REQUEST_PERMISSION_FN: Cell<Option<fn()>> = const { Cell::new(None) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("notifications")]`.
#[derive(Clone, Copy)]
pub(super) struct NotificationsModule {
    pub(super) init: fn(&mut App),
    pub(super) poll: fn(&mut App, &mut Tx) -> bool,
    pub(super) event: fn(&mut App, &StreamEvent, &str),
    pub(super) replay_event: fn(&mut App, &str, &Value, &str, bool),
    pub(super) notify_resync_request: fn(&mut App, &Pending) -> bool,
    pub(super) notify_resync_session: fn(&mut App, &str, bool) -> bool,
    pub(super) seen: fn(&mut App, &str),
    pub(super) seen_if_shown: fn(&mut App, &str),
    pub(super) seen_routed: fn(&mut App),
    pub(super) answered: fn(&mut App, &str),
    pub(super) forget_server: fn(&App, &ServerKey),
    pub(super) has_ready_wait: fn(&App) -> bool,
    pub(super) quitting: fn(&mut App),
    pub(super) deliver_sw_click: fn(String, Vec<(String, String)>),
}

mod loader {
    use opencode_feature_notifications::Notifier;
    use crate::App;
    use super::{NotificationsModule, REQUEST_PERMISSION_FN};

    fn deliver_sw_click_impl(id: String, info: Vec<(String, String)>) {
        opencode_feature_notifications::clicked(&rune_notify::Click { id, info });
    }
    fn request_permission_impl() {
        rune_notify::permission(|current| {
            if current == rune_notify::Permission::NotDetermined { rune_notify::request_permission(|_| {}); }
        });
    }
    fn init_impl(s: &mut App) {
        if s.kernel.slots.try_untracked(&super::super::NOTIFIER).is_none() {
            s.kernel.slots.insert(&super::super::NOTIFIER, Notifier::default());
        }
        super::super::web_sw::install_fallback();
        super::super::web_sw::install_listener();
        super::super::web_sw::set_click_handler(Some(deliver_sw_click_impl));
        REQUEST_PERMISSION_FN.set(Some(request_permission_impl));
    }
    fn build_module() -> NotificationsModule {
        NotificationsModule {
            init: init_impl,
            poll: |s, tx| opencode_feature_notifications::poll(s, tx),
            event: super::super::event_impl,
            replay_event: |app, ty, data, sid, rc| {
                let _posted = opencode_feature_notifications::notify_event(app, ty, data, sid, rc, &mut |w| w);
            },
            notify_resync_request: |s, p| opencode_feature_notifications::notify_resync_request(s, p),
            notify_resync_session: |s, sid, failed| opencode_feature_notifications::notify_resync_session(s, sid, failed),
            seen: |s, session| opencode_feature_notifications::seen(s, session),
            seen_if_shown: |s, session| opencode_feature_notifications::seen_if_shown(s, session),
            seen_routed: super::super::seen_routed_impl,
            answered: |s, id| opencode_feature_notifications::answered(s, id),
            forget_server: super::super::forget_server_impl,
            has_ready_wait: super::super::has_ready_wait_impl,
            quitting: |s| opencode_feature_notifications::quitting(s),
            deliver_sw_click: deliver_sw_click_impl,
        }
    }
    #[rune::split("notifications")]
    pub(super) async fn load_notifications_module() -> NotificationsModule { build_module() }
}

/// Exact server checkout key and live `ServerJobs` generation token (`Weak::ptr_eq`).
struct ServerStamp { key: ServerKey, token: Weak<()> }
impl ServerStamp {
    fn capture_active(s: &App) -> Self { Self { key: s.checkout.active_untracked().clone(), token: s.server_jobs_token() } }
    fn is_alive(&self) -> bool { self.token.upgrade().is_some() }
    fn matches_active(&self, s: &App) -> bool {
        *s.checkout.active_untracked() == self.key && self.is_alive() && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }
    fn belongs_to_server(&self, server: &ServerKey) -> bool { !self.is_alive() || same_peer_key(&self.key, server) }
    fn with_live<R>(&self, s: &mut App, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        self.token.upgrade()?;
        if *s.checkout.active_untracked() == self.key { return self.matches_active(s).then(|| f(s)); }
        with_server_no_snap(s, &self.key, |app| self.matches_active(app).then(|| f(app))).flatten()
    }
}

struct PendingEntry { origin: ServerStamp, kind: PendingKind }
enum PendingKind {
    Event { ty: &'static str, data: Arc<Value>, sid: String, req_id: Option<String>, running_child: bool },
    ResyncRequest(Box<Pending>),
    ResyncSession { sid: String, failed: bool },
}
impl PendingEntry {
    fn request_id(&self) -> Option<&str> {
        match &self.kind {
            PendingKind::Event { req_id, .. } => req_id.as_deref(),
            PendingKind::ResyncRequest(pending) => Some(pending.id()),
            PendingKind::ResyncSession { .. } => None,
        }
    }
    fn run_session(&self) -> Option<&str> {
        match &self.kind {
            PendingKind::Event { req_id: None, sid, .. } | PendingKind::ResyncSession { sid, .. } => Some(sid.as_str()),
            PendingKind::Event { req_id: Some(_), .. } | PendingKind::ResyncRequest(_) => None,
        }
    }
}

fn push_pending_entry(queue: &mut VecDeque<PendingEntry>, entry: PendingEntry) -> bool {
    queue.retain(|e| e.origin.is_alive());
    let key = &entry.origin.key;
    if let Some(req_id) = entry.request_id() {
        if queue.iter().any(|e| e.request_id() == Some(req_id) && same_peer_key(&e.origin.key, key)) { return false; }
    } else if let Some(sid) = entry.run_session()
        && let Some(pos) = queue.iter().position(|e| e.run_session() == Some(sid) && same_peer_key(&e.origin.key, key))
    {
        let _removed = queue.remove(pos);
    }
    let _evicted = push_bounded(queue, entry);
    true
}

struct PendingSwClick { id: String, info: Vec<(String, String)> }
impl PendingSwClick {
    fn get(&self, key: &str) -> Option<&str> { self.info.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()) }
    fn is_actionable_for(&self, own_base: Option<&str>, server: &ServerKey, req_id: Option<&str>) -> bool {
        if matches!(self.get("kind"), Some("plugin" | "extension"))
            || self.get(ACTION_INFO_KEY).is_none()
            || self.get("request").is_none_or(|r| req_id.is_some_and(|want| r != want))
        { return false; }
        let from = self.get("server").unwrap_or("");
        let target = if from.is_empty() || own_base == Some(from) { ServerKey::SIDECAR } else { from };
        server.as_str() == target
    }
}

#[derive(Default)]
struct Flags {
    wake_armed: Cell<bool>, needs_cancel_wake: Cell<bool>, wanted: Cell<bool>, explicit_request: Cell<bool>,
    stale_waker_set: bool, closed: bool, failure_toast_shown: bool, stale_toast_shown: bool,
}
struct NotificationsSplit {
    slot: SplitSlot<NotificationsModule>, phase: LoadPhase, schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>, flags: Flags, retry_after: Option<f64>, retry_attempt: u32,
    pending: RefCell<VecDeque<PendingEntry>>,
}
impl Default for NotificationsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_notifications_module).with_wake_key(NOTIFICATIONS_WAKE_KEY),
            phase: LoadPhase::Idle, schedule_poll: None, wake_gate: Arc::default(), flags: Flags::default(),
            retry_after: None, retry_attempt: 0, pending: RefCell::new(VecDeque::new()),
        }
    }
}

// Keep `NotificationsModule` and `VecDeque<PendingEntry>` outside `Outcome` (scalar-only).
#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }
struct PollStep { outcome: Outcome, module: Option<NotificationsModule>, pending: VecDeque<PendingEntry> }
fn empty_step(outcome: Outcome) -> PollStep { PollStep { outcome, module: None, pending: VecDeque::new() } }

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

fn backoff_secs(attempt: u32) -> f64 { (RETRY_BASE_SECS * f64::from(1u32 << attempt.min(4))).min(RETRY_MAX_SECS) }
fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
#[inline] fn slot_ref(s: &App) -> Option<&NotificationsSplit> { s.kernel.slots.try_untracked(&NOTIFICATIONS_SPLIT) }
#[inline] fn slot_mut(s: &mut App) -> Option<&mut NotificationsSplit> { s.kernel.slots.try_get_mut_untracked(&NOTIFICATIONS_SPLIT) }
#[inline] fn slot_init(s: &mut App) -> &mut NotificationsSplit { s.kernel.slots.get_or_default_mut_untracked(&NOTIFICATIONS_SPLIT) }
#[inline] pub(super) fn ready_module(s: &App) -> Option<NotificationsModule> {
    let st = slot_ref(s)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}
#[inline] fn is_slot_stale(st: &NotificationsSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}
/// `LazySlot::is_loading()` stays `true` during `Phase::Backoff`, so exclude `is_waiting_retry()`
/// from both active-load checks and `phase.is_requested()` driving.
#[inline] fn is_actively_loading(st: &NotificationsSplit) -> bool { st.slot.is_loading() && !st.slot.is_waiting_retry() }
#[inline] fn can_start_slot(st: &NotificationsSplit, failed_stale: Option<bool>) -> bool {
    !st.slot.is_loading() && !st.slot.is_waiting_retry() && (st.slot.is_idle() || failed_stale == Some(false))
}
#[inline] fn has_queued_sw_clicks() -> bool { SW_CLICKS.with_borrow(|q| !q.is_empty()) }
fn clear_sw_clicks() { SW_CLICKS.with_borrow_mut(VecDeque::clear); }
fn take_sw_clicks() -> VecDeque<PendingSwClick> { SW_CLICKS.with_borrow_mut(std::mem::take) }
fn schedule_cleanup(s: &App) { let _paused = Paused::new(); s.later(Box::new(drain_cancel_wake)); }

fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = { let _paused = Paused::new(); Mutex::new(s.deliverer()) };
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
        { scheduled = true; return; }
        let _resolved = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
    });
    if !scheduled { gate.mark_failed(id); return; }
    wasm_bindgen_futures::spawn_local(async move {
        let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) { schedule(); }
    });
}

fn ensure_waker(s: &mut App) {
    let (needs_poll, needs_stale) = slot_ref(s)
        .map_or((true, true), |st| (st.schedule_poll.is_none(), !st.flags.stale_waker_set));
    if !needs_poll && !needs_stale { return; }
    let Some(window_waker) = Tracked::untracked(&s.waker).clone() else { return };
    if needs_stale { rune::split::set_stale_build_waker(window_waker); }
    let schedule = needs_poll.then(|| {
        HOST_WAKE.with(|cell| cell.borrow().clone()).unwrap_or_else(|| {
            let created = build_poll_waker(s, poll_slot);
            HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&created)));
            created
        })
    });
    let st = slot_init(s);
    if needs_stale { st.flags.stale_waker_set = true; }
    if let Some(schedule) = schedule { st.schedule_poll = Some(Arc::clone(&schedule)); st.slot.set_waker(schedule); }
}

fn wake_poll_now(s: &App) {
    let schedule = slot_ref(s).and_then(|st| st.schedule_poll.clone())
        .or_else(|| HOST_WAKE.with(|cell| cell.borrow().clone()));
    if let Some(schedule) = schedule { schedule(); }
}

fn drain_cancel_wake(s: &mut App, tx: &mut Tx) {
    if !slot_ref(s).is_some_and(|st| st.flags.needs_cancel_wake.replace(false)) { return; }
    if let Some(st) = slot_ref(s) { st.wake_gate.disarm(); st.flags.wake_armed.set(false); }
    tx.cancel_wake(NOTIFICATIONS_WAKE_KEY);
}

fn schedule_cancel_if_armed(s: &App) {
    let need = slot_ref(s).is_some_and(|st| {
        (st.flags.wake_armed.get() || st.slot.next_wake_at().is_some()) && !st.flags.needs_cancel_wake.replace(true)
    });
    if need { schedule_cleanup(s); }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        st.flags.wake_armed.set(valid.is_some());
        if valid.is_some() { st.flags.needs_cancel_wake.set(false); }
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    if let Some(d) = valid {
        tx.wake_at_key(NOTIFICATIONS_WAKE_KEY, d);
    } else {
        tx.cancel_wake(NOTIFICATIONS_WAKE_KEY);
    }
}

fn disarm_if_unwanted(s: &App, st: &NotificationsSplit) {
    if !st.pending.borrow().is_empty() || has_queued_sw_clicks() { return; }
    st.flags.wanted.set(false);
    st.flags.explicit_request.set(false);
    if !is_actively_loading(st) { st.wake_gate.disarm(); schedule_cancel_if_armed(s); }
}

fn clear_for_failure(st: &mut NotificationsSplit, stale: bool) {
    st.phase = LoadPhase::Failed { stale };
    st.flags.wanted.set(false);
    st.flags.needs_cancel_wake.set(false);
    st.wake_gate.disarm();
    st.pending.borrow_mut().clear();
    if stale { (st.retry_after, st.retry_attempt) = (None, 0); }
}

fn settle_failure(st: &mut NotificationsSplit, stale: bool, has_sw_click: bool, now: f64) -> PollStep {
    clear_for_failure(st, stale);
    let explicit = st.flags.explicit_request.replace(false) || (stale && has_sw_click);
    let shown = if stale { &mut st.flags.stale_toast_shown } else { &mut st.flags.failure_toast_shown };
    let show_toast = explicit && !std::mem::replace(shown, true);
    if !stale {
        st.retry_after = now.is_finite().then(|| now + backoff_secs(st.retry_attempt)).filter(|d| d.is_finite());
        st.retry_attempt = st.retry_attempt.saturating_add(1);
    }
    empty_step(Outcome::Failed { stale, show_toast })
}

fn arm_retry_phase(st: &mut NotificationsSplit, reset_attempt: bool) {
    (st.retry_after, st.flags.failure_toast_shown) = (None, false);
    if reset_attempt { st.retry_attempt = 0; }
    st.wake_gate.disarm();
    st.phase = LoadPhase::Requested { retry: true };
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker and stale-build waker before Frame 0,
/// leaving [`NOTIFICATIONS_SPLIT`] unallocated while idle.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    CLOSED.set(false);
    rune::split::set_stale_build_waker(waker);
    let schedule = build_poll_waker(s, poll_slot);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&schedule)));
    let pending_slot = slot_mut(s).is_some_and(|st| {
        (st.flags.closed, st.flags.stale_waker_set) = (false, true);
        st.flags.needs_cancel_wake.set(false);
        st.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(Arc::clone(&schedule));
        let (want, failed_stale) = (st.flags.wanted.get(), slot_failed_stale(&st.slot));
        let can_drive = want && st.phase.is_requested() && can_start_slot(st, failed_stale);
        let has_items = !st.pending.borrow().is_empty();
        can_drive || is_actively_loading(st) || (want && st.slot.is_waiting_retry())
            || st.slot.value().is_some() || (want && failed_stale.is_some()) || has_items
    });
    if pending_slot || has_queued_sw_clicks() { schedule(); }
}

/// Drops queued items, disarms timers, detaches wakers, and schedules a cleanup-only wake cancel.
pub(super) fn on_close(s: &mut App) {
    CLOSED.set(true);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
    REQUEST_PERMISSION_FN.set(None);
    super::web_sw::set_click_handler(None);
    clear_sw_clicks();
    let had_slot = slot_mut(s).is_some_and(|st| {
        (st.flags.closed, st.retry_after, st.retry_attempt) = (true, None, 0);
        st.flags.wanted.set(false);
        st.flags.explicit_request.set(false);
        st.wake_gate.disarm();
        st.slot.clear_waker();
        st.schedule_poll = None;
        st.pending.borrow_mut().clear();
        true
    });
    if had_slot { schedule_cancel_if_armed(s); }
}

pub(super) fn clear_pending_for_quit(s: &App) {
    clear_sw_clicks();
    if let Some(st) = slot_ref(s) { st.pending.borrow_mut().clear(); disarm_if_unwanted(s, st); }
}

pub(super) fn request_permission() {
    if let Some(run) = REQUEST_PERMISSION_FN.get() { run(); return; }
    super::web_sw::request_permission_if_default();
}

pub(super) fn enqueue_sw_click(id: String, info: Vec<(String, String)>) {
    if CLOSED.get() { return; }
    SW_CLICKS.with_borrow_mut(|q| { let _evicted = push_bounded(q, PendingSwClick { id, info }); });
    let wake = HOST_WAKE.with(|cell| cell.borrow().clone());
    if let Some(wake) = wake { wake(); }
}

fn prune_sw_clicks(server: &ServerKey, req_id: Option<&str>) {
    if !has_queued_sw_clicks() { return; }
    let own_base = crate::servers::runtime::own_server().map(|srv| srv.base);
    SW_CLICKS.with_borrow_mut(|q| q.retain(|c| !c.is_actionable_for(own_base.as_deref(), server, req_id)));
}

fn prune_pending(s: &App, keep: impl Fn(&PendingEntry) -> bool) {
    let Some(st) = slot_ref(s) else { return };
    st.pending.borrow_mut().retain(keep);
    disarm_if_unwanted(s, st);
}

/// Matches `opencode_feature_notifications::note_os_id` without referencing that crate while unloaded.
fn note_os_id(prefix: &str, server: &str, id: &str) -> String {
    if server.is_empty() || server == ServerKey::SIDECAR {
        return format!("{prefix}-{id}");
    }
    let hash = server.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{prefix}-{hash:016x}-{id}")
}
pub(super) fn can_close_sw(s: &App) -> bool {
    !CLOSED.get() && s.persists() && !crate::headless() && super::web_sw::is_granted()
}
fn close_unloaded_tag(s: &App, prefix: &str, server: &ServerKey, id: &str) {
    if can_close_sw(s) {
        super::web_sw::close_tag(&note_os_id(prefix, server.as_str(), id));
    }
}

pub(super) fn has_pending_session_items(s: &App) -> bool {
    slot_ref(s).is_some_and(|st| st.pending.borrow().iter().any(|e| e.run_session().is_some()))
}
pub(super) fn drop_pending_for_session(s: &App, server: &ServerKey, session: &str) {
    if !session.is_empty() {
        prune_pending(s, |e| e.origin.is_alive() && !(e.run_session() == Some(session) && same_peer_key(&e.origin.key, server)));
        close_unloaded_tag(s, "run", server, session);
    }
}
pub(super) fn drop_pending_for_request(s: &App, server: &ServerKey, id: &str) {
    if !id.is_empty() {
        prune_sw_clicks(server, Some(id));
        prune_pending(s, |e| e.origin.is_alive() && !(e.request_id() == Some(id) && same_peer_key(&e.origin.key, server)));
        close_unloaded_tag(s, "req", server, id);
    }
}
pub(super) fn forget_server(s: &App, server: &ServerKey) {
    prune_sw_clicks(server, None);
    prune_pending(s, |e| !e.origin.belongs_to_server(server));
}

fn can_enqueue(s: &App, now: f64) -> bool {
    if CLOSED.get() { return false; }
    let Some(st) = slot_ref(s) else { return true };
    if st.flags.closed || st.phase == LoadPhase::Initialized || is_slot_stale(st) { return false; }
    !(matches!(st.phase, LoadPhase::Failed { stale: false }) && now.is_finite() && st.retry_after.is_some_and(|d| now < d))
}
fn can_post_unloaded(s: &App) -> bool {
    s.persists() && !crate::headless() && can_enqueue(s, *s.clock) && !crate::windows::app_focused(s) && super::web_sw::is_granted()
}
fn is_hidden_or_silenced(s: &App, sid: &str) -> bool {
    let active = crate::servers::runtime::active(s);
    crate::servers::registry::is_hidden(s, active) || crate::session_menu::preferences::silenced(s, active, sid)
}
fn form_kind_enabled(kind: &str, prefs: NotifyKinds) -> bool {
    match kind { "question" | "mcp-elicitation" => prefs.questions, "websearch.provider" => prefs.permissions, _ => false }
}
fn request_eligible(s: &App, req_id: &str, asker: &str, check_auto: bool) -> bool {
    !req_id.is_empty()
        && Tracked::untracked(&s.pending).iter().any(|p| p.id() == req_id)
        && !(check_auto && s.auto_accepts(asker))
        && !is_hidden_or_silenced(s, asker)
        && (s.session_alert_title(asker).is_some() || s.session_alert_title(s.root_of(asker)).is_some())
}

fn request_load(s: &mut App) {
    if ready_module(s).is_some() || CLOSED.get() || slot_ref(s).is_some_and(|st| st.flags.closed) { return; }
    ensure_waker(s);
    let now = *s.clock;
    let (became_stale, should_wake) = {
        let st = slot_init(s);
        if is_slot_stale(st) {
            clear_for_failure(st, true);
            st.flags.explicit_request.set(false);
            (true, false)
        } else {
            st.flags.wanted.set(true);
            let failed_stale = slot_failed_stale(&st.slot);
            if failed_stale == Some(false)
                && matches!(st.phase, LoadPhase::Idle | LoadPhase::Failed { stale: false } | LoadPhase::Requested { .. })
            {
                arm_retry_phase(st, false);
            } else if st.phase == LoadPhase::Idle {
                st.phase = LoadPhase::Requested { retry: false };
            }
            let waiting_retry = st.slot.is_waiting_retry();
            let can_drive = st.phase.is_requested() && can_start_slot(st, failed_stale);
            let settled = st.slot.value().is_some() || st.slot.is_failed();
            let backoff_due = waiting_retry && is_due(st.slot.next_wake_at(), now);
            let unarmed_timer = (waiting_retry || is_actively_loading(st)) && !st.flags.wake_armed.get();
            (false, can_drive || settled || backoff_due || unarmed_timer)
        }
    };
    if became_stale { clear_sw_clicks(); schedule_cancel_if_armed(s); return; }
    if should_wake { wake_poll_now(s); }
}

fn enqueue_pending(s: &mut App, kind: PendingKind) -> bool {
    if !can_enqueue(s, *s.clock) { return false; }
    let entry = PendingEntry { origin: ServerStamp::capture_active(s), kind };
    let pushed = push_pending_entry(&mut slot_init(s).pending.borrow_mut(), entry);
    if !pushed { return false; }
    request_load(s);
    true
}

pub(super) fn enqueue_event(app: &mut App, e: &StreamEvent, sid: &str) {
    if e.notice.get() != Claim::Open { return; }
    let prefs = Tracked::untracked(&app.settings).notify;
    let ty: &'static str = match e.ty.as_ref() {
        "session.execution.succeeded" if prefs.agent && !e.done.running_child => "session.execution.succeeded",
        "session.execution.failed" if prefs.errors => "session.execution.failed",
        "permission.asked" if prefs.permissions => "permission.asked",
        "form.created" => "form.created",
        _ => return,
    };
    let form = if e.data["form"].is_object() { &e.data["form"] } else { &e.data };
    let req_id = if ty == "permission.asked" || ty == "form.created" {
        if ty == "form.created" && !form["metadata"]["kind"].as_str().is_some_and(|k| form_kind_enabled(k, prefs)) { return; }
        let id = form["id"].as_str().unwrap_or("");
        if id.is_empty() { return; }
        Some(id)
    } else {
        None
    };
    if !can_post_unloaded(app) || is_hidden_or_silenced(app, sid) { return; }
    if let Some(id) = req_id {
        let asker = form["sessionID"].as_str().or(e.data["sessionID"].as_str()).unwrap_or(sid);
        let check_auto = ty == "permission.asked" && e.data["metadata"]["required"].as_bool() != Some(true);
        if !request_eligible(app, id, asker, check_auto) { return; }
    } else if !app.session_untracked(sid).is_none_or(|i| i.parent.is_none()) || app.session_alert_title(sid).is_none() {
        return;
    }
    let kind = PendingKind::Event { ty, data: Arc::clone(&e.data), sid: sid.to_owned(), req_id: req_id.map(str::to_owned), running_child: e.done.running_child };
    if enqueue_pending(app, kind) { let _claimed = StreamEvent::take(&e.notice, true); }
}

pub(super) fn enqueue_resync_request(s: &mut App, pending: &Pending) -> bool {
    let prefs = Tracked::untracked(&s.settings).notify;
    let (asker, check_auto) = match pending {
        Pending::Permission { session, required, .. } if prefs.permissions => (session.as_str(), !*required),
        Pending::Form { session, kind, .. } if kind.as_deref().is_some_and(|k| form_kind_enabled(k, prefs)) => (session.as_str(), false),
        Pending::Permission { .. } | Pending::Form { .. } => return false,
    };
    if !can_post_unloaded(s) || !request_eligible(s, pending.id(), asker, check_auto) { return false; }
    enqueue_pending(s, PendingKind::ResyncRequest(Box::new(pending.clone())))
}

pub(super) fn enqueue_resync_session(s: &mut App, sid: &str, failed: bool) -> bool {
    let prefs = Tracked::untracked(&s.settings).notify;
    let enabled = if failed { prefs.errors } else { prefs.agent };
    if !enabled || !can_post_unloaded(s) || is_hidden_or_silenced(s, sid)
        || !s.session_untracked(sid).is_none_or(|i| i.parent.is_none()) || s.session_alert_title(sid).is_none()
    { return false; }
    enqueue_pending(s, PendingKind::ResyncSession { sid: sid.to_owned(), failed })
}

fn drive_requested(st: &mut NotificationsSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false };
    let failed_stale = slot_failed_stale(&st.slot);
    if !st.flags.wanted.get() || !can_start_slot(st, failed_stale) { return false; }
    if st.slot.is_idle() { st.phase = LoadPhase::Requested { retry: false }; return st.slot.load(tx); }
    if retry && failed_stale == Some(false) { st.phase = LoadPhase::Requested { retry: false }; return st.slot.retry(tx); }
    false
}

fn needs_poll_step(st: &NotificationsSplit, has_sw_click: bool, now: f64) -> bool {
    if st.phase == LoadPhase::Initialized { return false; }
    let has_pending = has_sw_click || !st.pending.borrow().is_empty();
    let want = st.flags.wanted.get() || has_pending;
    let backoff_due = want && st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
    let failed_stale = slot_failed_stale(&st.slot);
    let recorded_stale = match st.phase {
        LoadPhase::Failed { stale } => Some(stale),
        LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Initialized => None,
    };
    let needs_drive = want && can_start_slot(st, failed_stale)
        && ((has_pending && st.phase == LoadPhase::Idle)
            || (has_sw_click && matches!(st.phase, LoadPhase::Failed { stale: false }))
            || st.phase.is_requested());
    needs_drive || is_actively_loading(st) || backoff_due
        || (failed_stale.is_some() && failed_stale != recorded_stale)
        || (has_sw_click && is_slot_stale(st))
        || st.slot.value().is_some()
}

fn step_slot(s: &mut App, has_sw_click: bool, now: f64, tx: &mut Tx) -> PollStep {
    let st = slot_init(s);
    if is_slot_stale(st) { return settle_failure(st, true, has_sw_click, now); }
    let has_pending = has_sw_click || !st.pending.borrow().is_empty();
    if has_sw_click { st.flags.wanted.set(true); st.flags.explicit_request.set(true); }
    if st.phase == LoadPhase::Idle && has_pending {
        st.flags.wanted.set(true);
        st.phase = LoadPhase::Requested { retry: false };
    } else if has_sw_click && matches!(st.phase, LoadPhase::Failed { stale: false }) && slot_failed_stale(&st.slot) == Some(false) {
        arm_retry_phase(st, true);
    }
    let drove = drive_requested(st, tx);
    let backoff_due = st.flags.wanted.get() && st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
    if !drove && (is_actively_loading(st) || backoff_due || st.slot.value().is_some()) { let _polled = st.slot.poll(tx); }
    if let Some(module) = st.slot.value().copied() {
        let became_ready = st.phase != LoadPhase::Initialized;
        if became_ready {
            st.phase = LoadPhase::Initialized;
            st.flags.wanted.set(false);
            st.flags.explicit_request.set(false);
            st.flags.wake_armed.set(false);
            st.flags.needs_cancel_wake.set(false);
            (st.flags.failure_toast_shown, st.flags.stale_toast_shown, st.retry_after, st.retry_attempt) = (false, false, None, 0);
            st.wake_gate.disarm();
        }
        return PollStep { outcome: Outcome::Ready { became_ready }, module: Some(module), pending: std::mem::take(&mut *st.pending.borrow_mut()) };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) { return settle_failure(st, stale, has_sw_click, now); }
    empty_step(Outcome::Pending)
}

fn replay_pending(s: &mut App, module: NotificationsModule, pending: VecDeque<PendingEntry>) {
    for entry in pending {
        let _replayed = entry.origin.with_live(s, |app| match &entry.kind {
            PendingKind::Event { ty, data, sid, running_child, .. } => (module.replay_event)(app, ty, data, sid, *running_child),
            PendingKind::ResyncRequest(p) => { let _posted = (module.notify_resync_request)(app, p); }
            PendingKind::ResyncSession { sid, failed } => { let _posted = (module.notify_resync_session)(app, sid, *failed); }
        });
    }
}

fn drain_sw_clicks_into(s: &mut App, module: NotificationsModule, force_poll: bool, tx: &mut Tx) -> bool {
    let clicks = take_sw_clicks();
    let had_clicks = !clicks.is_empty();
    for click in clicks { (module.deliver_sw_click)(click.id, click.info); }
    if force_poll || had_clicks {
        let opened = (module.poll)(s, tx);
        if opened { wake_app(s); }
        return opened;
    }
    false
}

fn poll_slot(s: &mut App, tx: &mut Tx) -> bool {
    drain_cancel_wake(s, tx);
    if CLOSED.get() || slot_ref(s).is_some_and(|st| st.flags.closed) {
        clear_sw_clicks();
        if let Some(st) = slot_ref(s) { st.pending.borrow_mut().clear(); }
        return false;
    }
    if let Some(module) = ready_module(s) { return drain_sw_clicks_into(s, module, false, tx); }
    let (has_sw_click, now) = (has_queued_sw_clicks(), tx.clock());
    let (needs_step, needs_waker) = match slot_ref(s) {
        Some(st) => (needs_poll_step(st, has_sw_click, now), st.schedule_poll.is_none()),
        None => (has_sw_click, has_sw_click),
    };
    if !needs_step {
        if let Some(st) = slot_ref(s) {
            let want = st.flags.wanted.get() || has_sw_click;
            let rearm = (want && st.phase != LoadPhase::Initialized && st.slot.is_waiting_retry())
                .then(|| st.slot.next_wake_at()).flatten();
            sync_wake(s, tx, rearm, now);
        }
        return false;
    }
    if needs_waker { ensure_waker(s); }
    let step = step_slot(s, has_sw_click, now, tx);
    match step.outcome {
        Outcome::Ready { became_ready } => {
            let Some(module) = step.module else { return false };
            if became_ready { sync_wake(s, tx, None, tx.clock()); (module.init)(s); }
            replay_pending(s, module, step.pending);
            drain_sw_clicks_into(s, module, became_ready, tx)
        }
        Outcome::Failed { stale, show_toast } => {
            clear_sw_clicks();
            sync_wake(s, tx, None, tx.clock());
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); wake_app(s); }
            show_toast
        }
        Outcome::Pending => {
            let due = slot_ref(s)
                .filter(|st| is_actively_loading(st) || (st.flags.wanted.get() && st.slot.is_waiting_retry()))
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            false
        }
    }
}

/// Fast-path `notifications.poll` entry while unloaded: skips allocating or locking when idle.
pub(super) fn poll_unloaded(s: &mut App, tx: &mut Tx) -> bool {
    if slot_ref(s).is_none() && !has_queued_sw_clicks() { return false; }
    poll_slot(s, tx)
}
