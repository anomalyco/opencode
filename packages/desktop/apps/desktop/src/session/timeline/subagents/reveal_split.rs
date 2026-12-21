//! Lazy Wasm split loader (`#[rune::split("line_reveal")]`) for `session_view::line_reveal`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds run `watch`/`drip`/`snap`/`bytes` eagerly with zero hook indirection.
//! `SubagentsFeature::register` wires [`setup_waker`] before Frame 0 (`0` new `App` fields, no
//! per-frame poll system; `apps/web` never calls `scheduler.run_close`). `SplitSlot` uses
//! `max_retries(0)` (keeping its 15 s deadline) so [`Phase`] owns the entire `60s -> 300s` policy
//! (`1` initial + `8` automatic retries = `9` attempts, plus a `300 s` cooldown before the next
//! streaming demand starts a fresh cycle). Only `Ready` or `SplitError::Stale` permanently settles.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::{any::Any, cell::RefCell, sync::Arc, time::Duration};
use opencode_kernel::Slot;
use opencode_kit::model::{Message, NoticeKind};
use rune::{Tracked, Tx, WakeKey, Waker, split::{DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot_with}};
use session_view::TimelineHost;
use session_view::line_reveal::split_bridge::{
    has_request, is_ready, is_settled, mark_failed_stale, register_host, release_request, request_load, take_request,
};
use crate::{App, send_failed::State};
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app};

/// Unique even ASCII `WakeKey` (`b"ln_revl0"`, LSB `0`, disjoint from all other split wake keys).
const LINE_REVEAL_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_5f72_6576_6c30);
const MAX_RETRY_ATTEMPTS: u8 = 8; const RETRY_BASE_SECS: f64 = 60.0; const RETRY_MAX_SECS: f64 = 300.0; const UNSYNCED_TAIL_SCAN: usize = 32;

/// Per-window split slot (`0` new `App` fields; allocated lazily on first live streaming demand).
static LINE_REVEAL_SPLIT: Slot<LineRevealSplit> = Slot::new_untracked_mut();
thread_local! { static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) }; }
#[derive(Clone, Copy)]
pub(super) struct LineRevealModule { install_hooks: fn() }
mod loader {
    use session_view::line_reveal::split_bridge::install_hooks;
    use super::LineRevealModule;
    use crate::App;
    fn build_module() -> LineRevealModule { LineRevealModule { install_hooks: install_hooks::<App> } }
    #[rune::split("line_reveal")]
    pub(super) async fn load_line_reveal_module() -> LineRevealModule { build_module() }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Launch { Initial, Retry, Running }
/// Explicit single-enum load and retry state machine (`AGENTS.md`; zero parallel retry flags).
#[derive(Clone, Copy, Default)]
enum Phase {
    #[default] Idle, InFlight { attempt: u8, launch: Launch }, Scheduled { after: f64, attempt: u8 },
    Paused { attempt: u8 }, Exhausted { cooldown_until: Option<f64> }, Initialized, Terminal,
}
enum PhaseEvent {
    StartInitial, StartRetry, Launched, Failed { stale: bool, now: f64 },
    DemandDropped, CooldownElapsed, Succeeded,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum DemandAction { None, Release, Initial, Retry }
#[derive(Clone, Copy)]
enum Outcome { Pending, Failed { stale: bool }, Ready(LineRevealModule) }
fn finite_after(now: f64, delay: f64) -> Option<f64> { now.is_finite().then_some(now + delay).filter(|d| d.is_finite()) }
fn now_due(after: f64, now: f64) -> bool { !after.is_finite() || (now.is_finite() && now >= after) }
fn slot_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| now_due(d, now)) }

fn schedule_retry(attempt: u8, now: f64) -> Phase {
    if attempt >= MAX_RETRY_ATTEMPTS { return Phase::Exhausted { cooldown_until: finite_after(now, RETRY_MAX_SECS) }; }
    let delay = (RETRY_BASE_SECS * f64::from(1u32 << u32::from(attempt.min(3)))).min(RETRY_MAX_SECS);
    finite_after(now, delay).map_or(Phase::Exhausted { cooldown_until: None }, |after| Phase::Scheduled { after, attempt: attempt.saturating_add(1) })
}
impl Phase {
    fn step(&mut self, event: PhaseEvent) {
        *self = match (*self, event) {
            (state @ (Self::Initialized | Self::Terminal), _) => state,
            (_, PhaseEvent::Succeeded) => Self::Initialized,
            (_, PhaseEvent::Failed { stale: true, .. }) => Self::Terminal,
            (Self::Idle, PhaseEvent::StartInitial) => Self::InFlight { attempt: 0, launch: Launch::Initial },
            (Self::Scheduled { attempt, .. } | Self::Paused { attempt }, PhaseEvent::StartRetry) => Self::InFlight { attempt, launch: Launch::Retry },
            (Self::InFlight { attempt, .. }, PhaseEvent::Launched) => Self::InFlight { attempt, launch: Launch::Running },
            (Self::Idle, PhaseEvent::Failed { stale: false, now }) => schedule_retry(0, now),
            (Self::InFlight { attempt, .. }, PhaseEvent::Failed { stale: false, now }) => schedule_retry(attempt, now),
            (Self::Scheduled { attempt, .. }, PhaseEvent::DemandDropped) => Self::Paused { attempt },
            (Self::Exhausted { .. }, PhaseEvent::CooldownElapsed) => Self::Paused { attempt: 0 },
            (state, _) => state,
        };
    }
    fn is_settled(self) -> bool { matches!(self, Self::Initialized | Self::Terminal) }
}
struct LineRevealSplit {
    slot: SplitSlot<LineRevealModule>, phase: Phase, schedule_poll: Option<Waker>,
    stale_waker_set: bool, wake_gate: Arc<WakeGate>,
}
impl Default for LineRevealSplit {
    fn default() -> Self {
        Self {
            slot: slot_with(DEFAULT_SPLIT_SLOT_OPTIONS.with_max_retries(0), loader::load_line_reveal_module).with_wake_key(LINE_REVEAL_SPLIT_WAKE_KEY),
            phase: Phase::Idle, schedule_poll: None, stale_waker_set: false, wake_gate: Arc::default(),
        }
    }
}
fn slot_ref(s: &App) -> Option<&LineRevealSplit> { s.kernel.slots.try_untracked(&LINE_REVEAL_SPLIT) }
fn slot_mut(s: &mut App) -> Option<&mut LineRevealSplit> { s.kernel.slots.try_get_mut_untracked(&LINE_REVEAL_SPLIT) }
fn slot_init(s: &mut App) -> &mut LineRevealSplit { s.kernel.slots.get_or_default_mut_untracked(&LINE_REVEAL_SPLIT) }
fn is_stale(st: &LineRevealSplit) -> bool { matches!(st.phase, Phase::Terminal) || slot_failed_stale(&st.slot) == Some(true) }
fn wake_from_session_view() { if let Some(wake) = HOST_WAKE.with(|c| c.borrow().clone()) { wake(); } }
fn new_poll_waker(s: &App) -> Waker { let built = build_poll_waker(s, poll); HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&built))); built }
fn attach_waker(st: &mut LineRevealSplit, schedule: Waker) { st.wake_gate.disarm(); st.schedule_poll = Some(Arc::clone(&schedule)); st.slot.set_waker(schedule); }

/// Expected-`O(1)` untracked streaming-demand check (`stops`, `running`, `queue.starts`, plus a
/// bounded `<= 32` reverse tail scan while `active_sync` is unsynced). Avoids `pending` scans,
/// ancestry walks, and retained append-proof checks; catches restored open-assistant snapshots.
fn is_session_live_fast(s: &App, sid: &str) -> bool {
    let stops = Tracked::untracked(&s.stops);
    if !stops.is_empty() && stops.has(sid) { return false; }
    let (running, starts) = (Tracked::untracked(&s.running), Tracked::untracked(&s.queue.starts));
    if (!running.is_empty() && running.contains(sid)) || (!starts.is_empty() && starts.has(sid)) { return true; }
    if stops.active_sync.synced() { return false; }
    let transcripts = Tracked::untracked(&s.transcripts);
    let Some(t) = (!transcripts.is_empty()).then(|| transcripts.get(sid)).flatten() else { return false };
    let unsent = Tracked::untracked(&s.unsent);
    for m in t.messages.iter().rev().take(UNSYNCED_TAIL_SCAN) {
        match m {
            Message::Notice(n) if !matches!(n.kind, NoticeKind::Idle(_)) => continue,
            Message::User { id, .. } if matches!(unsent.state(id), Some(State::Waiting | State::Unconfirmed | State::Failed)) => continue,
            Message::Assistant(a) => return a.completed.is_none() && !a.has_error(),
            _ => return false,
        }
    }
    false
}
fn host_is_live(h: &dyn Any, sid: &str) -> bool { h.downcast_ref::<App>().is_some_and(|s| is_session_live_fast(s, sid)) }
fn has_live_active(s: &App) -> bool {
    TimelineHost::is_timeline_visible(s) && TimelineHost::active_session_id(s).is_some_and(|sid| !TimelineHost::ends(s).is_far_untracked(sid) && is_session_live_fast(s, sid))
}
fn has_live_watched(s: &App, tx: &Tx) -> bool { tx.window_visible() && has_live_active(s) }
fn next_wake(st: &LineRevealSplit) -> Option<f64> {
    if (st.slot.is_loading() && !st.slot.is_waiting_retry()) || (matches!(st.phase, Phase::InFlight { .. }) && st.slot.is_waiting_retry()) { return st.slot.next_wake_at(); }
    match st.phase {
        Phase::Scheduled { after, .. } | Phase::Exhausted { cooldown_until: Some(after) } => Some(after),
        Phase::Idle | Phase::InFlight { .. } | Phase::Paused { .. } | Phase::Exhausted { cooldown_until: None } | Phase::Initialized | Phase::Terminal => None,
    }
}
fn settle(s: &mut App, tx: &mut Tx, ready: bool) {
    HOST_WAKE.with(|c| *c.borrow_mut() = None);
    if let Some(st) = slot_mut(s) {
        st.wake_gate.disarm(); st.schedule_poll = None; st.slot.clear_waker();
        st.phase = if ready { Phase::Initialized } else { Phase::Terminal };
    }
    tx.cancel_wake(LINE_REVEAL_SPLIT_WAKE_KEY);
}
fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = slot_ref(s) { match st.schedule_poll.as_ref() { Some(sched) => arm_deadline(&st.wake_gate, sched, valid, now), None => st.wake_gate.disarm() } }
    match valid { Some(d) => tx.wake_at_key(LINE_REVEAL_SPLIT_WAKE_KEY, d), None => tx.cancel_wake(LINE_REVEAL_SPLIT_WAKE_KEY) }
}
fn ensure_waker(s: &mut App) {
    register_host(wake_from_session_view, host_is_live);
    let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
    if needs_stale && let Some(w) = Tracked::untracked(&s.waker).clone() { rune::split::set_stale_build_waker(w); slot_init(s).stale_waker_set = true; }
    if !needs_poll { return; }
    let existing = HOST_WAKE.with(|c| c.borrow().clone());
    let schedule = existing.unwrap_or_else(|| new_poll_waker(s));
    attach_waker(slot_init(s), schedule);
}
/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    if is_settled() || slot_ref(s).is_some_and(|st| st.phase.is_settled()) { return; }
    rune::split::set_stale_build_waker(waker);
    let schedule = new_poll_waker(s);
    register_host(wake_from_session_view, host_is_live);
    let pending = slot_mut(s).is_some_and(|st| {
        st.stale_waker_set = true; attach_waker(st, Arc::clone(&schedule));
        is_stale(st) || matches!(st.phase, Phase::InFlight { .. } | Phase::Scheduled { .. } | Phase::Exhausted { cooldown_until: Some(_) })
            || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()
            || (slot_failed_stale(&st.slot) == Some(false) && matches!(st.phase, Phase::Idle))
    });
    if pending || has_request() { schedule(); } else if slot_ref(s).is_none() && has_live_active(s) { request_load(); }
}

fn classify_slot(st: &mut LineRevealSplit, load_req: bool, demand: bool, now: f64) -> DemandAction {
    match st.phase {
        Phase::Idle if load_req => if demand { DemandAction::Initial } else { DemandAction::Release },
        Phase::Exhausted { cooldown_until: Some(after) } if now_due(after, now) => { st.phase.step(PhaseEvent::CooldownElapsed); st.wake_gate.disarm(); if load_req && demand { DemandAction::Retry } else { DemandAction::Release } }
        Phase::Paused { .. } if load_req => if demand { DemandAction::Retry } else { DemandAction::Release },
        Phase::Scheduled { after, .. } if !demand && now_due(after, now) => { st.phase.step(PhaseEvent::DemandDropped); st.wake_gate.disarm(); DemandAction::Release }
        _ => DemandAction::None,
    }
}
fn needs_poll_step(st: &LineRevealSplit, action: DemandAction, demand: bool, now: f64) -> bool {
    let (waiting, failed_stale) = (st.slot.is_waiting_retry(), slot_failed_stale(&st.slot));
    if (!waiting && st.slot.is_loading()) || (waiting && slot_due(st.slot.next_wake_at(), now)) || st.slot.value().is_some() || failed_stale == Some(true) { return true; }
    match st.phase {
        Phase::Idle => action == DemandAction::Initial || failed_stale.is_some(),
        Phase::InFlight { launch, .. } => failed_stale.is_some() || (!waiting && launch != Launch::Running && st.slot.is_idle()),
        Phase::Scheduled { after, .. } => !waiting && demand && now_due(after, now),
        Phase::Paused { .. } => !waiting && action == DemandAction::Retry,
        Phase::Exhausted { .. } | Phase::Initialized | Phase::Terminal => false,
    }
}
fn step_slot(st: &mut LineRevealSplit, action: DemandAction, demand: bool, now: f64, tx: &mut Tx) -> Outcome {
    if is_stale(st) { st.phase.step(PhaseEvent::Failed { stale: true, now }); st.wake_gate.disarm(); return Outcome::Failed { stale: true }; }
    match st.phase {
        Phase::Idle if action == DemandAction::Initial => st.phase.step(PhaseEvent::StartInitial),
        Phase::Scheduled { after, .. } if demand && now_due(after, now) => { st.phase.step(PhaseEvent::StartRetry); st.wake_gate.disarm(); }
        Phase::Paused { .. } if action == DemandAction::Retry => { st.phase.step(PhaseEvent::StartRetry); st.wake_gate.disarm(); }
        _ => {}
    }
    let waiting = st.slot.is_waiting_retry();
    let drove = match (st.phase, waiting) {
        (Phase::InFlight { launch: Launch::Initial, .. }, false) if st.slot.is_idle() => { st.phase.step(PhaseEvent::Launched); st.slot.load(tx) }
        (Phase::InFlight { launch: Launch::Retry, .. }, false) if slot_failed_stale(&st.slot) == Some(false) => { st.phase.step(PhaseEvent::Launched); st.slot.retry(tx) }
        _ => false,
    };
    let wait_now = st.slot.is_waiting_retry();
    if !drove && ((!wait_now && st.slot.is_loading()) || (wait_now && slot_due(st.slot.next_wake_at(), tx.clock())) || st.slot.value().is_some()) { let _polled = st.slot.poll(tx); }
    if let Some(module) = st.slot.value().copied() { st.phase.step(PhaseEvent::Succeeded); st.wake_gate.disarm(); return Outcome::Ready(module); }
    slot_failed_stale(&st.slot).map_or(Outcome::Pending, |stale| { st.phase.step(PhaseEvent::Failed { stale, now: tx.clock() }); st.wake_gate.disarm(); Outcome::Failed { stale } })
}
fn on_ready(s: &mut App, module: LineRevealModule, tx: &mut Tx) {
    (module.install_hooks)(); settle(s, tx, true);
    if !has_live_watched(s, tx) { return; }
    let outcome = session_view::line_reveal::poll_outcome(s, tx.clock(), tx);
    if outcome.tail_stepped && let Some(sid) = TimelineHost::active_session_id(s).map(str::to_owned) {
        s.tail_moves(&sid); if TimelineHost::smooth_timeline(s) && !matches!(s.kernel.slots.untracked(&crate::events::TAIL_CHANGE), crate::events::TailChange::Page) { tx.animated(); }
    }
    Tracked::touch(&s.timeline_fx.line_hold); crate::tick::record_line_reveal_poll_stamp(s, tx);
    tx.invalidate_memos_by_prefix(""); tx.wake_after(Duration::ZERO); wake_app(s);
}
fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if is_settled() || slot_ref(s).is_some_and(|st| st.phase.is_settled()) { settle(s, tx, is_ready()); return false; }
    if slot_ref(s).is_some_and(is_stale) { mark_failed_stale(); settle(s, tx, false); return false; }
    let (load_req, now, demand) = (take_request(), tx.clock(), has_live_watched(s, tx));
    let action = match slot_mut(s) {
        None if load_req => if demand { DemandAction::Initial } else { DemandAction::Release },
        None => DemandAction::None,
        Some(st) => classify_slot(st, load_req, demand, now),
    };
    if action == DemandAction::Release { release_request(); }
    match slot_ref(s) {
        None if action != DemandAction::Initial => return false,
        Some(st) if !needs_poll_step(st, action, demand, now) => { sync_wake(s, tx, next_wake(st), now); return false; }
        _ => {}
    }
    ensure_waker(s);
    match step_slot(slot_init(s), action, demand, now, tx) {
        Outcome::Pending | Outcome::Failed { stale: false } => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        Outcome::Failed { stale: true } => { mark_failed_stale(); settle(s, tx, false); false }
        Outcome::Ready(module) => { on_ready(s, module, tx); true }
    }
}
