//! Lazy WebAssembly code-splitting boundary (`#[rune::split("markdown_images")]`) for
//! `session_view`'s inline Markdown image store (`images/markdown.rs` + `evict.rs`),
//! `images::markdown_pictures`, and image context-menu actions (`images/menu.rs`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds bypass this module completely. `TimelineExtrasFeature::register` installs the
//! `setup_waker` hook before Frame 0 so the first Markdown image request or image context menu
//! queues a single coalesced `jobs.poll` pass via `App::deliverer()`, downloads `markdown_images`,
//! installs the `Copy` function-pointer hook table inside `session_view`, advances the readiness
//! tokens, bumps the Markdown image version + touches `attach.store` + invalidates cached memos
//! once if any unloaded image was deferred, and refreshes any still-open loading image menu.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kernel::Slot;
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;
use session_view::images::markdown::MdImagesLoadState;

use crate::App;
use crate::jobs::Apply;
use crate::shell::menus::popup::context::{clear_pending_image_menu, refresh_pending_image_menu};
use crate::surfaces::split::{LoadPhase, slot_failed_stale, toast_load_failure, wake_app};

/// Unique even ASCII `WakeKey` (`b"md_img_p"`, LSB `0`, disjoint from `cold_pack`'s odd `| 1`
/// hashed keys, dynamic `0x0100_...`/`0x0200_...` allocators, and all other split wake keys).
const MD_IMAGES_WAKE_KEY: WakeKey = WakeKey::new(0x6d64_5f69_6d67_5f70);
const SURFACE_NAME: &str = "Markdown images";

/// Per-window split slot (`0` new `App` fields; populated lazily on first image request).
static MD_IMAGES_SPLIT: Slot<MdImagesSplit> = Slot::new_untracked_mut();

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_CANCEL_WAKE: Cell<bool> = const { Cell::new(false) };
}

/// `Copy` vtable containing the hook installer returned across `#[rune::split("markdown_images")]`.
#[derive(Clone, Copy)]
pub(super) struct MdImagesModule {
    install_hooks: fn() -> bool,
}

fn install_hooks_impl() -> bool {
    DetailsSplitBridge::md_images_install::<App>()
}

fn build_module() -> MdImagesModule {
    MdImagesModule { install_hooks: install_hooks_impl }
}

mod loader {
    use super::{MdImagesModule, build_module};

    #[rune::split("markdown_images")]
    pub(super) async fn load_md_images_module() -> MdImagesModule {
        build_module()
    }
}

struct MdImagesSplit {
    slot: SplitSlot<MdImagesModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker_set: bool,
    failure_toast_shown: bool,
    wake_armed: bool,
}

impl Default for MdImagesSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_md_images_module).with_wake_key(MD_IMAGES_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            stale_waker_set: false,
            failure_toast_shown: false,
            wake_armed: false,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending,
    Failed { stale: bool, show_toast: bool },
    Ready(MdImagesModule),
}

fn slot_ref(s: &App) -> Option<&MdImagesSplit> {
    s.kernel.slots.try_untracked(&MD_IMAGES_SPLIT)
}

fn slot_mut(s: &mut App) -> Option<&mut MdImagesSplit> {
    s.kernel.slots.try_get_mut_untracked(&MD_IMAGES_SPLIT)
}

fn slot_init(s: &mut App) -> &mut MdImagesSplit {
    s.kernel.slots.get_or_default_mut_untracked(&MD_IMAGES_SPLIT)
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
    if !now.is_finite() {
        return;
    }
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
    if !scheduled {
        gate.mark_failed(id);
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) {
            schedule();
        }
    });
}

fn wake_from_session_view() {
    let wake = HOST_WAKE.with(|cell| cell.borrow().clone());
    if let Some(wake) = wake {
        wake();
    }
}

fn cancel_wake_only(s: &mut App, tx: &mut Tx) {
    if !CLOSED.get() || !NEEDS_CANCEL_WAKE.replace(false) {
        return;
    }
    if let Some(st) = slot_mut(s) {
        st.wake_gate.disarm();
        st.wake_armed = false;
    }
    tx.cancel_wake(MD_IMAGES_WAKE_KEY);
}

#[inline]
fn is_backoff_due(slot: &SplitSlot<MdImagesModule>, now: f64) -> bool {
    slot.is_waiting_retry()
        && slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d))
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 so cold-start Markdown
/// images trigger loading without adding an unflagged scheduled poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    CLOSED.set(false);
    NEEDS_CANCEL_WAKE.set(false);
    rune::split::set_stale_build_waker(waker);
    let schedule = {
        let _paused = Paused::new();
        build_poll_waker(s, poll)
    };
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&schedule)));
    let pending_slot = if let Some(st) = slot_mut(s) {
        st.schedule_poll = Some(Arc::clone(&schedule));
        st.stale_waker_set = true;
        st.slot.set_waker(Arc::clone(&schedule));
        let waiting_retry = st.slot.is_waiting_retry();
        let active_load = st.slot.is_loading() && !waiting_retry;
        let requested = st.phase.is_requested() && !waiting_retry;
        st.phase != LoadPhase::Initialized
            && (requested
                || active_load
                || waiting_retry
                || st.slot.value().is_some()
                || slot_failed_stale(&st.slot).is_some())
    } else {
        false
    };
    DetailsSplitBridge::md_images_register_wake(wake_from_session_view);
    if pending_slot || DetailsSplitBridge::md_images_has_request() {
        schedule();
    }
}

pub(super) fn on_close(s: &mut App) {
    HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
    let _discarded = DetailsSplitBridge::md_images_take_requests();
    clear_pending_image_menu();
    CLOSED.set(true);
    let had_wake = if let Some(st) = slot_mut(s) {
        st.wake_gate.disarm();
        st.slot.clear_waker();
        st.schedule_poll = None;
        let armed = st.wake_armed || st.slot.next_wake_at().is_some();
        st.wake_armed = false;
        armed
    } else {
        false
    };
    NEEDS_CANCEL_WAKE.set(had_wake);
    if had_wake {
        s.later(Box::new(cancel_wake_only));
    }
}

fn ensure_waker(s: &mut App) {
    DetailsSplitBridge::md_images_register_wake(wake_from_session_view);
    let (needs_poll, needs_stale) = slot_ref(s)
        .map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale
        && let Some(w) = Tracked::untracked(&s.waker).clone()
    {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll {
        return;
    }
    let existing = HOST_WAKE.with(|cell| cell.borrow().clone());
    let schedule = existing.unwrap_or_else(|| {
        let _paused = Paused::new();
        let built = build_poll_waker(s, poll);
        HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&built)));
        built
    });
    let st = slot_init(s);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn sync_wake(s: &mut App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_mut(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
        st.wake_armed = valid.is_some();
    }
    if let Some(d) = valid {
        tx.wake_at_key(MD_IMAGES_WAKE_KEY, d);
    } else {
        tx.cancel_wake(MD_IMAGES_WAKE_KEY);
    }
}

fn drive_requested(st: &mut MdImagesSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = st.phase else { return false };
    if st.slot.is_waiting_retry() {
        return false;
    }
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

fn record_failure(st: &mut MdImagesSplit, stale: bool, changed: bool) -> (bool, Outcome) {
    let transitioned = st.phase != LoadPhase::Failed { stale };
    st.phase = LoadPhase::Failed { stale };
    st.wake_gate.disarm();
    st.wake_armed = false;
    DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Failed { stale });
    let show_toast = transitioned && !st.failure_toast_shown;
    st.failure_toast_shown |= show_toast;
    (changed || transitioned, Outcome::Failed { stale, show_toast })
}

fn step_slot(s: &mut App, load_req: bool, retry_req: bool, now: f64, tx: &mut Tx) -> (bool, Outcome) {
    let st = slot_init(s);
    if matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) {
        return record_failure(st, true, false);
    }
    let mut changed = false;
    if st.phase == LoadPhase::Idle && load_req {
        st.phase = LoadPhase::Requested { retry: false };
        DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Loading);
        changed = true;
    } else if retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }) {
        st.failure_toast_shown = false;
        st.wake_gate.disarm();
        st.wake_armed = false;
        st.phase = LoadPhase::Requested { retry: true };
        DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Loading);
        changed = true;
    }
    let drove = drive_requested(st, tx);
    changed |= drove;
    let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
    let due = is_backoff_due(&st.slot, now);
    if !drove && (active_load || due || st.slot.value().is_some()) {
        changed |= st.slot.poll(tx);
    }
    if let Some(module) = st.slot.value().copied() {
        st.phase = LoadPhase::Initialized;
        st.failure_toast_shown = false;
        st.wake_gate.disarm();
        st.wake_armed = false;
        return (true, Outcome::Ready(module));
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        return record_failure(st, stale, changed);
    }
    (changed, Outcome::Pending)
}

fn needs_poll_step(st: Option<&MdImagesSplit>, load_req: bool, retry_req: bool, now: f64) -> bool {
    let Some(st) = st else { return load_req || retry_req };
    if st.phase == LoadPhase::Initialized {
        return false;
    }
    let waiting_retry = st.slot.is_waiting_retry();
    let active_load = st.slot.is_loading() && !waiting_retry;
    let requested = st.phase.is_requested() && !waiting_retry;
    let backoff_due = is_backoff_due(&st.slot, now);
    let failed_stale = slot_failed_stale(&st.slot);
    let recorded_stale = match st.phase {
        LoadPhase::Failed { stale } => Some(stale),
        LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Initialized => None,
    };
    let failed_unreported = failed_stale.is_some() && failed_stale != recorded_stale;
    let needs_drive = (load_req && st.phase == LoadPhase::Idle && !waiting_retry)
        || (retry_req && matches!(st.phase, LoadPhase::Failed { stale: false }))
        || (requested && (st.slot.is_idle() || failed_stale == Some(false)));
    needs_drive || active_load || backoff_due || failed_unreported || st.slot.value().is_some()
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if CLOSED.get() {
        let _discarded = DetailsSplitBridge::md_images_take_requests();
        cancel_wake_only(s, tx);
        return false;
    }
    let (load_req, retry_req) = DetailsSplitBridge::md_images_take_requests();
    let now = tx.clock();
    if !needs_poll_step(slot_ref(s), load_req, retry_req, now) {
        let rearm = slot_ref(s)
            .filter(|st| st.phase != LoadPhase::Initialized && st.slot.is_waiting_retry())
            .and_then(|st| st.slot.next_wake_at());
        sync_wake(s, tx, rearm, now);
        return false;
    }
    ensure_waker(s);
    let (changed, outcome) = step_slot(s, load_req, retry_req, now, tx);
    let done_now = tx.clock();
    match outcome {
        Outcome::Ready(module) => {
            let deferred = (module.install_hooks)();
            DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Ready);
            if deferred {
                DetailsSplitBridge::md_images_bump_version();
                Tracked::touch(&s.composer_ext.attach.store);
                tx.invalidate_memos_by_prefix("");
            }
            refresh_pending_image_menu(s, tx);
            sync_wake(s, tx, None, done_now);
            tx.instant();
            wake_app(s);
            true
        }
        Outcome::Failed { stale, show_toast } => {
            sync_wake(s, tx, None, done_now);
            refresh_pending_image_menu(s, tx);
            if show_toast {
                toast_load_failure(s, SURFACE_NAME, stale);
            }
            if changed {
                wake_app(s);
            }
            changed
        }
        Outcome::Pending => {
            let due = slot_ref(s)
                .filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry())
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, done_now);
            if changed {
                wake_app(s);
            }
            changed
        }
    }
}
