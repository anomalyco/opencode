//! Lazy WebAssembly code-splitting boundary (`#[rune::split("rune_mcp_control")]`) for
//! `plugin_host::native::app_control::call` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Per-window state lives lazily inside `RUNE_MCP_SPLIT` (`0` new `App` fields, `0` new `Slot`
//! statics, `0` eager `KernelBuilder::register_slot` calls, and `0` explicitly declared
//! `WakeKey`s; `SplitSlot::new_with` calls `mint_wake_key()` on first slot creation). While the
//! chunk downloads, host-control MCP calls queue in FIFO order up to [`MAX_PENDING_CALLS`].
//! Closing or resetting cancels queued calls and drops the pending waiter without aborting an
//! already-started browser fetch.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock, Weak};

use opencode_feature_workspace_tools::rune_mcp::SESSION_NOT_OPEN_ERROR;
use opencode_kit::client_mcp::{McpCall, McpResult};
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tracked, Tx, Waker};

use super::lazy::{self, control_mut, control_ref, is_due};
use crate::App;
use crate::surfaces::split::{LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale};

const MAX_PENDING_CALLS: usize = 16;
const QUEUE_FULL_ERROR: &str = "Host control MCP queue is full; retry shortly.";
const LOAD_FAILED_ERROR: &str = "Host control MCP chunk failed to load; retry the call.";
const LOAD_STALE_ERROR: &str =
    "Host control MCP chunk is stale; reload the page and retry the call.";
const CLOSED_ERROR: &str = "Host control MCP request cancelled: window closed.";
const ORIGIN_CHANGED_ERROR: &str = "Host control MCP request cancelled: active server changed.";

type ControlCallFn = fn(&mut App, McpCall, &mut Tx) -> Option<McpCall>;

/// Host callbacks owned by `rune_mcp` so `control` avoids static edges into `rune_mcp` or plugins.
#[derive(Clone, Copy)]
pub(super) struct DispatchHooks {
    pub(super) refusal: fn(&App) -> Option<&'static str>,
    pub(super) endpoint: fn(&App) -> Option<(String, u64)>,
    pub(super) folder_active: fn(&App, &(String, u64), &str) -> bool,
    pub(super) unhandled: fn(&mut App, &str, McpCall, &mut Tx),
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("rune_mcp_control")]`.
#[derive(Clone, Copy)]
struct ControlModule {
    call: ControlCallFn,
}

static LOADED_CONTROL: OnceLock<ControlModule> = OnceLock::new();

thread_local! {
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

struct ResetDraining;

impl Drop for ResetDraining {
    fn drop(&mut self) {
        DRAINING.set(false);
    }
}

mod loader {
    use super::ControlModule;

    #[rune::split("rune_mcp_control")]
    pub(super) async fn load_rune_mcp_control_module() -> ControlModule {
        ControlModule { call: crate::plugin_host::native::app_control::call }
    }
}

struct PendingCall {
    session_id: String,
    call: McpCall,
    origin_token: Weak<()>,
    origin_endpoint: Option<(String, u64)>,
    hooks: DispatchHooks,
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending(Option<f64>),
    Failed { stale: bool },
    Ready(ControlModule),
}

/// Per-window loader slot, wake gate, and bounded FIFO queue for `rune_mcp_control`.
pub(super) struct ControlSplit {
    slot: Option<SplitSlot<ControlModule>>,
    phase: LoadPhase,
    closed: bool,
    reset_pending: bool,
    wake_armed: Cell<bool>,
    stale_waker_set: bool,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending: VecDeque<PendingCall>,
}

impl ControlSplit {
    pub(super) fn new() -> Self {
        Self {
            slot: None,
            phase: LoadPhase::Idle,
            closed: false,
            reset_pending: false,
            wake_armed: Cell::new(false),
            stale_waker_set: false,
            schedule_poll: None,
            wake_gate: Arc::default(),
            pending: VecDeque::new(),
        }
    }

    #[inline]
    fn is_active(&self) -> bool {
        self.slot.as_ref().is_some_and(|sl| sl.is_loading() || sl.is_waiting_retry())
    }

    #[inline]
    fn is_stale(&self) -> bool {
        matches!(self.phase, LoadPhase::Failed { stale: true })
            || self.slot.as_ref().and_then(slot_failed_stale) == Some(true)
    }

    #[inline]
    fn needs_cleanup(&self) -> bool {
        self.reset_pending
            || self.wake_armed.get()
            || self.phase.is_requested()
            || self.is_active()
    }

    fn clear_waker(&mut self) {
        self.wake_gate.disarm();
        self.schedule_poll = None;
        if let Some(sl) = self.slot.as_mut() {
            sl.clear_waker();
        }
    }

    fn restore_idle(&mut self) {
        if self.phase == LoadPhase::Initialized
            || matches!(self.phase, LoadPhase::Failed { stale: true })
        {
            return;
        }
        let stale = self.slot.as_ref().and_then(slot_failed_stale);
        if stale == Some(true) {
            self.phase = LoadPhase::Failed { stale: true };
        } else if self.phase.is_requested() || (!self.is_active() && stale.is_some()) {
            self.phase = LoadPhase::Idle;
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
// Any remaining queued `McpCall` replies with a cancellation error on drop.
impl Drop for ControlSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        if let Some(sl) = self.slot.as_mut() {
            sl.clear_waker();
        }
    }
}

#[inline]
fn is_closed(s: &App) -> bool {
    control_ref(s).is_some_and(|ctl| ctl.closed)
}

#[inline]
fn has_queued_calls(s: &App) -> bool {
    control_ref(s).is_some_and(|ctl| !ctl.pending.is_empty())
}

#[inline]
fn ready_call(s: &App) -> Option<ControlCallFn> {
    if let Some(module) = LOADED_CONTROL.get() {
        return Some(module.call);
    }
    control_ref(s)?.slot.as_ref()?.value().map(|module| module.call)
}

fn pop_pending(s: &mut App) -> Option<PendingCall> {
    control_mut(s)?.pending.pop_front()
}

fn drain_error(s: &mut App, message: &'static str) -> bool {
    let mut drained = false;
    while let Some(item) = pop_pending(s) {
        drained = true;
        item.call.respond(McpResult::error(message));
    }
    drained
}

fn drain_ready_guarded(s: &mut App, call_fn: ControlCallFn, tx: &mut Tx) -> bool {
    DRAINING.set(true);
    let _guard = ResetDraining;
    let mut drained = false;
    while let Some(item) = pop_pending(s) {
        drained = true;
        if is_closed(s) {
            item.call.respond(McpResult::error(CLOSED_ERROR));
            continue;
        }
        if item.origin_token.upgrade().is_none()
            || !Weak::ptr_eq(&item.origin_token, &s.server_jobs_token())
        {
            item.call.respond(McpResult::error(ORIGIN_CHANGED_ERROR));
            continue;
        }
        if let Some(reason) = (item.hooks.refusal)(s) {
            item.call.respond(McpResult::error(reason));
            continue;
        }
        let folder_open = item
            .origin_endpoint
            .as_ref()
            .is_some_and(|ep| (item.hooks.folder_active)(s, ep, &item.call.directory));
        if !folder_open {
            item.call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
            continue;
        }
        if let Some(rest) = call_fn(s, item.call, tx) {
            (item.hooks.unhandled)(s, &item.session_id, rest, tx);
        }
    }
    drained
}

fn ensure_waker(s: &mut App) {
    let (needs_poll, needs_stale) = control_ref(s).map_or((false, false), |ctl| {
        (ctl.schedule_poll.is_none() || ctl.slot.is_none(), !ctl.stale_waker_set)
    });
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
        if let Some(ctl) = control_mut(s) {
            ctl.stale_waker_set = true;
        }
    }
    if !needs_poll {
        return;
    }
    let existing = control_ref(s).and_then(|ctl| ctl.schedule_poll.clone());
    let schedule = existing.unwrap_or_else(|| build_poll_waker(s, poll));
    if let Some(ctl) = control_mut(s) {
        let sl = ctl.slot.get_or_insert_with(|| slot(loader::load_rune_mcp_control_module));
        ctl.schedule_poll = Some(Arc::clone(&schedule));
        sl.set_waker(schedule);
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    let wake_key = control_ref(s).and_then(|ctl| {
        ctl.wake_armed.set(valid.is_some());
        match ctl.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&ctl.wake_gate, schedule, valid, now),
            None => ctl.wake_gate.disarm(),
        }
        ctl.slot.as_ref().map(|sl| sl.wake_key())
    });
    if let Some(key) = wake_key {
        match valid {
            Some(d) => tx.wake_at_key(key, d),
            None => tx.cancel_wake(key),
        }
    }
}

fn reset_on_close(s: &mut App, tx: &mut Tx) {
    let allow = control_ref(s).is_some_and(|ctl| ctl.closed || ctl.pending.is_empty());
    if !allow {
        return;
    }
    if let Some(ctl) = control_mut(s) {
        ctl.reset_pending = false;
        ctl.clear_waker();
        if let Some(sl) = ctl.slot.as_mut()
            && (sl.is_loading() || sl.is_waiting_retry())
        {
            let _reset = sl.reset(tx);
        }
        ctl.restore_idle();
    }
    sync_wake(s, tx, None, tx.clock());
    lazy::touch_split(s);
}

fn step_slot(ctl: &mut ControlSplit, now: f64, tx: &mut Tx) -> (bool, Outcome) {
    ctl.reset_pending = false;
    let sl = ctl.slot.get_or_insert_with(|| slot(loader::load_rune_mcp_control_module));
    if matches!(ctl.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(sl) == Some(true)
    {
        let transitioned = !matches!(ctl.phase, LoadPhase::Failed { stale: true });
        ctl.phase = LoadPhase::Failed { stale: true };
        ctl.clear_waker();
        return (transitioned, Outcome::Failed { stale: true });
    }
    let mut changed = false;
    if matches!(ctl.phase, LoadPhase::Idle | LoadPhase::Failed { stale: false }) {
        let retry = slot_failed_stale(sl) == Some(false);
        if retry {
            ctl.wake_gate.disarm();
        }
        ctl.phase = LoadPhase::Requested { retry };
        changed = true;
    }
    let started = match ctl.phase {
        LoadPhase::Requested { .. } if sl.is_idle() => {
            ctl.phase = LoadPhase::Requested { retry: false };
            sl.load(tx)
        }
        LoadPhase::Requested { retry: true } if slot_failed_stale(sl) == Some(false) => {
            ctl.phase = LoadPhase::Requested { retry: false };
            sl.retry(tx)
        }
        _ => false,
    };
    changed |= started;
    let should_poll = !started
        && (sl.value().is_some()
            || sl.is_failed()
            || (sl.is_loading() && !sl.is_waiting_retry())
            || (sl.is_waiting_retry() && is_due(sl.next_wake_at(), now)));
    if should_poll {
        changed |= sl.poll(tx);
    }
    if sl.next_wake_at().is_some() {
        ctl.wake_armed.set(true);
    }
    if let Some(module) = sl.value().copied() {
        ctl.phase = LoadPhase::Initialized;
        ctl.clear_waker();
        return (true, Outcome::Ready(module));
    }
    if let Some(stale) = slot_failed_stale(sl) {
        ctl.phase = LoadPhase::Failed { stale };
        if stale {
            ctl.clear_waker();
        } else {
            ctl.wake_gate.disarm();
        }
        return (true, Outcome::Failed { stale });
    }
    let due = (sl.is_loading() || sl.is_waiting_retry()).then(|| sl.next_wake_at()).flatten();
    (changed, Outcome::Pending(due))
}

pub(super) fn dispatch(
    s: &mut App,
    session_id: &str,
    call: McpCall,
    tx: &mut Tx,
    hooks: DispatchHooks,
) -> Option<McpCall> {
    if is_closed(s) {
        call.respond(McpResult::error(CLOSED_ERROR));
        return None;
    }
    if !DRAINING.get()
        && !has_queued_calls(s)
        && let Some(call_fn) = ready_call(s)
    {
        return call_fn(s, call, tx);
    }
    if control_ref(s).is_some_and(ControlSplit::is_stale) {
        call.respond(McpResult::error(LOAD_STALE_ERROR));
        return None;
    }
    if control_ref(s).is_some_and(|ctl| ctl.pending.len() >= MAX_PENDING_CALLS) {
        call.respond(McpResult::error(QUEUE_FULL_ERROR));
        return None;
    }
    let origin_token = s.server_jobs_token();
    let origin_endpoint = (hooks.endpoint)(s);
    lazy::control_init(s).pending.push_back(PendingCall {
        session_id: session_id.to_owned(),
        call,
        origin_token,
        origin_endpoint,
        hooks,
    });
    lazy::touch_split(s);
    if !DRAINING.get() {
        let _polled = poll(s, tx);
    }
    None
}

pub(super) fn setup(s: &mut App) {
    if let Some(ctl) = control_mut(s) {
        ctl.closed = false;
    }
}

pub(super) fn close(s: &mut App) {
    if control_ref(s).is_none() {
        return;
    }
    let drained = drain_error(s, CLOSED_ERROR);
    let (changed, needs_cancel) = control_mut(s).map_or((false, false), |ctl| {
        let prev = ctl.phase;
        let was_closed = ctl.closed;
        let was_reset_pending = ctl.reset_pending;
        let active = ctl.is_active();
        let has_wake = ctl.wake_armed.get()
            || ctl.slot.as_ref().is_some_and(|sl| sl.next_wake_at().is_some());
        let needs_reset = active || has_wake;
        ctl.closed = true;
        ctl.reset_pending = needs_reset;
        ctl.clear_waker();
        ctl.restore_idle();
        (ctl.phase != prev || !was_closed || drained, needs_reset && !was_reset_pending)
    });
    if changed {
        lazy::touch_split(s);
    }
    if needs_cancel {
        let _paused = Paused::new();
        s.later(Box::new(reset_on_close));
    }
}

pub(super) fn on_rest(s: &App, tx: &mut Tx) {
    let Some(ctl) = control_ref(s) else { return };
    if (ctl.closed || ctl.pending.is_empty()) && ctl.wake_armed.get() {
        sync_wake(s, tx, None, tx.clock());
    }
}

#[inline]
pub(super) fn has_pending(s: &App) -> bool {
    control_ref(s).is_some_and(|ctl| {
        !ctl.pending.is_empty() || ctl.phase.is_requested() || ctl.is_active() || ctl.reset_pending
    })
}

#[inline]
pub(super) fn next_wake_due(s: &App) -> Option<f64> {
    let ctl = control_ref(s)?;
    if ctl.closed || ctl.pending.is_empty() {
        return None;
    }
    let sl = ctl.slot.as_ref()?;
    (ctl.phase.is_requested() && sl.is_waiting_retry() && ctl.wake_armed.get())
        .then(|| sl.next_wake_at().filter(|d| d.is_finite()))
        .flatten()
}

#[inline]
pub(super) fn is_settled(s: &App, now: f64) -> bool {
    let Some(ctl) = control_ref(s) else { return true };
    if ctl.closed {
        return ctl.pending.is_empty() && !ctl.needs_cleanup();
    }
    if !ctl.pending.is_empty() {
        return ctl.phase.is_requested()
            && ctl.slot.as_ref().is_some_and(|sl| {
                sl.is_waiting_retry() && !is_due(sl.next_wake_at(), now)
            });
    }
    !ctl.needs_cleanup()
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if DRAINING.get() || control_ref(s).is_none() {
        return false;
    }
    if is_closed(s) {
        let had_pending = drain_error(s, CLOSED_ERROR);
        if control_ref(s).is_some_and(ControlSplit::needs_cleanup) {
            reset_on_close(s, tx);
        }
        return had_pending;
    }
    if let Some(call_fn) = ready_call(s) {
        let _loaded = LOADED_CONTROL.set(ControlModule { call: call_fn });
        let (changed, had_wake) = control_mut(s).map_or((false, false), |ctl| {
            let was_init = ctl.phase == LoadPhase::Initialized;
            let had_waker = ctl.schedule_poll.is_some();
            let had_wake = ctl.wake_armed.get();
            let was_active = ctl.is_active();
            ctl.phase = LoadPhase::Initialized;
            ctl.reset_pending = false;
            ctl.clear_waker();
            if let Some(sl) = ctl.slot.as_mut()
                && (sl.is_loading() || sl.is_waiting_retry())
            {
                let _reset = sl.reset(tx);
            }
            (!was_init || had_waker || had_wake || was_active, had_wake || was_active)
        });
        if had_wake {
            sync_wake(s, tx, None, tx.clock());
        }
        if changed {
            lazy::touch_split(s);
        }
        if !has_queued_calls(s) {
            return changed;
        }
        return drain_ready_guarded(s, call_fn, tx) || changed;
    }
    if !has_queued_calls(s) {
        if control_ref(s).is_some_and(ControlSplit::needs_cleanup) {
            reset_on_close(s, tx);
        }
        return false;
    }
    let now = tx.clock();
    ensure_waker(s);
    let (changed, outcome) = {
        let Some(ctl) = control_mut(s) else { return false };
        step_slot(ctl, now, tx)
    };
    match outcome {
        Outcome::Pending(due) => {
            if changed {
                lazy::touch_split(s);
            }
            sync_wake(s, tx, due, tx.clock());
            changed
        }
        Outcome::Failed { stale } => {
            if changed {
                lazy::touch_split(s);
            }
            sync_wake(s, tx, None, tx.clock());
            let msg = if stale { LOAD_STALE_ERROR } else { LOAD_FAILED_ERROR };
            drain_error(s, msg) || changed
        }
        Outcome::Ready(module) => {
            sync_wake(s, tx, None, tx.clock());
            let _loaded = LOADED_CONTROL.set(module);
            lazy::touch_split(s);
            let _drained = drain_ready_guarded(s, module.call, tx);
            true
        }
    }
}
