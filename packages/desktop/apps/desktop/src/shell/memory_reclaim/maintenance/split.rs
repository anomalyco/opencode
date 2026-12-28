//! Lazy WebAssembly code-splitting boundary (`#[rune::split("memory_reclaim")]`) for background
//! memory-reclaim maintenance, media trimming, turn-diff trimming, and global user-message
//! retention.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds execute `maintenance`, `maintenance::media`, `keep`, and `trim` eagerly with
//! zero split indirection. Reuses the shared `SplitSlot<HookModule>` instantiation and
//! `surfaces::split` wake helpers (`WakeGate`, `arm_deadline`, `build_poll_waker`,
//! `slot_failed_stale`) with `0` new `App` fields, no startup `setup_waker`, and no scheduled poll
//! system: the first post-setup, visible reclaim or trim trigger records a coalesced [`Pending`]
//! mask and queues a single `App::later` hop into `drive_poll`, lazily attaching `App::deliverer()`
//! outside any active `slice::poll` or `rest_all` frame.
//!
//! Tab-hide (`SweepMode::HiddenRest`) never initiates a network fetch while hidden and still runs
//! `MediaStore::rest_hidden` and `scheduler.run_rest` synchronously while unloaded. Unstarted
//! `Requested` loads roll back when hidden; in-flight `Loading` slots suspend into
//! `BridgeState::Suspended` (immediately disarming `WakeGate`, detaching the slot waker, dropping
//! the slot so no automatic retry fetch fires while hidden and no stale 15 s deadline persists,
//! and clearing stale media-trim flags) and resume via `sync_visibility` once visible. Transient
//! failures (`stale: false`) after initial retries exhaust disarm cleanly and stay silent until a
//! later visible `Maintenance` or `FullRest` sweep at least `300 s` later, which retries once with
//! `max_retries(0)`. Stale builds (`stale: true`) settle permanently and silently.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

use opencode_kernel::Slot;
use opencode_kit::model::Transcript;
use rune::split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tracked, Tx, WakeKey, Waker};
use rustc_hash::FxHashSet;

use super::super::keep::{
    self, HoldsStamp, UserRetainAction, UserRetainEvent, UserRetainState,
};
use super::super::slice::{self, SliceKind};
use super::super::sweep::{InputActivity, MemorySweep};
use super::super::trim;
use super::super::{SWEEP, is_window_hidden, rest_all};
use super::{SweepMode, media};
use crate::surfaces::split::hook_driver::{HookFuture, HookModule};
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale};
use crate::{App, Route, windows};

/// Unique even ASCII `WakeKey` (`b"mem_rec0"`, LSB `0`, disjoint from all other split wake keys).
const MEMORY_RECLAIM_WAKE_KEY: WakeKey = WakeKey::new(0x6d65_6d5f_7265_6330);
/// Minimum `App::clock` seconds before retrying a transient (`stale: false`) load failure on a
/// later visible `Maintenance` or `FullRest` sweep (`5 minutes`).
const TRANSIENT_RETRY_COOLDOWN_SECS: f64 = 300.0;

const FLAG_MEDIA_CLOSE_SHOWN: u8 = 1 << 0;
const FLAG_MEDIA_CLOSE_DROPPED: u8 = 1 << 1;
const FLAG_TAB_SWITCH: u8 = 1 << 2;
const FLAG_USER_RETAIN: u8 = 1 << 3;
const FLAG_TURN_DIFFS: u8 = 1 << 4;
const FLAG_MAINT_QUIET_TAIL: u8 = 1 << 5;

static MEMORY_RECLAIM_SPLIT: Slot<Option<MemoryReclaimSplit>> = Slot::new_untracked_mut();

struct MemoryReclaimSplit {
    slot: SplitSlot<HookModule>,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    stale_waker_set: bool,
}

impl MemoryReclaimSplit {
    fn new(single_attempt: bool) -> Self {
        // Coerce to `fn() -> HookFuture` to share `HookSplitDriver`'s `SplitSlot` monomorphization.
        let load: fn() -> HookFuture = load_boxed;
        let mut inner = slot(load).with_wake_key(MEMORY_RECLAIM_WAKE_KEY);
        if single_attempt {
            inner.set_options(DEFAULT_SPLIT_SLOT_OPTIONS.with_max_retries(0));
        }
        Self { slot: inner, schedule_poll: None, wake_gate: Arc::default(), stale_waker_set: false }
    }
}

#[derive(Clone, Copy)]
enum StepOutcome {
    Pending(Option<f64>),
    Failed { stale: bool },
    Ready(HookModule),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BridgeState {
    #[default]
    Idle,
    Requested { retry: bool },
    Loading { retry: bool },
    Suspended { retry: bool },
    FailedTransient,
    FailedStale,
    Ready,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PendingSweep {
    #[default]
    None,
    Active,
    Maintenance,
    FullRest,
}

impl PendingSweep {
    const fn from_mode(mode: SweepMode) -> Self {
        match mode {
            SweepMode::Active => Self::Active,
            SweepMode::Maintenance => Self::Maintenance,
            SweepMode::FullRest | SweepMode::HiddenRest => Self::FullRest,
        }
    }

    const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::FullRest, _) | (_, Self::FullRest) => Self::FullRest,
            (Self::Maintenance, _) | (_, Self::Maintenance) => Self::Maintenance,
            (Self::Active, _) | (_, Self::Active) => Self::Active,
            (Self::None, Self::None) => Self::None,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Pending {
    sweep: PendingSweep,
    flags: u8,
}

impl Pending {
    const fn for_sweep(sweep: PendingSweep) -> Self {
        Self { sweep, flags: 0 }
    }

    const fn with_flags(flags: u8) -> Self {
        Self { sweep: PendingSweep::None, flags }
    }

    const fn merge(self, other: Self) -> Self {
        Self { sweep: self.sweep.merge(other.sweep), flags: self.flags | other.flags }
    }

    const fn has(self, flag: u8) -> bool {
        (self.flags & flag) != 0
    }
}

/// `Copy` vtable of plain function pointers installed when `#[rune::split("memory_reclaim")]` loads.
#[derive(Clone, Copy)]
struct MemoryReclaimModule {
    run_tail_hooks: fn(&mut App, SweepMode, &HashSet<String>, f64, bool),
    run_maintenance_quiet_tail: fn(&mut App, &mut Tx),
    run_active_tail_hooks: fn(&mut App, &HashSet<String>, f64),
    run_active_gc_and_heap: fn(&mut App, f64, bool),
    run_maintenance_gc_and_heap: fn(&mut App, f64, bool),
    trim_media_after_tab_close: fn(&mut App, bool, bool),
    drop_transcripts_off_ui: fn(Vec<Transcript>),
    drop_transcripts_now: fn(Vec<Transcript>),
    on_tab_switched: fn(&mut App, Option<&str>),
    sweep_media_store: fn(&mut App, SweepMode, bool, bool, &[String]),
    trim_turn_diffs: fn(&mut App, SweepMode),
    advance_holds_epoch: fn(&mut HoldsStamp, &App, (u64, u64)),
    any_page_work_in_flight: fn(&App) -> bool,
    retain_global_user_messages: fn(&App),
    run_user_retain: fn(&mut App, Vec<u64>, bool, SweepMode, bool, bool) -> bool,
    step_user_retain: fn(&mut UserRetainState, UserRetainEvent) -> UserRetainAction,
}

thread_local! {
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static MODULE: Cell<Option<MemoryReclaimModule>> = const { Cell::new(None) };
    static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    static PENDING: Cell<Pending> = const { Cell::new(Pending { sweep: PendingSweep::None, flags: 0 }) };
    static RETRY_AFTER: Cell<f64> = const { Cell::new(0.0) };
}

fn can_replay_full_rest(s: &App, tx: &Tx) -> bool {
    !tx.input_waiting()
        && Tracked::untracked(&s.running).is_empty()
        && !slice::is_active(s)
        && s.kernel.slots.try_untracked(&SWEEP).is_none_or(|sl| {
            matches!(sl.phase, MemorySweep::Rested)
                && sl.last_input.get() == InputActivity::Quiet
        })
}

#[inline(never)]
fn install_hooks(s: &mut App, tx: &mut Tx) {
    let module = MemoryReclaimModule {
        run_tail_hooks: super::run_tail_hooks_impl,
        run_maintenance_quiet_tail: super::run_maintenance_quiet_tail_impl,
        run_active_tail_hooks: super::run_active_tail_hooks_impl,
        run_active_gc_and_heap: super::run_active_gc_and_heap_impl,
        run_maintenance_gc_and_heap: super::run_maintenance_gc_and_heap_impl,
        trim_media_after_tab_close: media::trim_media_after_tab_close,
        drop_transcripts_off_ui: media::drop_transcripts_off_ui,
        drop_transcripts_now: media::drop_transcripts_now,
        on_tab_switched: media::on_tab_switched,
        sweep_media_store: media::sweep_media_store,
        trim_turn_diffs: trim::trim_turn_diffs_impl,
        advance_holds_epoch: HoldsStamp::advance_local_epoch_after_prune_impl,
        any_page_work_in_flight: keep::any_page_work_in_flight_impl,
        retain_global_user_messages: keep::retain_global_user_messages_impl,
        run_user_retain: keep::run_user_retain_impl,
        step_user_retain: keep::step_user_retain_impl,
    };
    MODULE.set(Some(module));
    STATE.set(BridgeState::Ready);
    let pending = PENDING.replace(Pending::default());
    if pending.sweep == PendingSweep::FullRest && can_replay_full_rest(s, tx) {
        let _rested = rest_all(s, tx);
        return;
    }
    match pending.sweep {
        PendingSweep::FullRest | PendingSweep::Maintenance if !slice::is_active(s) => {
            slice::start(s, tx, tx.clock(), tx.input_waiting(), SliceKind::Maintenance);
            return;
        }
        PendingSweep::Active if !slice::is_active(s) => {
            slice::start(s, tx, tx.clock(), tx.input_waiting(), SliceKind::Active);
            return;
        }
        PendingSweep::None
        | PendingSweep::Active
        | PendingSweep::Maintenance
        | PendingSweep::FullRest => {}
    }
    if pending.has(FLAG_MAINT_QUIET_TAIL) {
        (module.run_maintenance_quiet_tail)(s, tx);
    }
    if pending.has(FLAG_MEDIA_CLOSE_SHOWN) || pending.has(FLAG_MEDIA_CLOSE_DROPPED) {
        media::trim_media_after_tab_close_keep_viewing(
            s,
            pending.has(FLAG_MEDIA_CLOSE_SHOWN),
            pending.has(FLAG_MEDIA_CLOSE_DROPPED),
        );
    } else if pending.has(FLAG_TAB_SWITCH) {
        let incoming = match Tracked::untracked(&s.route) {
            Route::Session { id, .. } => Some(id.clone()),
            _ => None,
        };
        media::trim_after_tab_switch(s, incoming.as_deref());
    }
    if pending.has(FLAG_TURN_DIFFS) {
        (module.trim_turn_diffs)(s, SweepMode::Active);
    }
    if pending.has(FLAG_USER_RETAIN) {
        let safe = !tx.input_waiting() && {
            let win_id = &Tracked::untracked(&s.window).id;
            !windows::any_other_window_unreported(win_id)
                && !windows::any_other_live_window(win_id)
                && !(module.any_page_work_in_flight)(s)
        };
        if safe {
            (module.retain_global_user_messages)(s);
        }
    }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("memory_reclaim")]
    pub(super) async fn load_memory_reclaim_module() -> HookModule {
        HookModule(install_hooks)
    }
}

fn load_boxed() -> HookFuture {
    Box::pin(loader::load_memory_reclaim_module())
}

fn release_driver(s: &mut App) {
    HOST_WAKE.with(|w| *w.borrow_mut() = None);
    if let Some(mut st) = s.kernel.slots.try_get_mut_untracked(&MEMORY_RECLAIM_SPLIT).and_then(Option::take) {
        st.wake_gate.disarm();
        st.slot.clear_waker();
    }
}

fn suspend_loading(s: &mut App, retry: bool) {
    release_driver(s);
    STATE.set(BridgeState::Suspended { retry });
    let mut pending = PENDING.get();
    pending.flags &= !(FLAG_MEDIA_CLOSE_SHOWN | FLAG_MEDIA_CLOSE_DROPPED | FLAG_TAB_SWITCH);
    PENDING.set(pending);
}

fn rollback_requested(retry: bool) {
    STATE.set(if retry { BridgeState::FailedTransient } else { BridgeState::Idle });
    PENDING.set(Pending::default());
}

fn step_and_drive(s: &mut App, tx: &mut Tx, start_retry: Option<bool>) -> bool {
    let existing = HOST_WAKE.with(|w| w.borrow().clone());
    let schedule = existing.unwrap_or_else(|| {
        let built = {
            let _paused = Paused::new();
            build_poll_waker(s, drive_poll)
        };
        HOST_WAKE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&built)));
        built
    });
    let needs_stale = s
        .kernel
        .slots
        .try_untracked(&MEMORY_RECLAIM_SPLIT)
        .and_then(Option::as_ref)
        .is_none_or(|st| !st.stale_waker_set);
    let stale_set = if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        true
    } else {
        false
    };
    let outcome = {
        let st = s
            .kernel
            .slots
            .get_or_default_mut_untracked(&MEMORY_RECLAIM_SPLIT)
            .get_or_insert_with(|| MemoryReclaimSplit::new(start_retry.unwrap_or(false)));
        if stale_set {
            st.stale_waker_set = true;
        }
        if st.schedule_poll.is_none() {
            st.schedule_poll = Some(Arc::clone(&schedule));
            st.slot.set_waker(Arc::clone(&schedule));
        }
        if let Some(retry) = start_retry {
            STATE.set(BridgeState::Loading { retry });
            let _loaded = st.slot.load(tx);
        } else if st.slot.is_loading() || st.slot.is_waiting_retry() {
            let _polled = st.slot.poll(tx);
        }
        if let Some(module) = st.slot.value().copied() {
            StepOutcome::Ready(module)
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            StepOutcome::Failed { stale }
        } else {
            StepOutcome::Pending(
                (st.slot.is_loading() || st.slot.is_waiting_retry())
                    .then(|| st.slot.next_wake_at())
                    .flatten()
                    .filter(|d| d.is_finite()),
            )
        }
    };
    match outcome {
        StepOutcome::Ready(module) => {
            release_driver(s);
            tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
            (module.0)(s, tx);
            true
        }
        StepOutcome::Failed { stale } => {
            PENDING.set(Pending::default());
            if stale {
                STATE.set(BridgeState::FailedStale);
            } else {
                let now = tx.clock();
                RETRY_AFTER.set(if now.is_finite() {
                    now + TRANSIENT_RETRY_COOLDOWN_SECS
                } else {
                    f64::INFINITY
                });
                STATE.set(BridgeState::FailedTransient);
            }
            release_driver(s);
            tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
            false
        }
        StepOutcome::Pending(due) => {
            if let Some(Some(st)) = s.kernel.slots.try_untracked(&MEMORY_RECLAIM_SPLIT) {
                arm_deadline(&st.wake_gate, &schedule, due, tx.clock());
            }
            match due {
                Some(d) => tx.wake_at_key(MEMORY_RECLAIM_WAKE_KEY, d),
                None => tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY),
            }
            false
        }
    }
}

pub(super) fn sync_visibility(s: &mut App) {
    let state = STATE.get();
    if matches!(
        state,
        BridgeState::Idle
            | BridgeState::FailedTransient
            | BridgeState::FailedStale
            | BridgeState::Ready
    ) {
        return;
    }
    if is_window_hidden(s) {
        match state {
            BridgeState::Requested { retry } => rollback_requested(retry),
            BridgeState::Loading { retry } => {
                suspend_loading(s, retry);
                let _paused = Paused::new();
                s.later(Box::new(cancel_wake_job));
            }
            BridgeState::Idle
            | BridgeState::Suspended { .. }
            | BridgeState::FailedTransient
            | BridgeState::FailedStale
            | BridgeState::Ready => {}
        }
    } else if let BridgeState::Suspended { retry } = state
        && Tracked::untracked(&s.waker).is_some()
    {
        STATE.set(BridgeState::Requested { retry });
        let _paused = Paused::new();
        s.later(Box::new(drive_poll_job));
    }
}

fn cancel_wake_job(_s: &mut App, tx: &mut Tx) {
    if !matches!(STATE.get(), BridgeState::Loading { .. }) {
        tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
    }
}

fn drive_poll_job(s: &mut App, tx: &mut Tx) {
    let _polled = drive_poll(s, tx);
}

fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
    if MODULE.get().is_some() {
        return false;
    }
    match STATE.get() {
        BridgeState::Idle | BridgeState::Ready => false,
        BridgeState::FailedTransient | BridgeState::FailedStale => {
            PENDING.set(Pending::default());
            release_driver(s);
            tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
            false
        }
        BridgeState::Requested { retry } if is_window_hidden(s) => {
            rollback_requested(retry);
            release_driver(s);
            tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
            false
        }
        BridgeState::Loading { retry } if is_window_hidden(s) => {
            suspend_loading(s, retry);
            tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
            false
        }
        BridgeState::Suspended { .. } if is_window_hidden(s) => {
            tx.cancel_wake(MEMORY_RECLAIM_WAKE_KEY);
            false
        }
        BridgeState::Suspended { retry } | BridgeState::Requested { retry } => {
            step_and_drive(s, tx, Some(retry))
        }
        BridgeState::Loading { .. } => step_and_drive(s, tx, None),
    }
}

fn record_pending(s: &App, add: Pending) {
    if Tracked::untracked(&s.waker).is_none() || is_window_hidden(s) {
        return;
    }
    let start_retry = match STATE.get() {
        BridgeState::Ready | BridgeState::FailedStale => return,
        BridgeState::Idle => Some(false),
        BridgeState::Suspended { retry } => Some(retry),
        BridgeState::FailedTransient => {
            let now = *s.clock;
            let due = matches!(add.sweep, PendingSweep::Maintenance | PendingSweep::FullRest)
                && now.is_finite()
                && now >= RETRY_AFTER.get();
            if !due {
                return;
            }
            Some(true)
        }
        BridgeState::Requested { .. } | BridgeState::Loading { .. } => None,
    };
    PENDING.set(PENDING.get().merge(add));
    if let Some(retry) = start_retry {
        STATE.set(BridgeState::Requested { retry });
        let _paused = Paused::new();
        s.later(Box::new(drive_poll_job));
    }
}

fn drop_transcripts_eager(mut transcripts: Vec<Transcript>) {
    for t in &mut transcripts {
        t.clear_cold();
    }
    drop(transcripts);
}

pub(super) fn run_tail_hooks(
    s: &mut App,
    mode: SweepMode,
    kept_ids: &HashSet<String>,
    now: f64,
    input_waiting: bool,
) {
    if let Some(m) = MODULE.get() {
        (m.run_tail_hooks)(s, mode, kept_ids, now, input_waiting);
        return;
    }
    if mode.is_hidden_rest() {
        let scheduler = s.kernel.scheduler.clone();
        if scheduler.rest_names().next().is_some() {
            scheduler.run_rest(s, &|id| kept_ids.contains(id));
        }
        return;
    }
    record_pending(s, Pending::for_sweep(PendingSweep::from_mode(mode)));
}

pub(super) fn run_maintenance_quiet_tail(s: &mut App, tx: &mut Tx) {
    if let Some(m) = MODULE.get() {
        (m.run_maintenance_quiet_tail)(s, tx);
        return;
    }
    tx.request_cold_trim();
    record_pending(s, Pending { sweep: PendingSweep::Maintenance, flags: FLAG_MAINT_QUIET_TAIL });
}

pub(super) fn run_active_tail_hooks(s: &mut App, kept_ids: &HashSet<String>, now: f64) {
    if let Some(m) = MODULE.get() {
        (m.run_active_tail_hooks)(s, kept_ids, now);
        return;
    }
    record_pending(s, Pending::for_sweep(PendingSweep::Active));
}

pub(super) fn run_active_gc_and_heap(s: &mut App, now: f64, input_waiting: bool) {
    if let Some(m) = MODULE.get() {
        (m.run_active_gc_and_heap)(s, now, input_waiting);
        return;
    }
    record_pending(s, Pending::for_sweep(PendingSweep::Active));
}

pub(super) fn run_maintenance_gc_and_heap(s: &mut App, now: f64, input_waiting: bool) {
    if let Some(m) = MODULE.get() {
        (m.run_maintenance_gc_and_heap)(s, now, input_waiting);
        return;
    }
    record_pending(s, Pending::for_sweep(PendingSweep::Maintenance));
}

pub(in super::super) fn trim_media_after_tab_close(s: &mut App, was_shown: bool, dropped_any: bool) {
    if let Some(m) = MODULE.get() {
        (m.trim_media_after_tab_close)(s, was_shown, dropped_any);
        return;
    }
    if was_shown
        && matches!(Tracked::untracked(&s.route), Route::Home)
        && Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some()
    {
        s.composer_ext.attach.store.clear_viewing();
    }
    let mut flags = 0;
    if was_shown {
        flags |= FLAG_MEDIA_CLOSE_SHOWN;
    }
    if dropped_any {
        flags |= FLAG_MEDIA_CLOSE_DROPPED;
    }
    if flags != 0 {
        record_pending(s, Pending::with_flags(flags));
    }
}

pub(in super::super) fn drop_transcripts_off_ui(transcripts: Vec<Transcript>) {
    if let Some(m) = MODULE.get() {
        (m.drop_transcripts_off_ui)(transcripts);
        return;
    }
    drop_transcripts_eager(transcripts);
}

pub(in super::super) fn drop_transcripts_now(transcripts: Vec<Transcript>) {
    if let Some(m) = MODULE.get() {
        (m.drop_transcripts_now)(transcripts);
        return;
    }
    drop_transcripts_eager(transcripts);
}

pub(in super::super) fn on_tab_switched(s: &mut App, incoming_session: Option<&str>) {
    if let Some(m) = MODULE.get() {
        (m.on_tab_switched)(s, incoming_session);
        return;
    }
    let (viewing, has_media) = {
        let store = Tracked::untracked(&s.composer_ext.attach.store);
        (store.viewing.is_some(), store.needs_tab_switch_pins() || store.ref_bytes() > 0)
    };
    if viewing {
        s.composer_ext.attach.store.clear_viewing();
    }
    if has_media {
        record_pending(s, Pending::with_flags(FLAG_TAB_SWITCH));
    }
}

pub(in super::super) fn sweep_media_store(
    s: &mut App,
    mode: SweepMode,
    is_initial: bool,
    has_surface: bool,
    other_shown: &[String],
) {
    if let Some(m) = MODULE.get() {
        (m.sweep_media_store)(s, mode, is_initial, has_surface, other_shown);
        return;
    }
    if mode.is_hidden_rest() {
        let store = Tracked::untracked(&s.composer_ext.attach.store);
        if is_initial && has_surface {
            let active_refs = media::collect_visible_ref_hashes(s, other_shown);
            let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
            store.rest_hidden(pinned, &active_refs, true);
        } else {
            store.rest_hidden(&[], &FxHashSet::default(), false);
        }
        return;
    }
    record_pending(s, Pending::for_sweep(PendingSweep::from_mode(mode)));
}

pub(in super::super) fn trim_turn_diffs(s: &mut App, mode: SweepMode) {
    if let Some(m) = MODULE.get() {
        (m.trim_turn_diffs)(s, mode);
        return;
    }
    if !mode.is_hidden_rest() {
        record_pending(s, Pending::with_flags(FLAG_TURN_DIFFS));
    }
}

pub(in super::super) fn advance_holds_epoch(
    stamp: &mut HoldsStamp,
    s: &App,
    epoch_before: (u64, u64),
) {
    if let Some(m) = MODULE.get() {
        (m.advance_holds_epoch)(stamp, s, epoch_before);
    }
}

pub(in super::super) fn any_page_work_in_flight(s: &App) -> bool {
    if let Some(m) = MODULE.get() {
        return (m.any_page_work_in_flight)(s);
    }
    record_pending(s, Pending::with_flags(FLAG_USER_RETAIN));
    true
}

pub(in super::super) fn retain_global_user_messages(s: &App) {
    if let Some(m) = MODULE.get() {
        (m.retain_global_user_messages)(s);
        return;
    }
    record_pending(s, Pending::with_flags(FLAG_USER_RETAIN));
}

pub(in super::super) fn run_user_retain(
    s: &mut App,
    current: Vec<u64>,
    removed_any: bool,
    mode: SweepMode,
    other_unreported: bool,
    input_waiting: bool,
) -> bool {
    if let Some(m) = MODULE.get() {
        return (m.run_user_retain)(s, current, removed_any, mode, other_unreported, input_waiting);
    }
    match mode {
        SweepMode::HiddenRest => {}
        SweepMode::Active => {
            // Preserve the two-sweep `>= 25 s` grace policy: never escalate an active sweep to
            // immediate `retain_global_user_messages`. `UserRetainState` stays `Unprimed` /
            // `Pending` so `run_user_retain` evaluates `ActiveGrace` after the chunk loads.
            record_pending(s, Pending::for_sweep(PendingSweep::Active));
        }
        SweepMode::Maintenance => {
            let flags = if !other_unreported && !input_waiting { FLAG_USER_RETAIN } else { 0 };
            record_pending(s, Pending { sweep: PendingSweep::Maintenance, flags });
        }
        SweepMode::FullRest => {
            let flags = if !other_unreported { FLAG_USER_RETAIN } else { 0 };
            record_pending(s, Pending { sweep: PendingSweep::FullRest, flags });
        }
    }
    false
}

pub(in super::super) fn step_user_retain(
    state: &mut UserRetainState,
    event: UserRetainEvent,
) -> UserRetainAction {
    if let Some(m) = MODULE.get() {
        return (m.step_user_retain)(state, event);
    }
    if matches!(event, UserRetainEvent::ExternalDeferred) {
        *state = UserRetainState::Pending;
    }
    UserRetainAction::None
}
