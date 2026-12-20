//! Lazy WebAssembly code-splitting boundary (`#[rune::split("table_fmt")]`) for `session-view`'s
//! GFM pipe-table formatter (`table_fmt.rs`, `active_stream.rs`, `open_table.rs`, and the 4-slot
//! streaming cache in `stream_cache.rs`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit `-Dev` web builds bypass this module completely and execute `table_fmt` eagerly.
//! Replies without both `|` and `--` never allocate [`TABLE_FMT_SPLIT`] or trigger a chunk load.
//! When the first candidate table renders while unloaded, `session-view` returns
//! `EnhancedView::borrowed(src)` seamlessly (native Markdown, zero spinner/flash), subscribes to
//! its `Tracked<()>` readiness token, and notifies [`wake_from_session_view`]. Once `table_fmt`
//! finishes loading, the `Copy` function-pointer hooks are installed, `TABLE_FMT_GEN` is touched,
//! and cached memos are invalidated once so already-rendered tables upgrade immediately.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kernel::{KernelBuilder, Slot};
use rune::split::{SplitSlot, slot};
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::jobs::Apply;
use crate::surfaces::split::{LoadPhase, slot_failed_stale, wake_app};

/// Even static wake key (`"tablefmt"`; `cold_pack.rs` reserves odd keys via `hash | 1`).
const TABLE_FMT_WAKE_KEY: WakeKey = WakeKey::new(0x7461_626c_6566_6d74);

/// Per-window split slot (`0` new `App` fields; populated lazily on first candidate table).
static TABLE_FMT_SPLIT: Slot<TableFmtSplit> = Slot::new_untracked_mut();

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static SETTLED: Cell<bool> = const { Cell::new(false) };
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("table_fmt")]`.
#[derive(Clone, Copy)]
pub(super) struct TableFmtModule {
    install_hooks: fn(),
}

fn build_module() -> TableFmtModule {
    TableFmtModule { install_hooks: DetailsSplitBridge::install_table_fmt_hooks }
}

mod loader {
    use super::{TableFmtModule, build_module};

    #[rune::split("table_fmt")]
    pub(super) async fn load_table_fmt_module() -> TableFmtModule {
        build_module()
    }
}

struct TableFmtSplit {
    slot: SplitSlot<TableFmtModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    stale_waker_set: bool,
    wake_gate: Arc<WakeGate>,
}

impl Default for TableFmtSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_table_fmt_module).with_wake_key(TABLE_FMT_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            stale_waker_set: false,
            wake_gate: Arc::default(),
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending,
    Failed,
    Ready,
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

fn slot_ref(s: &App) -> Option<&TableFmtSplit> {
    s.kernel.slots.try_untracked(&TABLE_FMT_SPLIT)
}

fn slot_init(s: &mut App) -> &mut TableFmtSplit {
    s.kernel.slots.get_or_default_mut_untracked(&TABLE_FMT_SPLIT)
}

fn clear_host_wake() {
    HOST_WAKE.with(|cell| *cell.borrow_mut() = None);
}

fn wake_from_session_view() {
    let wake = HOST_WAKE.with(|cell| cell.borrow().clone());
    if let Some(wake) = wake {
        wake();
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
        let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
        if gate_clone.take_fired(id) {
            schedule();
        }
    });
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    if let Some(d) = valid {
        tx.wake_at_key(TABLE_FMT_WAKE_KEY, d);
    } else {
        tx.cancel_wake(TABLE_FMT_WAKE_KEY);
    }
}

fn ensure_waker(s: &mut App) {
    let (needs_poll, needs_stale) =
        slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll || Tracked::untracked(&s.waker).is_none() {
        return;
    }
    let schedule = build_poll_waker(s, poll);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&schedule)));
    DetailsSplitBridge::register_table_fmt_wake(wake_from_session_view);
    let st = slot_init(s);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

/// Registers the one-time window setup hook that wires `session-view`'s `table_fmt` request wake
/// onto `App::deliverer()` (preserving `tips.poll`'s existing fast-exit certification).
pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.add_setup("table_fmt.split_waker", setup_waker);
}

fn setup_waker(s: &mut App, w: Waker) {
    if SETTLED.get() {
        return;
    }
    rune::split::set_stale_build_waker(w);
    let schedule = build_poll_waker(s, poll);
    HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&schedule)));
    DetailsSplitBridge::register_table_fmt_wake(wake_from_session_view);
    let pending_slot = if let Some(st) = s.kernel.slots.try_get_mut_untracked(&TABLE_FMT_SPLIT) {
        st.stale_waker_set = true;
        st.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(Arc::clone(&schedule));
        st.phase.is_requested() || st.slot.value().is_some() || st.slot.is_failed()
    } else {
        false
    };
    if pending_slot || DetailsSplitBridge::has_table_fmt_request() {
        schedule();
    }
}

/// Advances the lazy `table_fmt` split load, returning `true` only when the hooks just finished
/// installing so Rune rebuilds any tables rendered via the borrowed fallback.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if SETTLED.get() {
        return false;
    }
    let load_req = DetailsSplitBridge::take_table_fmt_request();
    let now = tx.clock();
    let (needs_step, has_slot) = match slot_ref(s) {
        None => (load_req, false),
        Some(st) => {
            if st.phase == LoadPhase::Initialized || st.phase.is_failed() {
                SETTLED.set(true);
                st.wake_gate.disarm();
                clear_host_wake();
                tx.cancel_wake(TABLE_FMT_WAKE_KEY);
                return false;
            }
            let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
            let backoff_due = st.slot.is_waiting_retry()
                && st
                    .slot
                    .next_wake_at()
                    .is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d));
            let needs_drive = st.phase.is_requested() && st.slot.is_idle();
            let want_start = load_req && st.phase == LoadPhase::Idle;
            let ready_or_failed = st.slot.value().is_some() || st.slot.is_failed();
            (want_start || needs_drive || active_load || backoff_due || ready_or_failed, true)
        }
    };
    if !needs_step {
        if has_slot {
            let rearm = slot_ref(s)
                .filter(|st| st.slot.is_waiting_retry())
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, rearm, now);
        }
        return false;
    }
    ensure_waker(s);
    let (outcome, module) = {
        let st = slot_init(s);
        if st.phase == LoadPhase::Idle && load_req {
            st.phase = LoadPhase::Requested { retry: false };
            DetailsSplitBridge::mark_table_fmt_loading();
        }
        if st.phase.is_requested() && st.slot.is_idle() {
            let _started = st.slot.load(tx);
        }
        let _polled = st.slot.poll(tx);
        if let Some(m) = st.slot.value().copied() {
            st.phase = LoadPhase::Initialized;
            st.wake_gate.disarm();
            (Outcome::Ready, Some(m))
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            st.phase = LoadPhase::Failed { stale };
            st.wake_gate.disarm();
            (Outcome::Failed, None)
        } else {
            (Outcome::Pending, None)
        }
    };
    match outcome {
        Outcome::Pending => {
            let due = slot_ref(s)
                .filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry())
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            false
        }
        Outcome::Failed => {
            SETTLED.set(true);
            clear_host_wake();
            DetailsSplitBridge::mark_table_fmt_failed();
            sync_wake(s, tx, None, tx.clock());
            false
        }
        Outcome::Ready => {
            SETTLED.set(true);
            clear_host_wake();
            sync_wake(s, tx, None, tx.clock());
            if let Some(m) = module {
                (m.install_hooks)();
            }
            if DetailsSplitBridge::take_table_fmt_deferred() {
                tx.invalidate_memos_by_prefix("");
                tx.instant();
                wake_app(s);
            }
            true
        }
    }
}
