//! Async loader coordination, `SplitSlot` vtable, keyed wake cancellation, and stale/transient
//! failure handling for `#[rune::split("rune_mcp")]`
//! (`all(target_arch = "wasm32", rune_wasm_split)`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;
#[cfg(feature = "perf-monitor")]
use std::sync::OnceLock;

use opencode_kernel::Slot;
#[cfg(feature = "perf-monitor")]
use opencode_kit::client_mcp::McpTool;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
use rune::{Tracked, Tx, WakeKey, Waker};

use super::super::{
    RUNE_MCP_STAMP, close_rune_mcp_impl, has_idle_grace_impl, has_pending_mail_impl,
    is_deferring_route_sync, is_quiet_settled_impl, next_defer_due_impl, on_active_impl,
    on_rest_impl, poll_impl, reset_mcp_wake, setup_rune_mcp_impl,
};
use super::control::{self, ControlSplit};
use super::sync_parked_impl;
use super::wake::{
    MAX_PARKED_BUSY, ServerOrigin, active_server_eligible,
    capture_parked_origin, has_active_busy_tab, has_live_parked_busy, has_non_empty_dir,
    has_parked_busy_tab, needs_record_active_busy, record_origin, seed_parked_busy,
    server_signed_out, wants_load_for_eligible,
};
use crate::servers::runtime::same_peer_key;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale,
};
use crate::{App, Source};

/// Unique even 64-bit ASCII wake key (`"rune_mcp"`), disjoint from `SYNC_DEFER_WAKE_KEY`
/// (`"runemcp1"`), `GRACE_SWEEP_WAKE_KEY` (`"runemcp2"`), and odd hashed `cold_pack` keys.
const RUNE_MCP_WAKE_KEY: WakeKey = WakeKey::new(0x7275_6e65_5f6d_6370);

static RUNE_MCP_SPLIT: Slot<RuneMcpSplit> = Slot::new_untracked_mut();

#[cfg(feature = "perf-monitor")]
thread_local! {
    static READY_MODULE: Cell<Option<RuneMcpModule>> = const { Cell::new(None) };
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("rune_mcp")]`.
#[derive(Clone, Copy)]
struct RuneMcpModule {
    setup: fn(&mut App, Waker),
    close: fn(&mut App),
    poll: fn(&mut App, &mut Tx) -> bool,
    sync_parked: fn(&mut App),
    is_quiet_settled: fn(&App, f64, bool, bool) -> bool,
    has_pending_mail: fn(&App) -> bool,
    has_idle_grace: fn(&App) -> bool,
    next_defer_due: fn(&App) -> Option<f64>,
    on_rest: fn(&App, &mut Tx),
    on_active: fn(&App),
    #[cfg(feature = "perf-monitor")]
    tools_catalog: fn() -> Arc<[McpTool]>,
}

fn build_module() -> RuneMcpModule {
    RuneMcpModule {
        setup: setup_rune_mcp_impl,
        close: close_rune_mcp_impl,
        poll: poll_impl,
        sync_parked: sync_parked_impl,
        is_quiet_settled: is_quiet_settled_impl,
        has_pending_mail: has_pending_mail_impl,
        has_idle_grace: has_idle_grace_impl,
        next_defer_due: next_defer_due_impl,
        on_rest: on_rest_impl,
        on_active: on_active_impl,
        #[cfg(feature = "perf-monitor")]
        tools_catalog: opencode_feature_workspace_tools::rune_mcp::tools::catalog,
    }
}

mod loader {
    use super::{RuneMcpModule, build_module};

    #[rune::split("rune_mcp")]
    pub(super) async fn load_rune_mcp_module() -> RuneMcpModule {
        build_module()
    }
}

struct RuneMcpSplit {
    slot: SplitSlot<RuneMcpModule>,
    control: Option<Box<ControlSplit>>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    stale_waker_set: bool,
    wake_gate: Arc<WakeGate>,
    wake_armed: Cell<bool>,
    parked_busy: Vec<ServerOrigin>,
}

impl Default for RuneMcpSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_rune_mcp_module).with_wake_key(RUNE_MCP_WAKE_KEY),
            control: None,
            phase: LoadPhase::Idle,
            schedule_poll: None,
            stale_waker_set: false,
            wake_gate: Arc::default(),
            wake_armed: Cell::new(false),
            parked_busy: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Idle,
    Pending,
    Failed { stale: bool, logged: bool },
    Ready(RuneMcpModule),
}

#[inline]
fn slot_ref(s: &App) -> Option<&RuneMcpSplit> {
    s.kernel.slots.try_untracked(&RUNE_MCP_SPLIT)
}

#[inline]
fn slot_mut(s: &mut App) -> Option<&mut RuneMcpSplit> {
    s.kernel.slots.try_get_mut_untracked(&RUNE_MCP_SPLIT)
}

#[inline]
fn slot_init(s: &mut App) -> &mut RuneMcpSplit {
    s.kernel.slots.get_or_default_mut_untracked(&RUNE_MCP_SPLIT)
}

#[inline]
pub(super) fn control_ref(s: &App) -> Option<&ControlSplit> {
    slot_ref(s)?.control.as_deref()
}

#[inline]
pub(super) fn control_mut(s: &mut App) -> Option<&mut ControlSplit> {
    slot_mut(s)?.control.as_deref_mut()
}

#[inline]
pub(super) fn control_init(s: &mut App) -> &mut ControlSplit {
    slot_init(s).control.get_or_insert_with(|| Box::new(ControlSplit::new()))
}

#[inline]
pub(super) fn touch_split(s: &mut App) {
    s.kernel.slots.touch(&RUNE_MCP_SPLIT);
}

#[inline]
fn is_closed(s: &App) -> bool {
    s.kernel.slots.try_untracked(&RUNE_MCP_STAMP).is_some_and(|cell| cell.closed.get())
}

#[inline]
fn ready_module(s: &App) -> Option<RuneMcpModule> {
    let st = slot_ref(s)?;
    (st.phase == LoadPhase::Initialized)
        .then(|| st.slot.value().copied())
        .flatten()
}

#[cfg(feature = "perf-monitor")]
#[inline]
fn record_ready_module(module: RuneMcpModule) {
    READY_MODULE.set(Some(module));
}

#[cfg(not(feature = "perf-monitor"))]
#[inline]
fn record_ready_module(_module: RuneMcpModule) {}

#[cfg(feature = "perf-monitor")]
fn empty_catalog() -> Arc<[McpTool]> {
    static EMPTY: OnceLock<Arc<[McpTool]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::<[McpTool]>::from([])))
}

#[cfg(feature = "perf-monitor")]
pub(super) fn tools_catalog() -> Arc<[McpTool]> {
    READY_MODULE.get().map_or_else(empty_catalog, |m| (m.tools_catalog)())
}

#[inline]
pub(super) fn is_due(due: Option<f64>, now: f64) -> bool {
    due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d))
}

#[inline]
fn is_slot_stale(st: &RuneMcpSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true })
        || slot_failed_stale(&st.slot) == Some(true)
}

fn mark_stale(st: &mut RuneMcpSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.wake_gate.disarm();
    st.parked_busy.clear();
    !was_stale
}

fn restore_phase_if_idle(st: &mut RuneMcpSplit) {
    st.wake_gate.disarm();
    if st.phase == LoadPhase::Initialized || matches!(st.phase, LoadPhase::Failed { stale: true }) {
        return;
    }
    if !st.slot.is_loading() && !st.slot.is_waiting_retry() {
        st.phase = match slot_failed_stale(&st.slot) {
            Some(true) => LoadPhase::Failed { stale: true },
            Some(false) | None => LoadPhase::Idle,
        };
    } else if st.phase.is_requested() {
        st.phase = LoadPhase::Idle;
    }
}

fn drive_requested(st: &mut RuneMcpSplit, tx: &mut Tx) -> bool {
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

fn refresh_parked_busy(s: &mut App, eligible: bool) {
    let active_origin = (eligible && has_active_busy_tab(s, s.checkout.active_untracked()))
        .then(|| ServerOrigin::capture_active(s))
        .flatten();
    let keep_mask: Vec<bool> = slot_ref(s).map_or_else(Vec::new, |st| {
        let active = s.checkout.active_untracked();
        st.parked_busy
            .iter()
            .map(|o| {
                if !o.matches_shallow(s) {
                    return false;
                }
                if o.requested == *active {
                    eligible && has_active_busy_tab(s, active)
                } else {
                    has_parked_busy_tab(s, &o.requested)
                }
            })
            .collect()
    });
    if let Some(st) = slot_mut(s) {
        let mut idx = 0;
        st.parked_busy.retain(|_| {
            let keep = keep_mask.get(idx).copied().unwrap_or(false);
            idx += 1;
            keep
        });
        if let Some(origin) = active_origin {
            record_origin(&mut st.parked_busy, origin);
        }
    }
    let candidates: Vec<ServerKey> = {
        let active = s.checkout.active_untracked();
        let tracked = slot_ref(s).map_or(&[][..], |st| st.parked_busy.as_slice());
        let mut out: Vec<ServerKey> = Vec::new();
        for t in Tracked::untracked(&s.tabs) {
            if t.is_draft()
                || t.server == *active
                || same_peer_key(&t.server, active)
                || server_signed_out(&t.server)
                || !s.checkout.snap_busy(&t.server, &t.id)
                || !has_non_empty_dir(t.directory.as_str())
                || tracked.iter().any(|o| o.requested == t.server || same_peer_key(&o.resolved, &t.server))
                || out.iter().any(|k| *k == t.server || same_peer_key(k, &t.server))
            {
                continue;
            }
            out.push(t.server.clone());
            if out.len() >= MAX_PARKED_BUSY {
                break;
            }
        }
        out
    };
    for key in candidates {
        if let Some(origin) = capture_parked_origin(s, &key)
            && let Some(st) = slot_mut(s)
        {
            record_origin(&mut st.parked_busy, origin);
        }
    }
}

fn needs_poll_step(
    s: &App,
    st: &RuneMcpSplit,
    deferring: bool,
    eligible: bool,
    wants: bool,
    now: f64,
) -> bool {
    if matches!(st.phase, LoadPhase::Failed { stale: true }) {
        return st.wake_armed.get();
    }
    let track_busy = (st.phase.is_requested() || st.slot.value().is_some())
        && eligible
        && needs_record_active_busy(s, &st.parked_busy);
    if st.slot.value().is_some() {
        if !deferring && wants {
            return true;
        }
        return st.phase.is_requested() || st.wake_armed.get() || track_busy;
    }
    if deferring {
        if !st.phase.is_requested() {
            return st.wake_armed.get();
        }
        let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
        let backoff_due = st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
        return st.slot.is_idle() || st.slot.is_failed() || active_load || backoff_due || track_busy;
    }
    if !wants {
        return st.phase.is_requested()
            || st.wake_armed.get()
            || (matches!(st.phase, LoadPhase::Failed { stale: false })
                && !st.slot.is_loading()
                && !st.slot.is_waiting_retry());
    }
    if matches!(st.phase, LoadPhase::Failed { stale: false }) {
        return st.wake_armed.get();
    }
    if st.phase == LoadPhase::Idle {
        return true;
    }
    let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
    let backoff_due = st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
    st.slot.is_idle() || st.slot.is_failed() || active_load || backoff_due || track_busy
}

fn on_wake_poll(s: &mut App, tx: &mut Tx) -> bool {
    if ready_module(s).is_some() {
        return false;
    }
    poll_unloaded(s, tx)
}

fn ensure_waker(s: &mut App) {
    let (needs_poll, needs_stale) = slot_ref(s)
        .map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        slot_init(s).stale_waker_set = true;
    }
    if !needs_poll {
        return;
    }
    let schedule = build_poll_waker(s, on_wake_poll);
    let st = slot_init(s);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) {
        st.wake_armed.set(valid.is_some());
        match st.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
            None => st.wake_gate.disarm(),
        }
    }
    if let Some(d) = valid {
        tx.wake_at_key(RUNE_MCP_WAKE_KEY, d);
    } else {
        tx.cancel_wake(RUNE_MCP_WAKE_KEY);
    }
}

fn cancel_wake_only(s: &mut App, tx: &mut Tx) {
    let allow = is_closed(s) || slot_ref(s).is_none_or(|st| !st.phase.is_requested());
    if allow {
        sync_wake(s, tx, None, tx.clock());
    }
}

fn take_setup_waker(s: &App) -> Waker {
    s.kernel
        .slots
        .try_untracked(&RUNE_MCP_STAMP)
        .and_then(|cell| cell.pending_waker.borrow_mut().take())
        .or_else(|| Tracked::untracked(&s.waker).clone())
        .unwrap_or_else(|| Arc::new(|| {}))
}

fn expire_unloaded_plugin_calls(s: &mut App, tx: &mut Tx) -> bool {
    if Tracked::untracked(&s.plugins).mcp_calls.borrow().is_empty() {
        reset_mcp_wake(s);
        return false;
    }
    crate::plugin_host::commands::expire_calls(s, tx)
}

pub(super) fn setup(s: &mut App, waker: Waker) {
    control::setup(s);
    if let Some(cell) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
        cell.closed.set(false);
    }
    if let Some(m) = ready_module(s) {
        (m.setup)(s, waker);
        return;
    }
    rune::split::set_stale_build_waker(Arc::clone(&waker));
    if let Some(cell) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
        *cell.pending_waker.borrow_mut() = Some(waker);
    }
}

pub(super) fn close(s: &mut App) {
    control::close(s);
    if let Some(m) = ready_module(s) {
        (m.close)(s);
        return;
    }
    reset_mcp_wake(s);
    if let Some(cell) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
        cell.closed.set(true);
    }
    let (changed, needs_cancel) = slot_mut(s).map_or((false, false), |st| {
        let prev = st.phase;
        let had_parked = !st.parked_busy.is_empty();
        st.parked_busy.clear();
        restore_phase_if_idle(st);
        (st.phase != prev || had_parked, st.wake_armed.get() || st.slot.next_wake_at().is_some())
    });
    if changed {
        s.kernel.slots.touch(&RUNE_MCP_SPLIT);
    }
    if needs_cancel {
        s.later(Box::new(cancel_wake_only));
    }
}

pub(super) fn on_rest(s: &App, tx: &mut Tx) {
    control::on_rest(s, tx);
    if let Some(m) = ready_module(s) {
        (m.on_rest)(s, tx);
        return;
    }
    let Some(st) = slot_ref(s) else { return };
    let keep = !is_closed(s)
        && st.phase.is_requested()
        && (is_deferring_route_sync(s)
            || (active_server_eligible(s)
                && (wants_load_for_eligible(s) || has_live_parked_busy(s, &st.parked_busy))));
    if !keep {
        sync_wake(s, tx, None, tx.clock());
    }
}

pub(super) fn on_active(s: &App) {
    if let Some(m) = ready_module(s) {
        (m.on_active)(s);
    }
}

pub(super) fn has_pending_mail(s: &App) -> bool {
    control::has_pending(s) || ready_module(s).is_some_and(|m| (m.has_pending_mail)(s))
}

pub(super) fn has_idle_grace(s: &App) -> bool {
    ready_module(s).is_some_and(|m| (m.has_idle_grace)(s))
}

pub(super) fn next_defer_due(s: &App) -> Option<f64> {
    let ctl_due = control::next_wake_due(s);
    let mcp_due = if let Some(m) = ready_module(s) {
        (m.next_defer_due)(s)
    } else if is_closed(s) {
        None
    } else {
        slot_ref(s)
            .filter(|st| {
                st.phase.is_requested() && st.slot.is_waiting_retry() && st.wake_armed.get()
            })
            .and_then(|st| st.slot.next_wake_at().filter(|d| d.is_finite()))
    };
    match (mcp_due, ctl_due) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

pub(super) fn is_quiet_settled(s: &App, now: f64, full_mode: bool, input_waiting: bool) -> bool {
    if !control::is_settled(s, now) {
        return false;
    }
    if let Some(m) = ready_module(s) {
        return (m.is_quiet_settled)(s, now, full_mode, input_waiting);
    }
    if Tracked::untracked(&s.plugins).mcp_calls.borrow().is_empty() {
        reset_mcp_wake(s);
    } else {
        return false;
    }
    if is_closed(s) {
        return slot_ref(s).is_none_or(|st| {
            !st.wake_armed.get() && !st.phase.is_requested() && st.parked_busy.is_empty()
        });
    }
    let deferring = is_deferring_route_sync(s);
    let eligible = active_server_eligible(s);
    let raw_wants = !deferring && eligible && wants_load_for_eligible(s);
    slot_ref(s).map_or(!raw_wants, |st| {
        let wants = raw_wants
            || (!deferring && eligible && has_live_parked_busy(s, &st.parked_busy));
        !needs_poll_step(s, st, deferring, eligible, wants, now)
    })
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let ctl_changed = control::poll(s, tx);
    let mcp_changed = match ready_module(s) {
        Some(m) => (m.poll)(s, tx),
        None => poll_unloaded(s, tx),
    };
    ctl_changed || mcp_changed
}

fn step_slot(
    st: &mut RuneMcpSplit,
    deferring: bool,
    wants: bool,
    now: f64,
    tx: &mut Tx,
) -> (bool, Outcome) {
    if is_slot_stale(st) {
        let became_stale = mark_stale(st);
        return (became_stale, Outcome::Failed { stale: true, logged: became_stale });
    }
    if let Some(m) = st.slot.value().copied() {
        st.wake_gate.disarm();
        if deferring || !wants {
            let prev = st.phase;
            st.phase = LoadPhase::Idle;
            return (prev != LoadPhase::Idle, Outcome::Idle);
        }
        return (true, Outcome::Ready(m));
    }
    let drive = wants || (deferring && st.phase.is_requested());
    if !drive {
        let prev = st.phase;
        restore_phase_if_idle(st);
        return (st.phase != prev, Outcome::Idle);
    }
    let mut changed = false;
    if wants && !deferring && st.phase == LoadPhase::Idle {
        let retry = slot_failed_stale(&st.slot) == Some(false);
        if retry {
            st.wake_gate.disarm();
        }
        st.phase = LoadPhase::Requested { retry };
        changed = true;
    }
    let started = st.phase.is_requested() && drive_requested(st, tx);
    changed |= started;
    let should_poll = started
        || st.slot.value().is_some()
        || st.slot.is_failed()
        || !st.slot.is_waiting_retry()
        || is_due(st.slot.next_wake_at(), now);
    if should_poll {
        changed |= st.slot.poll(tx);
    }
    if st.slot.next_wake_at().is_some() {
        st.wake_armed.set(true);
    }
    if let Some(m) = st.slot.value().copied() {
        st.wake_gate.disarm();
        if deferring || !wants {
            let prev = st.phase;
            st.phase = LoadPhase::Idle;
            return (changed || prev != LoadPhase::Idle, Outcome::Idle);
        }
        return (true, Outcome::Ready(m));
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.wake_gate.disarm();
        let transitioned =
            !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        if stale {
            let _marked = mark_stale(st);
        } else {
            st.phase = LoadPhase::Failed { stale: false };
        }
        return (changed || transitioned, Outcome::Failed { stale, logged: transitioned });
    }
    (changed, Outcome::Pending)
}

fn poll_closed(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let had_state = slot_ref(s).is_some_and(|st| {
        st.wake_armed.get() || st.phase.is_requested() || !st.parked_busy.is_empty()
    });
    if had_state {
        if let Some(st) = slot_mut(s) {
            st.parked_busy.clear();
            restore_phase_if_idle(st);
        }
        sync_wake(s, tx, None, now);
        s.kernel.slots.touch(&RUNE_MCP_SPLIT);
    } else {
        tx.cancel_wake(RUNE_MCP_WAKE_KEY);
    }
    expire_unloaded_plugin_calls(s, tx)
}

fn poll_unloaded(s: &mut App, tx: &mut Tx) -> bool {
    let now = tx.clock();
    if is_closed(s) {
        return poll_closed(s, now, tx);
    }
    let deferring = is_deferring_route_sync(s);
    let eligible = active_server_eligible(s);
    let raw_wants = !deferring && eligible && wants_load_for_eligible(s);
    if let Some(st) = slot_ref(s) {
        let wants = raw_wants
            || (!deferring && eligible && has_live_parked_busy(s, &st.parked_busy));
        if !needs_poll_step(s, st, deferring, eligible, wants, now) {
            let rearm = ((wants || deferring) && st.phase.is_requested() && st.slot.is_waiting_retry())
                .then(|| st.slot.next_wake_at())
                .flatten();
            if rearm.is_some() || st.wake_armed.get() {
                sync_wake(s, tx, rearm, now);
            }
            return expire_unloaded_plugin_calls(s, tx);
        }
    } else if !raw_wants {
        tx.cancel_wake(RUNE_MCP_WAKE_KEY);
        return expire_unloaded_plugin_calls(s, tx);
    }
    let is_stale = slot_ref(s).is_some_and(is_slot_stale);
    let keep_alive = !is_stale
        && (raw_wants
            || slot_ref(s).is_some_and(|st| {
                st.phase.is_requested()
                    || st.slot.value().is_some()
                    || (!deferring && eligible && has_live_parked_busy(s, &st.parked_busy))
            }));
    if keep_alive {
        ensure_waker(s);
    }
    let track_origins = !is_stale
        && (keep_alive || slot_ref(s).is_some_and(|st| !st.parked_busy.is_empty()));
    if track_origins {
        refresh_parked_busy(s, eligible);
    }
    let eligible = active_server_eligible(s);
    let wants = !deferring
        && eligible
        && (wants_load_for_eligible(s)
            || slot_ref(s).is_some_and(|st| has_live_parked_busy(s, &st.parked_busy)));
    let (changed, outcome) = step_slot(slot_init(s), deferring, wants, now, tx);
    match outcome {
        Outcome::Idle => {
            if !matches!(Tracked::untracked(&s.source), Source::Live { .. })
                && let Some(st) = slot_mut(s)
            {
                st.parked_busy.clear();
            }
            if changed {
                s.kernel.slots.touch(&RUNE_MCP_SPLIT);
            }
            sync_wake(s, tx, None, tx.clock());
            let expired = expire_unloaded_plugin_calls(s, tx);
            changed || expired
        }
        Outcome::Pending => {
            if changed {
                s.kernel.slots.touch(&RUNE_MCP_SPLIT);
            }
            let due = slot_ref(s)
                .filter(|st| st.phase.is_requested() && (wants || deferring))
                .and_then(|st| st.slot.next_wake_at());
            sync_wake(s, tx, due, tx.clock());
            let expired = expire_unloaded_plugin_calls(s, tx);
            changed || expired
        }
        Outcome::Failed { stale, logged } => {
            if changed {
                s.kernel.slots.touch(&RUNE_MCP_SPLIT);
            }
            sync_wake(s, tx, None, tx.clock());
            if logged {
                let msg = if stale {
                    "rune_mcp: split chunk is stale; reload the page to re-enable client MCP"
                } else {
                    "rune_mcp: split chunk failed to load; client MCP paused until next session"
                };
                opencode_kernel::diag_eprintln!("{msg}");
            }
            let expired = expire_unloaded_plugin_calls(s, tx);
            changed || expired
        }
        Outcome::Ready(m) => {
            sync_wake(s, tx, None, tx.clock());
            let origins = slot_mut(s).map_or_else(Vec::new, |st| std::mem::take(&mut st.parked_busy));
            let waker = take_setup_waker(s);
            (m.setup)(s, waker);
            seed_parked_busy(s, origins, m.sync_parked);
            if let Some(st) = slot_mut(s) {
                st.phase = LoadPhase::Initialized;
            }
            record_ready_module(m);
            s.kernel.slots.touch(&RUNE_MCP_SPLIT);
            let _polled = (m.poll)(s, tx);
            true
        }
    }
}
