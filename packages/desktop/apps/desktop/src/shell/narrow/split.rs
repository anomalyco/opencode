//! Lazy WebAssembly code-splitting boundary (`#[rune::split("narrow")]`) for
//! `opencode-feature-narrow` and `<App as NarrowHost>`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Desktop-width browser
//! tabs never allocate [`NARROW_SPLIT`], schedule wakes, or download the `narrow` chunk. Once the
//! viewport becomes narrow (via initial `web_api::seed_narrow` or a resize below `BREAKPOINT`),
//! this module loads `narrow`, renders lightweight loading/retry/reload placeholders while keeping
//! the active conversation mounted, reconciles breakpoint crossings and route state once loaded,
//! and cancels demand immediately if the viewport widens again before loading settles.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod wake;

use std::cell::Cell;
use std::sync::Arc;

use opencode_feature_narrow::{CONVERSATION, MoreEvent, TabsEvent};
use opencode_i18n::t;
use opencode_kernel::Slot;
use opencode_ui::focus::FocusExt;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker, col, el, row, text};
use rune_kit::ButtonVariant;

use crate::App;
use crate::palette::{Pal, kit};
use crate::surfaces::split::{
    LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale, toast_load_failure, wake_app,
};
use crate::widgets;
use wake::{
    NARROW_WAKE_KEY, StampedOrigin, WakeGate, arm_deadline, backoff_secs, build_poll_waker,
    schedule_later,
};

const SURFACE_NAME: &str = "mobile navigation";

/// Per-window split slot (`0` new `App` fields; allocated lazily on first narrow demand).
static NARROW_SPLIT: Slot<NarrowSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of 12 plain function pointers returned across `#[rune::split("narrow")]`.
#[derive(Clone, Copy)]
pub(super) struct NarrowModule {
    pub(super) narrow_view: fn(&App) -> &str,
    pub(super) select_narrow_view: fn(&mut App, &str, &str, &mut Tx),
    pub(super) place_narrow: fn(&mut App, &str, &str) -> bool,
    pub(super) tabs_drawer: fn(&mut App, TabsEvent, &mut Tx),
    pub(super) more_drawer: fn(&mut App, MoreEvent, &mut Tx),
    pub(super) settle: fn(&mut App, &mut Tx) -> bool,
    pub(super) follow_route: fn(&mut App, &mut Tx) -> bool,
    pub(super) poll: fn(&mut App, f64, &mut Tx) -> bool,
    pub(super) key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(super) sheet_layer: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(super) tabs_trigger: fn(&App, &Pal) -> El,
    pub(super) session_page: fn(&App, &Pal, &str, &mut dyn FnMut() -> Option<El>) -> El,
}

fn build_module() -> NarrowModule {
    NarrowModule {
        narrow_view: super::narrow_view_impl,
        select_narrow_view: super::select_narrow_view_impl,
        place_narrow: super::place_narrow_impl,
        tabs_drawer: super::tabs_drawer_impl,
        more_drawer: super::more_drawer_impl,
        settle: super::settle_impl,
        follow_route: super::follow_route_impl,
        poll: super::poll_impl,
        key: super::key_impl,
        sheet_layer: super::sheet_layer_impl,
        tabs_trigger: super::tabs_trigger_impl,
        session_page: super::session_page_impl,
    }
}

mod loader {
    use super::{NarrowModule, build_module};

    #[rune::split("narrow")]
    pub(super) async fn load_narrow_module() -> NarrowModule { build_module() }
}

enum PendingView {
    Select { origin: StampedOrigin, session: String, view: String },
    Place { origin: StampedOrigin, session: String, key: String },
}

enum PendingDrawer { Tabs { origin: StampedOrigin }, More { origin: StampedOrigin } }

#[derive(Default)]
struct Pending { view: Option<PendingView>, drawer: Option<PendingDrawer> }

impl Pending {
    fn is_some(&self) -> bool { self.view.is_some() || self.drawer.is_some() }
    fn clear(&mut self) { (self.view, self.drawer) = (None, None); }
    fn take_all(&mut self) -> Self { Self { view: self.view.take(), drawer: self.drawer.take() } }
}

#[derive(Default)]
struct Flags {
    wake_armed: Cell<bool>,
    queued_view_poll: Cell<bool>,
    stale_waker_set: bool,
    wanted: bool,
    closed: bool,
    needs_cancel_wake: bool,
    explicit_request: bool,
    failure_toast_shown: bool,
    stale_toast_shown: bool,
}

struct NarrowSplit {
    slot: SplitSlot<NarrowModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    flags: Flags,
    retry_at: Option<f64>,
    retry_attempt: u32,
    pending: Pending,
}

impl Default for NarrowSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_narrow_module).with_wake_key(NARROW_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            flags: Flags::default(),
            retry_at: None,
            retry_attempt: 0,
            pending: Pending::default(),
        }
    }
}

// Keep `NarrowModule` and `Pending` outside `Outcome` to avoid `clippy::large_enum_variant`.
#[derive(Clone, Copy)]
enum Outcome {
    Pending { restart_ui: bool },
    Failed { stale: bool, show_toast: bool, transitioned: bool, retry_at: Option<f64> },
    Ready { became_ready: bool },
}

struct PollStep { changed: bool, outcome: Outcome, module: Option<NarrowModule>, pending: Pending }

fn empty_step(changed: bool, outcome: Outcome) -> PollStep {
    PollStep { changed, outcome, module: None, pending: Pending::default() }
}

struct RequestResult {
    changed: bool,
    restarted_ui: bool,
    drove: bool,
    settled: bool,
    in_flight: bool,
    backoff_due: bool,
    became_stale: bool,
    show_stale_toast: bool,
}

#[inline] fn slot_ref(s: &App) -> Option<&NarrowSplit> { s.kernel.slots.try_untracked(&NARROW_SPLIT) }
#[inline] fn slot_tracked(s: &App) -> Option<&NarrowSplit> { s.kernel.slots.try_get(&NARROW_SPLIT) }
#[inline] fn slot_mut(s: &mut App) -> Option<&mut NarrowSplit> { s.kernel.slots.try_get_mut_untracked(&NARROW_SPLIT) }
#[inline] fn slot_init(s: &mut App) -> &mut NarrowSplit { s.kernel.slots.get_or_default_mut_untracked(&NARROW_SPLIT) }
#[inline] fn ready_of(st: Option<&NarrowSplit>) -> Option<NarrowModule> {
    let st = st?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}
#[inline] pub(super) fn ready_module(s: &App) -> Option<NarrowModule> { ready_of(slot_ref(s)) }
#[inline] pub(super) fn ready_tracked(s: &App) -> Option<NarrowModule> { ready_of(slot_tracked(s)) }
#[inline] fn is_slot_stale(st: &NarrowSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
}
#[inline] fn slot_backoff_due(st: &NarrowSplit, now: f64) -> bool {
    st.slot.is_waiting_retry()
        && st.slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d))
}
#[inline] fn retry_is_due(st: &NarrowSplit, now: f64) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: false })
        && now.is_finite()
        && st.retry_at.is_some_and(|d| !d.is_finite() || now >= d)
}

fn ensure_waker(s: &mut App) {
    let (needs_poll, needs_stale) =
        slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.flags.stale_waker_set));
    if !needs_poll && !needs_stale { return; }
    // Defer caching `App::deliverer()` until `s.waker` is attached so early calls never capture an
    // empty wake closure.
    let Some(window_waker) = Tracked::untracked(&s.waker).clone() else { return };
    if needs_stale { rune::split::set_stale_build_waker(window_waker); }
    let schedule = needs_poll.then(|| build_poll_waker(s, poll_slot));
    let st = slot_init(s);
    if needs_stale { st.flags.stale_waker_set = true; }
    if let Some(schedule) = schedule {
        st.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(schedule);
    }
}

fn schedule_poll_now(s: &App) {
    if let Some(schedule) = slot_ref(s).and_then(|st| st.schedule_poll.clone()) { schedule(); return; }
    schedule_later(s, |app, tx| { let _polled = poll_slot(app, tx); });
}

fn drain_cancel_wake(s: &mut App, tx: &mut Tx) {
    if slot_ref(s).is_none_or(|st| !st.flags.needs_cancel_wake) { return; }
    if let Some(st) = slot_mut(s) {
        st.flags.needs_cancel_wake = false;
        st.wake_gate.disarm();
        st.flags.wake_armed.set(false);
    }
    tx.cancel_wake(NARROW_WAKE_KEY);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        st.flags.wake_armed.set(valid.is_some());
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    if let Some(d) = valid { tx.wake_at_key(NARROW_WAKE_KEY, d); } else { tx.cancel_wake(NARROW_WAKE_KEY); }
}

fn notify_ui(s: &App, tx: Option<&mut Tx>) {
    // `titlebar.rs` reads `s.layout.narrow` inside `region_with("titlebar")` and wraps
    // `tabs::trigger` in `rune::memo("narrow-tabs-trigger", ...)`, so touch `s.layout` and clear
    // cached memos to repaint immediately on ready/failure/retry transitions.
    Tracked::touch(&s.layout);
    if let Some(tx_ref) = tx {
        tx_ref.invalidate_memos_by_prefix("");
        tx_ref.instant();
    }
    wake_app(s);
}

fn restore_phase_if_idle(st: &mut NarrowSplit) {
    st.wake_gate.disarm();
    if matches!(st.phase, LoadPhase::Initialized | LoadPhase::Failed { stale: true }) { return; }
    if !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = match slot_failed_stale(&st.slot) {
            Some(true) => LoadPhase::Failed { stale: true },
            Some(false) | None => { st.flags.failure_toast_shown = false; LoadPhase::Idle }
        };
    } else if st.phase.is_requested() {
        st.phase = LoadPhase::Idle;
    }
}

fn mark_stale(st: &mut NarrowSplit) -> bool {
    let changed = !matches!(st.phase, LoadPhase::Failed { stale: true }) || st.pending.is_some();
    st.phase = LoadPhase::Failed { stale: true };
    st.wake_gate.disarm();
    (st.flags.explicit_request, st.retry_at, st.retry_attempt) = (false, None, 0);
    st.pending.clear();
    changed
}

fn drive_requested(st: &mut NarrowSplit, tx: &mut Tx) -> bool {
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

/// Registers the stale-build waker at window setup and pre-starts loading when `seed_narrow`
/// already classified the initial viewport as narrow. Leaves `NARROW_SPLIT` unallocated when wide.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    rune::split::set_stale_build_waker(waker);
    let has_slot = slot_mut(s).is_some_and(|st| {
        (st.flags.closed, st.flags.needs_cancel_wake, st.flags.stale_waker_set) = (false, false, true);
        true
    });
    if has_slot { ensure_waker(s); }
    if super::is_narrow_untracked(s) { let _changed = request_load(s, None, false); }
}

/// Drops pending narrow demand, disarms `WakeGate`, clears the `SplitSlot` waker, and schedules a
/// coalesced cleanup-only cancel for `NARROW_WAKE_KEY` when closing a window.
pub(super) fn on_close(s: &mut App) {
    let schedule_cancel = slot_mut(s).is_some_and(|st| {
        (st.flags.closed, st.flags.wanted, st.flags.explicit_request) = (true, false, false);
        (st.retry_at, st.retry_attempt) = (None, 0);
        st.wake_gate.disarm();
        st.slot.clear_waker();
        st.schedule_poll = None;
        st.pending.clear();
        st.flags.queued_view_poll.set(false);
        (st.flags.wake_armed.get() || st.slot.next_wake_at().is_some())
            && !std::mem::replace(&mut st.flags.needs_cancel_wake, true)
    });
    if schedule_cancel { schedule_later(s, drain_cancel_wake); }
}

fn replay_pending(s: &mut App, module: NarrowModule, pending: Pending, tx: &mut Tx) {
    match pending.view {
        Some(PendingView::Select { origin, session, view }) if origin.matches_target_session(s, &session) => {
            (module.select_narrow_view)(s, &session, &view, tx);
        }
        Some(PendingView::Place { origin, session, key })
            if origin.matches_target_session(s, &session)
                && (module.place_narrow)(s, &session, &key)
                && (module.narrow_view)(s) != CONVERSATION
                && s.kernel.slots.untracked(&crate::find::FIND).input.focused =>
        {
            s.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
        }
        Some(_) | None => {}
    }
    match pending.drawer {
        Some(PendingDrawer::Tabs { origin }) if origin.matches_foreground(s) => {
            (module.tabs_drawer)(s, TabsEvent::Changed { open: true }, tx);
        }
        Some(PendingDrawer::More { origin }) if origin.matches_foreground(s) => {
            (module.more_drawer)(s, MoreEvent::Open, tx);
        }
        Some(_) | None => {}
    }
}

fn request_load(s: &mut App, mut tx: Option<&mut Tx>, explicit: bool) -> bool {
    if ready_module(s).is_some() || slot_ref(s).is_some_and(|st| st.flags.closed) { return false; }
    ensure_waker(s);
    let now = tx.as_deref().map_or(*s.clock, Tx::clock);
    let res = {
        let st = slot_init(s);
        let (mut changed, mut restarted_ui, mut drove) = (false, false, false);
        let (mut became_stale, mut show_stale_toast) = (false, false);
        st.flags.wanted = true;
        st.flags.queued_view_poll.set(false);
        if is_slot_stale(st) {
            became_stale = true;
            let stale_changed = mark_stale(st);
            changed |= stale_changed;
            restarted_ui |= stale_changed;
            show_stale_toast = explicit && !std::mem::replace(&mut st.flags.stale_toast_shown, true);
        } else {
            let slot_failed = slot_failed_stale(&st.slot) == Some(false);
            let was_failed = matches!(st.phase, LoadPhase::Failed { stale: false });
            let retry_now = if slot_failed
                && matches!(st.phase, LoadPhase::Idle | LoadPhase::Failed { stale: false } | LoadPhase::Requested { .. })
            {
                Some(true)
            } else if st.phase == LoadPhase::Idle { Some(false) } else { None };
            if explicit { (st.flags.explicit_request, st.flags.failure_toast_shown, st.retry_attempt) = (true, false, 0); }
            if let Some(retry) = retry_now {
                if retry {
                    (st.retry_at, st.flags.failure_toast_shown) = (None, false);
                    st.wake_gate.disarm();
                }
                st.phase = LoadPhase::Requested { retry };
                changed = true;
                restarted_ui |= was_failed;
            }
            if let Some(tx_ref) = tx.as_deref_mut() {
                drove = drive_requested(st, tx_ref);
                changed |= drove;
            }
        }
        RequestResult {
            changed, restarted_ui, drove,
            settled: st.slot.value().is_some() || st.slot.is_failed(),
            in_flight: st.slot.is_loading() && !st.slot.is_waiting_retry(),
            backoff_due: slot_backoff_due(st, now),
            became_stale, show_stale_toast,
        }
    };
    if res.changed { s.kernel.slots.touch(&NARROW_SPLIT); }
    if res.became_stale {
        if let Some(tx_ref) = tx {
            if let Some(st) = slot_mut(s) {
                st.flags.needs_cancel_wake = false;
                st.flags.wake_armed.set(false);
            }
            tx_ref.cancel_wake(NARROW_WAKE_KEY);
            if res.restarted_ui { notify_ui(s, Some(tx_ref)); }
        } else {
            let need_cancel = slot_mut(s).is_some_and(|st| {
                (st.flags.wake_armed.get() || st.slot.next_wake_at().is_some())
                    && !std::mem::replace(&mut st.flags.needs_cancel_wake, true)
            });
            if need_cancel { schedule_later(s, drain_cancel_wake); }
            if res.restarted_ui { notify_ui(s, None); }
        }
        if res.show_stale_toast { toast_load_failure(s, SURFACE_NAME, true); }
        return res.restarted_ui;
    }
    if let Some(tx_ref) = tx {
        if res.restarted_ui { notify_ui(s, Some(tx_ref)); }
        if res.settled || (!res.drove && res.in_flight) || res.backoff_due {
            return poll_slot(s, tx_ref) || res.restarted_ui;
        }
        let due = slot_ref(s)
            .filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry())
            .and_then(|st| st.slot.next_wake_at());
        sync_wake(s, tx_ref, due, tx_ref.clock());
        return res.restarted_ui;
    }
    if res.restarted_ui { notify_ui(s, None); }
    if res.changed || res.settled || res.in_flight || res.backoff_due {
        schedule_poll_now(s);
        wake_app(s);
    }
    false
}

fn poll_slot(s: &mut App, tx: &mut Tx) -> bool {
    drain_cancel_wake(s, tx);
    if slot_ref(s).is_some_and(|st| st.flags.closed) { return false; }
    if !super::is_narrow_untracked(s) { on_wide(s, tx); return false; }
    let now = tx.clock();
    let Some((needs_step, needs_waker, retry_due)) = slot_ref(s).map(|st| {
        st.flags.queued_view_poll.set(false);
        if st.phase == LoadPhase::Initialized { return (false, false, false); }
        let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
        let backoff_due = slot_backoff_due(st, now);
        let retry_due = retry_is_due(st, now);
        let failed_stale = slot_failed_stale(&st.slot);
        let recorded_stale = match st.phase {
            LoadPhase::Failed { stale } => Some(stale),
            LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Initialized => None,
        };
        let failed_unreported = failed_stale.is_some() && failed_stale != recorded_stale;
        let needs_drive = st.phase.is_requested() && (st.slot.is_idle() || failed_stale == Some(false));
        let needs_step = needs_drive || active_load || backoff_due || retry_due || failed_unreported || st.slot.value().is_some();
        (needs_step, st.schedule_poll.is_none(), retry_due)
    }) else { return false };
    if !needs_step {
        let rearm = slot_ref(s).and_then(|st| {
            if st.slot.is_waiting_retry() { st.slot.next_wake_at() }
            else if matches!(st.phase, LoadPhase::Failed { stale: false }) { st.retry_at }
            else { None }
        });
        sync_wake(s, tx, rearm, now);
        return false;
    }
    if needs_waker { ensure_waker(s); }
    let step = {
        let st = slot_init(s);
        let (mut changed, mut restart_ui) = (false, false);
        if retry_due && matches!(st.phase, LoadPhase::Failed { stale: false }) {
            (st.retry_at, st.flags.failure_toast_shown) = (None, false);
            st.wake_gate.disarm();
            st.phase = LoadPhase::Requested { retry: true };
            (changed, restart_ui) = (true, true);
        }
        let drove = drive_requested(st, tx);
        changed |= drove;
        if !drove && (st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()) {
            changed |= st.slot.poll(tx);
        }
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.wake_gate.disarm();
                st.flags.wake_armed.set(false);
                (st.flags.needs_cancel_wake, st.flags.explicit_request, st.flags.failure_toast_shown, st.flags.stale_toast_shown) = (false, false, false, false);
                (st.retry_at, st.retry_attempt) = (None, 0);
            }
            PollStep { changed: changed || became_ready, outcome: Outcome::Ready { became_ready }, module: Some(module), pending: st.pending.take_all() }
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            st.wake_gate.disarm();
            st.flags.needs_cancel_wake = false;
            let transitioned = st.phase != LoadPhase::Failed { stale };
            let explicit = std::mem::take(&mut st.flags.explicit_request);
            let (show_toast, cleared, retry_at) = if stale {
                (explicit && !std::mem::replace(&mut st.flags.stale_toast_shown, true), mark_stale(st), None)
            } else {
                let show = explicit && !std::mem::replace(&mut st.flags.failure_toast_shown, true);
                let had_pending = st.pending.is_some();
                st.phase = LoadPhase::Failed { stale: false };
                st.pending.clear();
                let due = now.is_finite().then(|| now + backoff_secs(st.retry_attempt)).filter(|d| d.is_finite());
                st.retry_attempt = st.retry_attempt.saturating_add(1);
                st.retry_at = due;
                (show, had_pending, due)
            };
            empty_step(changed || transitioned || cleared, Outcome::Failed { stale, show_toast, transitioned, retry_at })
        } else {
            empty_step(changed, Outcome::Pending { restart_ui })
        }
    };
    if step.changed { s.kernel.slots.touch(&NARROW_SPLIT); }
    match step.outcome {
        Outcome::Pending { restart_ui } => {
            let due = slot_ref(s)
                .filter(|st| st.slot.is_loading() || st.slot.is_waiting_retry())
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            if restart_ui { notify_ui(s, Some(tx)); }
            restart_ui
        }
        Outcome::Failed { stale, show_toast, transitioned, retry_at } => {
            sync_wake(s, tx, retry_at, tx.clock());
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            if transitioned { notify_ui(s, Some(tx)); }
            transitioned
        }
        Outcome::Ready { became_ready } => {
            if let Some(module) = step.module {
                if became_ready {
                    tx.cancel_wake(NARROW_WAKE_KEY);
                    // Reconcile buffered breakpoint crossings (`on_narrow_entered`), narrow review wrap,
                    // and the current active route/server before replaying pending actions so initial
                    // route sync does not close a freshly queued drawer or reset a pending view.
                    let _polled = (module.poll)(s, *s.clock, tx);
                }
                replay_pending(s, module, step.pending, tx);
            }
            if became_ready { notify_ui(s, Some(tx)); }
            became_ready
        }
    }
}

/// Starts or advances the `narrow` split chunk load while the viewport is narrow.
pub(super) fn drive(s: &mut App, tx: &mut Tx) -> bool {
    drain_cancel_wake(s, tx);
    if slot_ref(s).is_some_and(|st| st.flags.closed) { return false; }
    let now = tx.clock();
    if let Some(st) = slot_ref(s) {
        st.flags.queued_view_poll.set(false);
        if matches!(st.phase, LoadPhase::Initialized | LoadPhase::Failed { stale: true }) { return false; }
        if matches!(st.phase, LoadPhase::Failed { stale: false }) && st.flags.wanted && !retry_is_due(st, now) {
            return false;
        }
        if st.phase != LoadPhase::Idle && !retry_is_due(st, now) { return poll_slot(s, tx); }
    }
    request_load(s, Some(tx), false)
}

/// Drops pending narrow load demand and cancels `NARROW_WAKE_KEY` when the viewport widens above
/// `BREAKPOINT` while `narrow` is still unloaded. Leaves `NARROW_SPLIT` unallocated when absent.
pub(super) fn on_wide(s: &mut App, tx: &mut Tx) {
    drain_cancel_wake(s, tx);
    if slot_ref(s).is_none_or(|st| st.phase == LoadPhase::Initialized) { return; }
    let (changed, cancel) = slot_mut(s).map_or((false, false), |st| {
        let prev = st.phase;
        let was_wanted = std::mem::replace(&mut st.flags.wanted, false);
        let had_retry = st.retry_at.take().is_some();
        let had_wake = st.flags.wake_armed.replace(false);
        (st.retry_attempt, st.flags.explicit_request) = (0, false);
        st.pending.clear();
        st.flags.queued_view_poll.set(false);
        restore_phase_if_idle(st);
        let cancel = was_wanted || had_retry || had_wake || st.slot.next_wake_at().is_some();
        if cancel { st.flags.needs_cancel_wake = false; }
        (st.phase != prev, cancel)
    });
    if changed { s.kernel.slots.touch(&NARROW_SPLIT); }
    if cancel { tx.cancel_wake(NARROW_WAKE_KEY); }
}

/// Prunes pending drawer opens (and any stale pending view) on route changes while unloaded, then
/// drives loading if still narrow or drops demand if wide.
pub(super) fn follow_route(s: &mut App, tx: &mut Tx) -> bool {
    if slot_ref(s).is_some_and(|st| st.flags.closed) {
        drain_cancel_wake(s, tx);
        return false;
    }
    let drop_view = slot_ref(s).is_some_and(|st| match &st.pending.view {
        Some(PendingView::Select { origin, session, .. } | PendingView::Place { origin, session, .. }) => {
            !origin.matches_target_session(s, session)
        }
        None => false,
    });
    if let Some(st) = slot_mut(s) {
        st.pending.drawer = None;
        if drop_view { st.pending.view = None; }
    }
    if super::is_narrow_untracked(s) { return drive(s, tx); }
    on_wide(s, tx);
    false
}

/// Cancels a queued drawer open on `Escape` while unloaded.
pub(super) fn key(s: &mut App, ev: &KeyEvent) -> bool {
    if ev.key != Key::Escape || !super::narrow(s) { return false; }
    slot_mut(s).is_some_and(|st| st.pending.drawer.take().is_some())
}

fn can_enqueue(s: &App) -> bool {
    slot_ref(s).is_none_or(|st| !is_slot_stale(st) && !st.flags.closed)
}

pub(super) fn enqueue_select_view(s: &mut App, session: &str, view: &str, tx: &mut Tx) {
    if view == CONVERSATION {
        if let Some(st) = slot_mut(s) { st.pending.view = None; }
        return;
    }
    if !super::is_narrow_untracked(s) { return; }
    if can_enqueue(s) {
        let origin = StampedOrigin::capture_for_session(s, Some(session));
        slot_init(s).pending.view = Some(PendingView::Select { origin, session: session.to_owned(), view: view.to_owned() });
    }
    let _changed = request_load(s, Some(tx), true);
}

pub(super) fn enqueue_place_narrow(s: &mut App, session: &str, key: &str) {
    if can_enqueue(s) {
        let origin = StampedOrigin::capture_for_session(s, Some(session));
        slot_init(s).pending.view = Some(PendingView::Place { origin, session: session.to_owned(), key: key.to_owned() });
    }
    let _changed = request_load(s, None, false);
}

pub(super) fn enqueue_tabs(s: &mut App, event: TabsEvent, tx: &mut Tx) {
    match event {
        TabsEvent::Changed { open: true } => {
            if !super::is_narrow_untracked(s) { return; }
            if can_enqueue(s) {
                let origin = StampedOrigin::capture(s);
                slot_init(s).pending.drawer = Some(PendingDrawer::Tabs { origin });
            }
            let _changed = request_load(s, Some(tx), true);
        }
        TabsEvent::Changed { open: false } | TabsEvent::Close | TabsEvent::RouteChanged
        | TabsEvent::ViewportChanged { narrow: false } => {
            if let Some(st) = slot_mut(s) && matches!(st.pending.drawer, Some(PendingDrawer::Tabs { .. })) {
                st.pending.drawer = None;
            }
        }
        TabsEvent::ViewportChanged { narrow: true } if super::is_narrow_untracked(s) => {
            let _changed = drive(s, tx);
        }
        TabsEvent::ViewportChanged { .. } | TabsEvent::SettingsRequested { .. }
        | TabsEvent::ContentPresent { .. } | TabsEvent::CloseTimedOut { .. } => {}
    }
}

pub(super) fn enqueue_more(s: &mut App, event: MoreEvent, tx: &mut Tx) {
    match event {
        MoreEvent::Open => {
            if !super::is_narrow_untracked(s) { return; }
            if can_enqueue(s) {
                let origin = StampedOrigin::capture(s);
                slot_init(s).pending.drawer = Some(PendingDrawer::More { origin });
            }
            let _changed = request_load(s, Some(tx), true);
        }
        MoreEvent::Close | MoreEvent::Back => {
            if let Some(st) = slot_mut(s) && matches!(st.pending.drawer, Some(PendingDrawer::More { .. })) {
                st.pending.drawer = None;
            }
        }
        MoreEvent::Drill { .. } | MoreEvent::Nest { .. } => {}
    }
}

fn retry_load(s: &mut App, tx: &mut Tx) {
    tx.instant();
    if !super::is_narrow_untracked(s) { on_wide(s, tx); return; }
    if slot_ref(s).is_some_and(is_slot_stale) { reload_or_toast(s, tx); return; }
    let _changed = request_load(s, Some(tx), true);
}

fn reload_or_toast(s: &mut App, tx: &mut Tx) {
    tx.instant();
    if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); }
}

fn failure_stale(split: Option<&NarrowSplit>) -> Option<bool> {
    let st = split?;
    if let LoadPhase::Failed { stale } = st.phase { return Some(stale); }
    (!st.phase.is_requested()).then(|| slot_failed_stale(&st.slot)).flatten()
}

fn drive_if_narrow(app: &mut App, tx: &mut Tx) {
    if super::is_narrow_untracked(app) { let _changed = drive(app, tx); }
}

fn request_from_slot(s: &App, split: Option<&NarrowSplit>) {
    match split {
        None => schedule_later(s, drive_if_narrow),
        Some(st) if st.flags.closed => {}
        Some(st) if st.phase == LoadPhase::Idle => {
            if !st.flags.queued_view_poll.replace(true) { schedule_later(s, drive_if_narrow); }
        }
        Some(st) if st.phase != LoadPhase::Initialized && st.slot.value().is_some() => schedule_poll_now(s),
        Some(_) => {}
    }
}

pub(super) fn render_sheet_layer(s: &App) -> Vec<El> {
    let split = slot_tracked(s);
    if super::is_narrow_untracked(s) { request_from_slot(s, split); }
    Vec::new()
}

pub(super) fn render_tabs_trigger(s: &App, p: &Pal) -> El {
    let split = slot_tracked(s);
    if super::is_narrow_untracked(s) { request_from_slot(s, split); }
    let base = row().key("narrow-tabs-trigger").role("button").h(28.0).grow(1.0).shrink().min_w(0.0)
        .px(8.0).gap(8.0).center_y().radius(6.0).focus_inset(p).no_window_drag();
    if let Some(is_stale) = failure_stale(split) {
        let (msg, action, key) = if is_stale {
            ("Update available", t!("rune.plugins.reload"), "narrow-tabs-reload")
        } else {
            ("Tabs unavailable", t!("common.retry"), "narrow-tabs-retry")
        };
        let on_press: fn(&mut App, &mut Tx) = if is_stale { reload_or_toast } else { retry_load };
        return base.label_static(action).on_press(on_press)
            .child(text(msg).font(opencode_ui::style::UI).color(p.muted).truncate().grow(1.0).shrink().min_w(0.0))
            .child(text(action).key(key).font(widgets::LABEL).color(p.text));
    }
    base.label_static(t!("titlebar.tabs"))
        .on_press(|app: &mut App, tx: &mut Tx| { tx.instant(); enqueue_tabs(app, TabsEvent::Changed { open: true }, tx); })
        .child(skeleton_bar(p, 16.0, 16.0, 0.45))
        .child(skeleton_bar(p, 96.0, 10.0, 0.5))
}

fn session_switcher_placeholder(p: &Pal, bottom: bool, stale: Option<bool>) -> El {
    let h = if opencode_ui::style::touch_controls() { 44.0 } else { 36.0 };
    let rule = el().key("rule")
        .pin(Some(0.0), bottom.then_some(0.0), Some(0.0), (!bottom).then_some(0.0))
        .h(1.0).fill(p.border);
    let bar = row().key("narrow-view-tabs").w_full().h(h).min_h(h).px(10.0).gap(8.0).center_y().child(rule);
    if let Some(is_stale) = stale {
        let (msg, label, key) = if is_stale {
            ("A new version is available", t!("rune.plugins.reload"), "narrow-split-reload")
        } else {
            ("Couldn't load mobile navigation", t!("common.retry"), "narrow-split-retry")
        };
        let on_press: fn(&mut App, &mut Tx) = if is_stale { reload_or_toast } else { retry_load };
        let btn = widgets::button(label, ButtonVariant::Neutral).on_press(on_press).build(&kit(p)).key(key);
        return bar
            .child(text(msg).font(opencode_ui::style::UI).color(p.muted).truncate().grow(1.0).shrink().min_w(0.0))
            .child(btn);
    }
    bar.child(skeleton_bar(p, 56.0, 10.0, 0.55)).child(skeleton_bar(p, 56.0, 10.0, 0.35))
}

pub(super) fn render_session_page(s: &App, p: &Pal, conversation: impl FnOnce() -> El) -> El {
    let split = slot_tracked(s);
    if super::is_narrow_untracked(s) { request_from_slot(s, split); }
    let chrome = crate::view::chrome();
    let hide_bottom = chrome.bottom
        && (opencode_ui::style::keyboard_inset() > 0.0 || opencode_ui::style::keyboard_resizes_viewport());
    let switcher = (!hide_bottom).then(|| session_switcher_placeholder(p, chrome.bottom, failure_stale(split)));
    let (above, below) = if chrome.bottom { (None, switcher) } else { (switcher, None) };
    col().key("session").grow(1.0).w_full().min_h(0.0)
        .children(above)
        .child(col().key("narrow-view-panel").w_full().grow(1.0).min_h(0.0).child(conversation()))
        .children(below)
}
