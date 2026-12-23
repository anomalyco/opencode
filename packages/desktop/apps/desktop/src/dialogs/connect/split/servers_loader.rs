//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("connect_servers")]`) for
//! server management modals (`dialog`, `remove`) and the full-window `connect_screen`, decoupled
//! from `#[rune::split("connect")]` (provider OAuth/API-key and MCP dialogs).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit `-Dev` web builds call `workspace/servers/{dialog,remove,connect_screen}` entrypoints
//! directly with zero vtable indirection. Per-window state lives inside [`CONNECT_SPLIT`] (`0` new
//! `App` fields, `0` extra `StateSlots` registrations), attaches its waker via
//! `ConnectSplit::set_waker`, and polls alongside `connect` and `connect_qr` in `super::poll`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::{Arc, OnceLock};

use rune::split::{SplitSlot, slot};
use rune::{Tx, WakeKey, Waker};

use super::CONNECT_SPLIT;
use super::servers::{self, ServerSplitVtable};
use super::super::pending::LoadPhase;
use crate::App;
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale};

/// Unique even ASCII `WakeKey` (`b"cn_srv_0"`, LSB `0`) for `connect_servers` retry/timeout wakes.
const CONNECT_SERVERS_WAKE_KEY: WakeKey = WakeKey::new(0x636e_5f73_7276_5f30);

/// Process-wide loaded vtable for detached camera-scanner teardown and cross-window reuse.
static LOADED_SERVERS: OnceLock<ServerSplitVtable> = OnceLock::new();

mod loader {
    use super::super::servers::{ServerSplitVtable, build_vtable};

    #[rune::split("connect_servers")]
    pub(super) async fn load_connect_servers_module() -> ServerSplitVtable {
        build_vtable()
    }
}

/// Per-window loader slot, phase, and deadline wake gate stored inside [`CONNECT_SPLIT`].
pub(super) struct ServersSplit {
    slot: SplitSlot<ServerSplitVtable>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
}

impl Default for ServersSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_connect_servers_module).with_wake_key(CONNECT_SERVERS_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for ServersSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl ServersSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        if self.schedule_poll.is_none() && !self.is_settled_terminal() {
            self.slot.set_waker(waker);
        }
    }

    #[inline]
    pub(super) fn slot(&self) -> &SplitSlot<ServerSplitVtable> {
        &self.slot
    }

    #[inline]
    pub(super) fn ready_module(&self) -> Option<ServerSplitVtable> {
        self.slot.value().copied()
    }

    #[inline]
    pub(super) fn is_active(&self) -> bool {
        self.slot.is_loading() || self.slot.is_waiting_retry()
    }

    #[inline]
    fn is_stale(&self) -> bool {
        matches!(self.phase, LoadPhase::Failed { stale: true })
            || slot_failed_stale(&self.slot) == Some(true)
    }

    #[inline]
    fn is_settled_terminal(&self) -> bool {
        self.phase == LoadPhase::Ready || self.slot.value().is_some() || self.is_stale()
    }

    fn clear_waker(&mut self) {
        self.wake_gate.disarm();
        self.schedule_poll = None;
        self.slot.clear_waker();
    }

    /// Resets an unsettled `Requested` phase back to `Idle` and disarms `wake_gate` once no server
    /// surface remains pending or directly open (preserving `Ready` and terminal stale failures).
    pub(super) fn maybe_reset_requested(&mut self, has_pending: bool, direct_open: bool) -> bool {
        if has_pending || direct_open || self.is_settled_terminal() {
            return false;
        }
        self.wake_gate.disarm();
        if self.phase == LoadPhase::Requested {
            self.phase = LoadPhase::Idle;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy)]
enum PollOutcome {
    Pending(Option<f64>),
    Ready(ServerSplitVtable),
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<ServerSplitVtable> {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT)?.servers_split.ready_module()
}

#[inline]
pub(super) fn loaded_module() -> Option<ServerSplitVtable> {
    LOADED_SERVERS.get().copied()
}

#[inline]
pub(super) fn ready_or_loaded(s: &App) -> Option<ServerSplitVtable> {
    ready_module(s).or_else(loaded_module)
}

pub(super) fn needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
        let srv = &st.servers_split;
        srv.is_active()
            || srv.phase == LoadPhase::Requested
            || (srv.slot.value().is_some() && srv.phase != LoadPhase::Ready)
            || st.servers.needs_poll()
    })
}

/// Schedules a `poll` pass after cancelling the last pending surface without `&mut Tx`, so an
/// active in-flight fetch or retry backoff is reset promptly with a real transaction.
pub(super) fn schedule_poll(s: &App) {
    let schedule = s
        .kernel
        .slots
        .try_untracked(&CONNECT_SPLIT)
        .and_then(|st| st.servers_split.schedule_poll.clone());
    match schedule {
        Some(wake) => wake(),
        None => super::wake_app(s),
    }
}

fn ensure_waker(s: &mut App) {
    let needs_waker = s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_none_or(|st| {
        st.servers_split.schedule_poll.is_none() && !st.servers_split.is_settled_terminal()
    });
    if !needs_waker {
        return;
    }
    let schedule = build_poll_waker(s, poll);
    let srv = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).servers_split;
    if srv.schedule_poll.is_none() && !srv.is_settled_terminal() {
        srv.schedule_poll = Some(Arc::clone(&schedule));
        srv.slot.set_waker(schedule);
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = s.kernel.slots.try_untracked(&CONNECT_SPLIT) {
        match st.servers_split.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.servers_split.wake_gate, schedule, valid, tx.clock()),
            None => st.servers_split.wake_gate.disarm(),
        }
    }
    match valid {
        Some(d) => tx.wake_at_key(CONNECT_SERVERS_WAKE_KEY, d),
        None => tx.cancel_wake(CONNECT_SERVERS_WAKE_KEY),
    }
}

fn settle(srv: &mut ServersSplit) -> PollOutcome {
    if let Some(module) = srv.ready_module() {
        srv.phase = LoadPhase::Ready;
        srv.clear_waker();
        return PollOutcome::Ready(module);
    }
    if let Some(stale) = slot_failed_stale(&srv.slot) {
        srv.phase = LoadPhase::Failed { stale };
        if stale {
            srv.clear_waker();
        } else {
            srv.wake_gate.disarm();
        }
        return PollOutcome::Pending(None);
    }
    PollOutcome::Pending(srv.is_active().then(|| srv.slot.next_wake_at()).flatten())
}

pub(super) fn request_load(s: &mut App, tx: &mut Tx) {
    start_load(s, tx, false);
}

pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
    start_load(s, tx, true);
}

fn start_load(s: &mut App, tx: &mut Tx, explicit_retry: bool) {
    ensure_waker(s);
    let (changed, outcome) = {
        let srv = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).servers_split;
        let prev_phase = srv.phase;
        let started = if srv.is_settled_terminal() {
            false
        } else {
            srv.phase = LoadPhase::Requested;
            if srv.slot.is_idle() {
                srv.slot.load(tx)
            } else if explicit_retry || srv.slot.is_failed() {
                srv.slot.retry(tx)
            } else {
                false
            }
        };
        let outcome = settle(srv);
        (started || srv.phase != prev_phase, outcome)
    };
    let due = match outcome {
        PollOutcome::Pending(due) => due,
        PollOutcome::Ready(_) => None,
    };
    sync_wake(s, tx, due);
    if changed {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    match outcome {
        PollOutcome::Ready(module) => {
            let _installed = LOADED_SERVERS.set(module);
            let _polled = poll(s, tx);
        }
        PollOutcome::Pending(_) if changed => super::wake_app(s),
        PollOutcome::Pending(_) => {}
    }
}

/// Polls the `connect_servers` split slot, prunes invalidated server modal intents, resets
/// cancelled in-flight loads, updates deadline wakes, and drains pending surfaces once ready.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = servers::any_direct_open_untracked(s);
    let need_direct_load = direct_open
        && s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_none_or(|st| {
            st.servers_split.ready_module().is_none()
                && !matches!(st.servers_split.phase, LoadPhase::Failed { .. })
        });
    if !need_direct_load && !needs_poll(s) {
        return false;
    }
    let pruned = servers::prune_invalid(s, direct_open);
    let has_pending = servers::has_pending_work(s);
    if has_pending || direct_open {
        ensure_waker(s);
    }
    let (touched, outcome) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return pruned;
        };
        let srv = &mut st.servers_split;
        let prev_phase = srv.phase;
        let mut changed = false;
        if has_pending || direct_open {
            let started = if srv.phase == LoadPhase::Requested {
                if srv.slot.is_idle() {
                    srv.slot.load(tx)
                } else if srv.slot.is_failed() && !srv.is_stale() {
                    srv.slot.retry(tx)
                } else {
                    false
                }
            } else if direct_open && srv.slot.is_idle() {
                srv.phase = LoadPhase::Requested;
                srv.slot.load(tx)
            } else {
                false
            };
            changed |= started;
            if !started {
                changed |= srv.slot.poll(tx);
            }
            let outcome = settle(srv);
            (changed || srv.phase != prev_phase, outcome)
        } else {
            if srv.phase == LoadPhase::Requested {
                srv.phase = LoadPhase::Idle;
            }
            if srv.is_active() {
                srv.wake_gate.disarm();
                changed |= srv.slot.reset(tx);
            }
            let outcome = match srv.ready_module() {
                Some(module) => {
                    srv.phase = LoadPhase::Ready;
                    srv.clear_waker();
                    PollOutcome::Ready(module)
                }
                None => PollOutcome::Pending(None),
            };
            (changed || srv.phase != prev_phase, outcome)
        }
    };
    if touched {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    match outcome {
        PollOutcome::Pending(due) => {
            sync_wake(s, tx, due);
            touched || pruned
        }
        PollOutcome::Ready(module) => {
            sync_wake(s, tx, None);
            let installed = LOADED_SERVERS.set(module).is_ok();
            let drained = has_pending && servers::drain_ready(s, module, tx);
            touched || pruned || installed || drained
        }
    }
}
