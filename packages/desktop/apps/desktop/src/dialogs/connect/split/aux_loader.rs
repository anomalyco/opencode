//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("connect_aux")]`) for
//! auxiliary Connect (`Welcome`, `UsageLimit`) and MCP (`Mcp`, `McpSignIn`, `McpSignOut`) dialogs
//! and their background job/reply handlers, decoupled from `#[rune::split("connect")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit `-Dev` web builds embed [`ConnectAuxModule`] directly inside `ConnectDialogsModule` so
//! [`SplitSlot::load`] resolves synchronously in zero frames. Per-window state lives inside
//! [`CONNECT_SPLIT`] (`0` new `App` fields, `0` extra `StateSlots` registrations), attaches its
//! waker via `ConnectSplit::set_waker`, and polls alongside `connect`, `connect_servers`, and
//! `connect_qr` in `super::poll` without short-circuiting.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
use rune::{Tx, WakeKey, Waker};

use super::CONNECT_SPLIT;
use super::aux_core_ops::{
    ConnectAuxModule, any_aux_direct_open_untracked, has_direct_open_untracked, replace_pending_modal,
};
pub(crate) use super::super::pending::McpRowAction;
use super::super::pending::{
    ActionContext, LoadPhase, PendingConnectAction, PendingModal, SplitOverlay, drain_nonmodal,
    replay_aux_actions, settle_failed_nonmodal,
};
use crate::App;
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale};

/// Unique even ASCII `WakeKey` (`b"cnt_aux0"`, LSB `0`) for `connect_aux` retry/timeout wakes.
const CONNECT_AUX_WAKE_KEY: WakeKey = WakeKey::new(0x636e_745f_6175_7830);

/// Process-wide loaded vtable for background MCP job closures and cross-window reuse.
static LOADED_AUX: OnceLock<ConnectAuxModule> = OnceLock::new();

mod loader {
    use super::super::aux_core_ops::{ConnectAuxModule, build_module};

    #[rune::split("connect_aux")]
    pub(super) async fn load_connect_aux_module() -> ConnectAuxModule {
        build_module()
    }
}

/// Per-window loader slot, pending queue, phase, and deadline wake gate stored in [`CONNECT_SPLIT`].
pub(super) struct AuxSplit {
    slot: SplitSlot<ConnectAuxModule>,
    pending: VecDeque<PendingConnectAction>,
    pending_modal: PendingModal,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
}

impl Default for AuxSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_connect_aux_module).with_wake_key(CONNECT_AUX_WAKE_KEY),
            pending: VecDeque::new(),
            pending_modal: PendingModal::None,
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for AuxSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl AuxSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        if self.schedule_poll.is_none() && !self.is_settled_terminal() { self.slot.set_waker(waker); }
    }
    #[inline] pub(super) fn slot(&self) -> &SplitSlot<ConnectAuxModule> { &self.slot }
    #[inline] pub(super) fn ready_module(&self) -> Option<ConnectAuxModule> { self.slot.value().copied() }
    #[inline] pub(super) fn is_failed(&self) -> bool { self.slot.is_failed() }
    #[inline] pub(super) fn has_pending_modal(&self) -> bool { !self.pending_modal.is_none() }
    #[inline] pub(super) fn pending_modal_which(&self) -> Option<SplitOverlay> { self.pending_modal.which() }
    #[inline] pub(super) fn pending_modal_is_connect_family(&self) -> bool { self.pending_modal.is_connect_family() }
    #[inline] fn has_pending_work(&self) -> bool { !self.pending.is_empty() || !self.pending_modal.is_none() }
    #[inline] pub(super) fn is_active(&self) -> bool { self.slot.is_loading() || self.slot.is_waiting_retry() }

    #[inline]
    fn is_stale(&self) -> bool {
        matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true)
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

    /// Resets an unsettled `Requested` phase back to `Idle` and disarms `wake_gate` once no
    /// auxiliary overlay remains pending or directly open (preserving `Ready` and stale failures).
    fn maybe_reset_requested(&mut self, direct_open: bool) -> bool {
        if self.has_pending_work() || direct_open || self.is_settled_terminal() { return false; }
        self.wake_gate.disarm();
        if self.phase == LoadPhase::Requested { self.phase = LoadPhase::Idle; return true; }
        false
    }

    fn reset_if_idle_and_active(&mut self, direct_open: bool, tx: &mut Tx) -> bool {
        if self.has_pending_work() || direct_open || !self.is_active() { return false; }
        self.wake_gate.disarm();
        let changed = self.slot.reset(tx);
        if self.phase == LoadPhase::Requested { self.phase = LoadPhase::Idle; }
        changed
    }

    fn push_and_request(&mut self, action: Option<PendingConnectAction>) -> bool {
        let prev_phase = self.phase;
        let pushed = action.is_some();
        if let Some(act) = action { self.pending.push_back(act); }
        if !self.is_settled_terminal() { self.phase = LoadPhase::Requested; }
        pushed || self.phase != prev_phase
    }

    pub(super) fn replace_modal(&mut self, which: SplitOverlay, ctx: ActionContext, from_settings: bool) -> Option<SplitOverlay> {
        replace_pending_modal(&mut self.pending, &mut self.pending_modal, which, ctx, from_settings)
    }

    pub(super) fn clear_any_pending_modal(&mut self, direct_open: bool) -> Option<SplitOverlay> {
        let prev = std::mem::take(&mut self.pending_modal).which()?;
        self.pending.retain(|a| a.modal_overlay() != Some(prev));
        let _reset = self.maybe_reset_requested(direct_open);
        Some(prev)
    }
}

enum PollOutcome {
    Pending(Option<f64>),
    Ready { module: ConnectAuxModule, prev_modal: Option<SplitOverlay>, actions: Vec<PendingConnectAction> },
    Failed { stale: bool, nonmodal: Vec<PendingConnectAction> },
}

#[inline] pub(super) fn ready_module(s: &App) -> Option<ConnectAuxModule> { s.kernel.slots.try_untracked(&CONNECT_SPLIT)?.aux_split.ready_module() }
#[inline] pub(super) fn loaded_module() -> Option<ConnectAuxModule> { LOADED_AUX.get().copied() }
#[inline] pub(super) fn ready_or_loaded(s: &App) -> Option<ConnectAuxModule> { ready_module(s).or_else(loaded_module) }

pub(super) fn needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
        let aux = &st.aux_split;
        aux.is_active()
            || aux.phase == LoadPhase::Requested
            || (aux.slot.value().is_some() && aux.phase != LoadPhase::Ready)
            || aux.has_pending_work()
    })
}

/// Schedules a `poll` pass when state changed without `&mut Tx`, so a queued action or cancelled
/// in-flight fetch runs promptly with a real transaction.
pub(super) fn schedule_poll(s: &App) {
    let schedule = s.kernel.slots.try_untracked(&CONNECT_SPLIT).and_then(|st| st.aux_split.schedule_poll.clone());
    match schedule {
        Some(wake) => wake(),
        None => super::wake_app(s),
    }
}

fn ensure_waker(s: &mut App) {
    let needs_waker = s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_none_or(|st| {
        st.aux_split.schedule_poll.is_none() && !st.aux_split.is_settled_terminal()
    });
    if !needs_waker { return; }
    let schedule = build_poll_waker(s, poll);
    let aux = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).aux_split;
    if aux.schedule_poll.is_none() && !aux.is_settled_terminal() {
        aux.schedule_poll = Some(Arc::clone(&schedule));
        aux.slot.set_waker(schedule);
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = s.kernel.slots.try_untracked(&CONNECT_SPLIT) {
        match st.aux_split.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.aux_split.wake_gate, schedule, valid, tx.clock()),
            None => st.aux_split.wake_gate.disarm(),
        }
    }
    match valid {
        Some(d) => tx.wake_at_key(CONNECT_AUX_WAKE_KEY, d),
        None => tx.cancel_wake(CONNECT_AUX_WAKE_KEY),
    }
}

fn settle(aux: &mut AuxSplit) -> PollOutcome {
    if let Some(module) = aux.ready_module() {
        aux.phase = LoadPhase::Ready;
        aux.clear_waker();
        let prev_modal = std::mem::take(&mut aux.pending_modal).which();
        let actions = aux.pending.drain(..).collect();
        return PollOutcome::Ready { module, prev_modal, actions };
    }
    if let Some(stale) = slot_failed_stale(&aux.slot) {
        aux.phase = LoadPhase::Failed { stale };
        if stale { aux.clear_waker(); } else { aux.wake_gate.disarm(); }
        return PollOutcome::Failed { stale, nonmodal: drain_nonmodal(&mut aux.pending) };
    }
    PollOutcome::Pending(aux.is_active().then(|| aux.slot.next_wake_at()).flatten())
}

fn outcome_mutated(outcome: &PollOutcome) -> bool {
    match outcome {
        PollOutcome::Ready { prev_modal, actions, .. } => prev_modal.is_some() || !actions.is_empty(),
        PollOutcome::Failed { nonmodal, .. } => !nonmodal.is_empty(),
        PollOutcome::Pending(_) => false,
    }
}

fn finish_outcome(s: &mut App, tx: &mut Tx, outcome: PollOutcome) -> bool {
    match outcome {
        PollOutcome::Pending(due) => { sync_wake(s, tx, due); false }
        PollOutcome::Failed { stale, nonmodal } => {
            sync_wake(s, tx, None);
            let had_nonmodal = !nonmodal.is_empty();
            if had_nonmodal { settle_failed_nonmodal(s, nonmodal, stale, tx); }
            had_nonmodal
        }
        PollOutcome::Ready { module, prev_modal, actions } => {
            sync_wake(s, tx, None);
            let installed = LOADED_AUX.set(module).is_ok();
            let drained = !actions.is_empty();
            replay_aux_actions(s, module, actions, tx);
            if let Some(ov) = prev_modal && !has_direct_open_untracked(s, ov) {
                AppOverlays::on_overlay_closed(s, ov.overlay_id());
            }
            installed || drained
        }
    }
}

pub(super) fn start_or_enqueue(s: &mut App, action: Option<PendingConnectAction>, tx: Option<&mut Tx>) {
    ensure_waker(s);
    if let Some(tx) = tx {
        start_load(s, action, tx, false);
        return;
    }
    let (changed, ready) = {
        let aux = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).aux_split;
        (aux.push_and_request(action), aux.ready_module().is_some())
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    if ready { let _polled = poll(s, &mut Tx::default()); } else if changed { schedule_poll(s); }
}

/// Runs a Settings MCP row action immediately when `connect_aux` is ready for this window, or
/// opens its pending modal placeholder (for modal actions) and queues it while loading.
pub(crate) fn run_mcp_row_action(
    s: &mut App,
    server: &ServerKey,
    dir: &str,
    name: &str,
    action: McpRowAction,
    tx: &mut Tx,
) {
    if let Some(m) = ready_module(s) {
        (m.run_mcp_row_action)(s, server, dir, name, action, tx);
        return;
    }
    if let McpRowAction::Toggle { enabled } = action {
        let Some(toggle) = s.kernel.slots.get_mut(&crate::mcp::MCP).reserve_toggle(server.clone(), dir, name) else {
            return;
        };
        tx.instant();
        let ctx = ActionContext::capture(s, server.clone());
        start_or_enqueue(s, Some(PendingConnectAction::McpToggle { ctx, toggle, enabled }), Some(tx));
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    let modal = action.modal_overlay();
    if modal == Some(SplitOverlay::Mcp) {
        crate::mcp::before_mcp_dialog_open(s);
    }
    let ctx = ActionContext::capture(s, server.clone());
    if let Some(which) = modal {
        super::accounts_loader::begin_pending_modal(s, which, ctx.clone(), false, return_focus);
    }
    start_or_enqueue(
        s,
        Some(PendingConnectAction::McpRowAction {
            ctx,
            dir: dir.to_owned(),
            name: name.to_owned(),
            action,
        }),
        Some(tx),
    );
}

pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
    ensure_waker(s);
    start_load(s, None, tx, true);
}

fn start_load(s: &mut App, action: Option<PendingConnectAction>, tx: &mut Tx, explicit_retry: bool) {
    let (changed, outcome) = {
        let aux = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).aux_split;
        let queued = aux.push_and_request(action);
        let prev_phase = aux.phase;
        let started = if aux.is_settled_terminal() {
            false
        } else if aux.slot.is_idle() {
            aux.slot.load(tx)
        } else if explicit_retry || aux.slot.is_failed() {
            aux.slot.retry(tx)
        } else {
            false
        };
        let outcome = settle(aux);
        (queued || started || outcome_mutated(&outcome) || aux.phase != prev_phase, outcome)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    let progressed = finish_outcome(s, tx, outcome);
    if changed && !progressed && ready_module(s).is_none() { super::wake_app(s); }
}

pub(super) fn clear_pending_modal_only(s: &mut App, which: SplitOverlay) -> bool {
    let direct_open = any_aux_direct_open_untracked(s);
    let (cleared, changed) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return false };
        let aux = &mut st.aux_split;
        let before = aux.pending.len();
        aux.pending.retain(|a| a.modal_overlay() != Some(which));
        let cleared = aux.pending_modal.which() == Some(which);
        if cleared { aux.pending_modal = PendingModal::None; }
        let reset = aux.maybe_reset_requested(direct_open);
        (cleared, cleared || aux.pending.len() != before || reset)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    cleared
}

pub(super) fn reset_if_idle(s: &mut App, tx: &mut Tx) {
    let direct_open = any_aux_direct_open_untracked(s);
    let (changed, reset_slot) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        let aux = &mut st.aux_split;
        let reset_phase = aux.maybe_reset_requested(direct_open);
        let reset_slot = aux.reset_if_idle_and_active(direct_open, tx);
        (reset_phase || reset_slot, reset_slot)
    };
    if reset_slot { sync_wake(s, tx, None); }
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
}

pub(super) fn cancel_for_server(s: &mut App, server: &ServerKey, tx: &mut Tx) {
    let direct_open = any_aux_direct_open_untracked(s);
    let (closed_overlay, dropped_toggles, touched, reset_slot) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        let aux = &mut st.aux_split;
        let before = aux.pending.len();
        let mut dropped_toggles = Vec::new();
        let mut i = 0;
        while i < aux.pending.len() {
            if crate::servers::runtime::same_peer_key(aux.pending[i].server(), server) {
                if let Some(PendingConnectAction::McpToggle { ctx, toggle, .. }) = aux.pending.remove(i) {
                    dropped_toggles.push((ctx.server, toggle));
                }
            } else {
                i += 1;
            }
        }
        let closed_overlay = match &aux.pending_modal {
            PendingModal::Active { which, ctx, .. } if crate::servers::runtime::same_peer_key(&ctx.server, server) => {
                let ov = *which;
                aux.pending_modal = PendingModal::None;
                Some(ov)
            }
            _ => None,
        };
        let reset_phase = aux.maybe_reset_requested(direct_open);
        let reset_slot = aux.reset_if_idle_and_active(direct_open, tx);
        (closed_overlay, dropped_toggles, aux.pending.len() != before || closed_overlay.is_some() || reset_phase || reset_slot, reset_slot)
    };
    if reset_slot { sync_wake(s, tx, None); }
    if touched { s.kernel.slots.touch(&CONNECT_SPLIT); }
    if !dropped_toggles.is_empty() {
        let removed: Vec<_> = s.kernel.slots.try_get_mut(&crate::mcp::MCP).map_or_else(Vec::new, |mcp| {
            dropped_toggles
                .into_iter()
                .filter(|(_, toggle)| mcp.clear_toggle(toggle))
                .map(|(srv, toggle)| (srv, toggle.dir, toggle.attempt))
                .collect()
        });
        if !removed.is_empty() {
            s.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                for (srv, dir, attempt) in removed {
                    crate::servers::runtime::with_server(s, &srv, |s| {
                        s.start_mcp_settled(&dir, attempt, false, tx);
                    });
                }
            }) as crate::jobs::Apply);
        }
    }
    if let Some(ov) = closed_overlay { AppOverlays::on_overlay_closed(s, ov.overlay_id()); }
}

/// Polls the `connect_aux` split slot, cancels invalidated pending modals, resets cancelled
/// in-flight loads, updates deadline wakes, settles failed nonmodal MCP actions, and replays
/// queued actions once ready.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = any_aux_direct_open_untracked(s);
    let need_direct_load = direct_open
        && s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_none_or(|st| {
            st.aux_split.ready_module().is_none() && !matches!(st.aux_split.phase, LoadPhase::Failed { .. })
        });
    if !need_direct_load && !needs_poll(s) { return false; }
    let invalidated_modal = s.kernel.slots.try_untracked(&CONNECT_SPLIT).and_then(|st| match &st.aux_split.pending_modal {
        PendingModal::Active { which, ctx, from_settings } if !ctx.matches_dialog(s, *which, *from_settings) => Some(*which),
        _ => None,
    });
    let will_need_work = direct_open
        || s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
            (invalidated_modal.is_none() && st.aux_split.has_pending_modal())
                || st.aux_split.pending.iter().any(|a| invalidated_modal.is_none() || a.modal_overlay() != invalidated_modal)
        });
    if will_need_work { ensure_waker(s); }
    let (touched, outcome) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return false };
        let aux = &mut st.aux_split;
        let prev_phase = aux.phase;
        let mut changed = false;
        if let Some(which) = invalidated_modal {
            if aux.pending_modal.which() == Some(which) { aux.pending_modal = PendingModal::None; }
            aux.pending.retain(|a| a.modal_overlay() != Some(which));
            let _reset = aux.maybe_reset_requested(direct_open);
            changed = true;
        }
        let outcome = if aux.has_pending_work() || direct_open {
            let started = if aux.phase == LoadPhase::Requested {
                if aux.slot.is_idle() { aux.slot.load(tx) } else if aux.slot.is_failed() && !aux.is_stale() { aux.slot.retry(tx) } else { false }
            } else if direct_open && aux.slot.is_idle() {
                aux.phase = LoadPhase::Requested;
                aux.slot.load(tx)
            } else {
                false
            };
            changed |= started;
            if !started { changed |= aux.slot.poll(tx); }
            settle(aux)
        } else {
            if aux.phase == LoadPhase::Requested { aux.phase = LoadPhase::Idle; }
            if aux.is_active() { aux.wake_gate.disarm(); changed |= aux.slot.reset(tx); }
            match aux.ready_module() {
                Some(module) => {
                    aux.phase = LoadPhase::Ready;
                    aux.clear_waker();
                    PollOutcome::Ready { module, prev_modal: None, actions: Vec::new() }
                }
                None => PollOutcome::Pending(None),
            }
        };
        (changed || outcome_mutated(&outcome) || aux.phase != prev_phase, outcome)
    };
    if let Some(which) = invalidated_modal { AppOverlays::on_overlay_closed(s, which.overlay_id()); }
    if touched { s.kernel.slots.touch(&CONNECT_SPLIT); }
    finish_outcome(s, tx, outcome) || touched
}
