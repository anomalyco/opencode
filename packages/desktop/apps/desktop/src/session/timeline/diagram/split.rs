//! Lazy WebAssembly code-splitting boundary (`#[rune::split("media_lightbox")]`) shared by
//! `overlay.diagram`, `overlay.attachments.viewer`, `overlay.tool_details`, inline `video`
//! controls, and `session_chips::preview` hover cards.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit `-Dev` web builds bypass this module completely and re-export `session_view::diagram`
//! directly. While closed, every surface stays at its `O(1)` fast path with zero eager slot
//! allocation; the first use downloads `media_lightbox`, installs the `Copy` function-pointer
//! hooks for `images::viewer`, `tools::details`, `video`, and `session_chips::preview`, switches
//! `overlay.diagram` to `lightbox::view`, and touches the shared reactive tracker so mounted
//! overlays, video placeholders, and hovered chip previews update on the next frame.

// deny instead of forbid: `#[rune::split]` expands with `#[allow(unsafe_code)]` for its Wasm
// split-boundary stubs under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kernel::Slot;
use rune::lazy::{LazyError, LazyState};
use rune::split::{SplitError, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Cx, El, KeyEvent, Tracked, Tx, WakeKey, Waker};
use rune_kit::MarkdownStyle;
use session_view::diagram::{
    DetailsSplitBridge, LightboxLoadState, close_immediate, has_lightbox_request, key_unloaded,
    lightbox_state, register_lightbox_host, request_lightbox_load, request_lightbox_retry,
    set_lightbox_state, subscribe_lightbox_ready, take_lightbox_requests,
    unloaded_lightbox_overlay,
};
use session_view::palette::Pal;

use crate::App;
use crate::jobs::Apply;
use crate::surfaces::split::{LoadPhase, reload_browser_page, toast_load_failure, wake_app};

const SURFACE_NAME: &str = "media lightbox";
const RETRY_COOLDOWN_SECS: f64 = 15.0;
/// Unique even ASCII `WakeKey` (`b"med_lbox"`, LSB `0`, disjoint from `cold_pack`'s odd keys).
const MEDIA_LIGHTBOX_WAKE_KEY: WakeKey = WakeKey::new(0x6d65_645f_6c62_6f78);

/// Per-window split slot (`0` new `App` fields; populated lazily on first overlay open).
static MEDIA_LIGHTBOX_SPLIT: Slot<MediaLightboxSplit> = Slot::new_untracked_mut();

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static VIEW_QUEUED: Cell<bool> = const { Cell::new(false) };
    static WAS_OPEN: Cell<bool> = const { Cell::new(false) };
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("media_lightbox")]`.
#[derive(Clone, Copy)]
pub(super) struct MediaLightboxModule {
    install_hooks: fn(),
    diagram_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    diagram_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    viewer_on_ready: fn(&mut App, &mut Tx),
    chip_preview_on_ready: fn(&mut App, &mut Tx),
}

struct MediaLightboxSplit {
    slot: SplitSlot<MediaLightboxModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    last_failed_at: Option<f64>,
    failure_toast_shown: bool,
}

impl Default for MediaLightboxSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_media_lightbox_module),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            last_failed_at: None,
            failure_toast_shown: false,
        }
    }
}

mod loader {
    use super::{MediaLightboxModule, build_module};

    #[rune::split("media_lightbox")]
    pub(super) async fn load_media_lightbox_module() -> MediaLightboxModule {
        build_module()
    }
}

fn install_hooks_impl() {
    session_view::images::viewer::install_split_hooks::<App>();
    DetailsSplitBridge::install_for::<App>();
    DetailsSplitBridge::install_video_for::<App>();
    session_view::session_chips::preview::install_split_hooks::<App>();
}

fn build_module() -> MediaLightboxModule {
    MediaLightboxModule {
        install_hooks: install_hooks_impl,
        diagram_view: session_view::diagram::lightbox::view::<App>,
        diagram_key: session_view::diagram::key::<App>,
        viewer_on_ready: session_view::images::viewer::finish_pending_open::<App>,
        chip_preview_on_ready: session_view::session_chips::preview::finish_pending_hover::<App>,
    }
}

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
        if same
            && (self.armed_gen.load(Ordering::Acquire) != 0
                || (self.failed.load(Ordering::Acquire) && !now_past_due))
        {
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

fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
    let queued = Arc::new(AtomicBool::new(false));
    let deliver = Mutex::new(s.deliverer());
    Arc::new(move || {
        if queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let clear = Arc::clone(&queued);
        let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
            clear.store(false, Ordering::Release);
            let _polled = on_poll(app, tx);
        });
        match deliver.lock() {
            Ok(send) => send(job),
            Err(poisoned) => (poisoned.into_inner())(job),
        }
    })
}

fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
    let Some(due) = due.filter(|d| d.is_finite()) else {
        gate.disarm();
        return;
    };
    let Some(window) = web_sys::window() else { return };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
    let gate_clone = Arc::clone(gate);
    let schedule = Arc::clone(schedule);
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
    if !scheduled {
        gate.mark_failed(id);
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let _settled = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) {
            schedule();
        }
    });
}

#[inline]
fn ready_module(s: &App) -> Option<MediaLightboxModule> {
    let st = s.kernel.slots.try_untracked(&MEDIA_LIGHTBOX_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[inline]
fn ready_tracked(s: &App) -> Option<MediaLightboxModule> {
    let st = s.kernel.slots.try_get(&MEDIA_LIGHTBOX_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[inline]
fn any_overlay_open(s: &App) -> bool {
    Tracked::untracked(&s.timeline_fx.diagram).is_open()
        || Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some()
        || session_view::tools::details_open(s)
}

#[inline]
fn slot_failure(slot: &SplitSlot<MediaLightboxModule>) -> Option<(bool, bool)> {
    match slot.state() {
        LazyState::Failed(err) => Some((
            matches!(err, LazyError::Load(SplitError::Stale { .. })),
            matches!(err, LazyError::TimedOut),
        )),
        _ => None,
    }
}

#[inline]
fn cooldown_elapsed(st: &MediaLightboxSplit, now: f64) -> bool {
    now.is_finite()
        && matches!(st.phase, LoadPhase::Failed { stale: false })
        && st.last_failed_at.is_some_and(|prev| now - prev >= RETRY_COOLDOWN_SECS)
}

fn wake_from_session_view() {
    let wake = HOST_WAKE.with(|cell| cell.borrow().clone());
    if let Some(wake) = wake {
        wake();
    }
}

fn reload_media_lightbox(host: &mut dyn Any, surface: &str) {
    if !reload_browser_page()
        && let Some(s) = host.downcast_mut::<App>()
    {
        toast_load_failure(s, surface, true);
    }
}

fn ensure_host_wake(s: &App) {
    register_lightbox_host(wake_from_session_view, reload_media_lightbox);
    DetailsSplitBridge::register_video_reload(reload_media_lightbox);
    if HOST_WAKE.with(|cell| cell.borrow().is_some()) || Tracked::untracked(&s.waker).is_none() {
        return;
    }
    let schedule = {
        let _paused = Paused::new();
        build_poll_waker(s, drive_poll)
    };
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(schedule));
}

fn ensure_waker(s: &mut App) {
    ensure_host_wake(s);
    let needs_waker = s
        .kernel
        .slots
        .try_untracked(&MEDIA_LIGHTBOX_SPLIT)
        .is_none_or(|st| st.schedule_poll.is_none());
    if !needs_waker {
        return;
    }
    let Some(w) = Tracked::untracked(&s.waker).clone() else { return };
    rune::split::set_stale_build_waker(w);
    let Some(schedule) = HOST_WAKE.with(|cell| cell.borrow().clone()) else { return };
    let st = s.kernel.slots.get_or_default_mut_untracked(&MEDIA_LIGHTBOX_SPLIT);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn notify_video_state(s: &App, prev: LightboxLoadState) -> bool {
    let next = lightbox_state();
    if prev == next || (prev == LightboxLoadState::Idle && next == LightboxLoadState::Loading) {
        return false;
    }
    let woke = DetailsSplitBridge::on_video_split_state_changed(
        Tracked::untracked(&s.composer_ext.attach.store),
    );
    if woke {
        Tracked::touch(&s.composer_ext.attach.store);
    }
    woke
}

fn schedule_poll_now(s: &App) {
    let schedule = s
        .kernel
        .slots
        .try_untracked(&MEDIA_LIGHTBOX_SPLIT)
        .and_then(|st| st.schedule_poll.clone())
        .or_else(|| HOST_WAKE.with(|cell| cell.borrow().clone()));
    if let Some(schedule) = schedule {
        schedule();
        return;
    }
    let _paused = Paused::new();
    s.later(Box::new(|app: &mut App, tx: &mut Tx| {
        let _polled = drive_poll(app, tx);
    }));
}

fn sync_wake_timer(s: &App, tx: &mut Tx, open: bool, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&MEDIA_LIGHTBOX_SPLIT) else { return };
    let due = if st.slot.is_loading() || st.slot.is_waiting_retry() {
        st.slot.next_wake_at()
    } else if open && matches!(st.phase, LoadPhase::Failed { stale: false }) {
        st.last_failed_at.map(|prev| prev + RETRY_COOLDOWN_SECS)
    } else {
        None
    }
    .filter(|d| d.is_finite());
    match st.schedule_poll.as_ref() {
        Some(schedule) => arm_deadline(&st.wake_gate, schedule, due, now),
        None => st.wake_gate.disarm(),
    }
    if let Some(d) = due {
        tx.wake_at_key(MEDIA_LIGHTBOX_WAKE_KEY, d);
    } else {
        tx.cancel_wake(MEDIA_LIGHTBOX_WAKE_KEY);
    }
}

fn drive_requested(st: &mut MediaLightboxSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false };
    if st.slot.is_idle() {
        st.phase = LoadPhase::Requested { retry: false };
        return st.slot.load(tx);
    }
    if retry && matches!(slot_failure(&st.slot), Some((false, _))) {
        st.phase = LoadPhase::Requested { retry: false };
        return st.slot.retry(tx);
    }
    false
}

fn request_load(s: &mut App, allow_retry: bool, explicit_retry: bool, tx: &mut Tx) {
    if ready_module(s).is_some() {
        return;
    }
    ensure_waker(s);
    let (_, retry_req) = take_lightbox_requests();
    let explicit_retry = explicit_retry || retry_req;
    let now = tx.clock();
    let prev_state = lightbox_state();
    let (changed, settled, became_stale) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&MEDIA_LIGHTBOX_SPLIT);
        let mut changed = false;
        let mut became_stale = false;
        if matches!(st.phase, LoadPhase::Failed { stale: true })
            || matches!(slot_failure(&st.slot), Some((true, _)))
        {
            let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
            st.phase = LoadPhase::Failed { stale: true };
            st.wake_gate.disarm();
            set_lightbox_state(LightboxLoadState::Failed { stale: true, timed_out: false });
            became_stale = !was_stale;
            changed = !was_stale;
        } else {
            let retry_now = matches!(st.phase, LoadPhase::Failed { stale: false })
                && (explicit_retry || allow_retry || cooldown_elapsed(st, now));
            if st.phase == LoadPhase::Idle {
                st.phase = LoadPhase::Requested { retry: false };
                set_lightbox_state(LightboxLoadState::Loading);
                changed = true;
            } else if retry_now {
                if explicit_retry || allow_retry {
                    st.failure_toast_shown = false;
                }
                st.last_failed_at = None;
                st.wake_gate.disarm();
                st.phase = LoadPhase::Requested { retry: true };
                set_lightbox_state(LightboxLoadState::Loading);
                changed = true;
            }
            changed |= drive_requested(st, tx);
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale)
    };
    if changed {
        s.kernel.slots.touch(&MEDIA_LIGHTBOX_SPLIT);
    }
    let video_woke = notify_video_state(s, prev_state);
    if became_stale {
        tx.cancel_wake(MEDIA_LIGHTBOX_WAKE_KEY);
        toast_load_failure(s, SURFACE_NAME, true);
        if video_woke {
            wake_app(s);
        }
        return;
    }
    if settled {
        let _polled = drive_poll(s, tx);
        return;
    }
    sync_wake_timer(s, tx, any_overlay_open(s), now);
    if changed || video_woke {
        wake_app(s);
    }
}

fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
    VIEW_QUEUED.set(false);
    if ready_module(s).is_some() {
        return false;
    }
    let open = any_overlay_open(s);
    let fresh = if open {
        !WAS_OPEN.replace(true)
    } else {
        WAS_OPEN.set(false);
        false
    };
    let (load_req, retry_req) = take_lightbox_requests();
    let now = tx.clock();
    let (is_idle, cooldown_due, needs_step) = match s.kernel.slots.try_untracked(&MEDIA_LIGHTBOX_SPLIT) {
        None => (true, false, false),
        Some(st) => {
            let waiting_retry = st.slot.is_waiting_retry();
            let due = (open || load_req) && cooldown_elapsed(st, now);
            let requested = st.phase.is_requested() && !waiting_retry;
            let active_load = st.slot.is_loading() && !waiting_retry;
            let backoff_due = waiting_retry
                && st.slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d));
            let step = requested || active_load || backoff_due || st.slot.value().is_some() || due;
            (st.phase == LoadPhase::Idle, due, step)
        }
    };
    let want_start = (open || load_req) && is_idle;
    if !needs_step && !want_start && !retry_req && !fresh {
        sync_wake_timer(s, tx, open, now);
        return false;
    }
    ensure_waker(s);
    let prev_state = lightbox_state();
    let (changed, module, failed) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&MEDIA_LIGHTBOX_SPLIT);
        let mut changed = false;
        let retry_now = retry_req || fresh || cooldown_due;
        if st.phase == LoadPhase::Idle && (open || load_req) {
            st.phase = LoadPhase::Requested { retry: false };
            set_lightbox_state(LightboxLoadState::Loading);
            changed = true;
        } else if retry_now && matches!(st.phase, LoadPhase::Failed { stale: false }) {
            if retry_req || fresh {
                st.failure_toast_shown = false;
            }
            st.last_failed_at = None;
            st.wake_gate.disarm();
            st.phase = LoadPhase::Requested { retry: true };
            set_lightbox_state(LightboxLoadState::Loading);
            changed = true;
        }
        changed |= drive_requested(st, tx);
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            st.phase = LoadPhase::Initialized;
            st.last_failed_at = None;
            st.failure_toast_shown = false;
            st.wake_gate.disarm();
            (true, Some(module), None)
        } else if let Some((stale, timed_out)) = slot_failure(&st.slot) {
            let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
            st.phase = LoadPhase::Failed { stale };
            if !stale && st.last_failed_at.is_none() && now.is_finite() {
                st.last_failed_at = Some(now);
            }
            st.wake_gate.disarm();
            set_lightbox_state(LightboxLoadState::Failed { stale, timed_out });
            let show_toast = transitioned && open && !st.failure_toast_shown;
            if show_toast {
                st.failure_toast_shown = true;
            }
            (changed || transitioned, None, Some((stale, show_toast)))
        } else {
            (changed, None, None)
        }
    };
    if changed {
        s.kernel.slots.touch(&MEDIA_LIGHTBOX_SPLIT);
    }
    if let Some(module) = module {
        (module.install_hooks)();
        set_lightbox_state(LightboxLoadState::Ready);
        (module.viewer_on_ready)(s, tx);
        (module.chip_preview_on_ready)(s, tx);
        let _video_woke = notify_video_state(s, prev_state);
        if Tracked::untracked(&s.timeline_fx.diagram).is_open() {
            Tracked::touch(&s.timeline_fx.diagram);
        }
        if Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some() {
            let _polled = session_view::images::poll(s, now, tx);
            Tracked::touch(&s.composer_ext.attach.store);
        }
        if session_view::tools::details_open(s) {
            Tracked::touch(&s.timeline_fx.expanded);
        }
        tx.cancel_wake(MEDIA_LIGHTBOX_WAKE_KEY);
        tx.instant();
        wake_app(s);
        return true;
    }
    let notified = notify_video_state(s, prev_state);
    let changed = changed || notified;
    if let Some((stale, show_toast)) = failed {
        sync_wake_timer(s, tx, open, now);
        if show_toast {
            toast_load_failure(s, SURFACE_NAME, stale);
        }
        if changed {
            wake_app(s);
        }
        return changed;
    }
    sync_wake_timer(s, tx, open, now);
    changed
}

fn should_schedule_from_view(s: &App) -> bool {
    if has_lightbox_request() {
        return true;
    }
    s.kernel.slots.try_untracked(&MEDIA_LIGHTBOX_SPLIT).is_none_or(|st| {
        st.phase == LoadPhase::Idle || st.slot.value().is_some()
    })
}

fn close_unloaded_diagram(s: &mut App, tx: &mut Tx) {
    close_immediate(s, tx);
}

pub fn prepare(s: &App) {
    session_view::diagram::prepare(s);
    if ready_module(s).is_some() {
        return;
    }
    ensure_host_wake(s);
    let open = any_overlay_open(s);
    if !open {
        WAS_OPEN.set(false);
        if has_lightbox_request() && should_schedule_from_view(s) && !VIEW_QUEUED.replace(true) {
            schedule_poll_now(s);
        }
        return;
    }
    if !WAS_OPEN.replace(true) && matches!(lightbox_state(), LightboxLoadState::Failed { stale: false, .. }) {
        request_lightbox_retry();
    }
    if should_schedule_from_view(s) && !VIEW_QUEUED.replace(true) {
        schedule_poll_now(s);
    }
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    if !Tracked::untracked(&s.timeline_fx.diagram).is_open() {
        return Vec::new();
    }
    subscribe_lightbox_ready();
    if let Some(m) = ready_tracked(s) {
        return (m.diagram_view)(s, p, cx);
    }
    if lightbox_state() == LightboxLoadState::Idle {
        request_lightbox_load();
    }
    unloaded_lightbox_overlay(p, "diagram-split", "diagram viewer", close_unloaded_diagram)
}

pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) {
        return (m.diagram_key)(s, ev, tx);
    }
    let handled = key_unloaded(s, ev, tx);
    if handled && Tracked::untracked(&s.timeline_fx.diagram).is_open() {
        let fresh = !WAS_OPEN.replace(true);
        request_load(s, fresh, false, tx);
    }
    handled
}

pub fn open_file(s: &mut App, id: u64, source: Rc<str>, style: Rc<MarkdownStyle>, tx: &mut Tx) {
    session_view::diagram::open_file(s, id, source, style, tx);
    if ready_module(s).is_none() {
        let fresh = !WAS_OPEN.replace(true);
        request_load(s, fresh, false, tx);
    }
}

pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let split_changed = if ready_module(s).is_none() { drive_poll(s, tx) } else { false };
    session_view::diagram::poll(s, now, tx) | split_changed
}
