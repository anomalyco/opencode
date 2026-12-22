//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("connect_accounts")]`) for
//! the multi-account switcher/rename/delete step (`steps::accounts`, `dialog::accounts`),
//! `open_connect_accounts`, `activate_account`, and `SplitOverlay::Unpaid` (`unpaid`), decoupled
//! from `#[rune::split("connect")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop calls
//! those handlers directly with zero indirection; unsplit `-Dev` web builds install
//! `accounts_split::install_eager::<App>()` before Frame 0. Per-window state lives inside
//! [`CONNECT_SPLIT`] (`0` new `App` fields, `0` extra `StateSlots` registrations, `0` explicitly
//! declared `WakeKey`s — `SplitSlot::new_with` calls `mint_wake_key()`), attaches its waker via
//! `ConnectSplit::set_waker`, and polls alongside `connect`, `connect_aux`, `connect_servers`, and
//! `connect_qr` in `super::poll` without short-circuiting.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use opencode_feature_connect::accounts_split::{self, LoadState};
use opencode_feature_connect::dialog::Step;
use opencode_feature_connect::{Connect, ConnectHost, Modal, UNPAID_OVERLAY_ID};
use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, KeyEvent, Tx, Waker};
use session_view::palette::Pal;

use super::{CONNECT_SPLIT, ConnectSplit};
use super::aux_core_ops::{
    any_accounts_direct_open_untracked, any_aux_direct_open_untracked,
    any_core_direct_open_untracked, clear_direct_overlay, has_direct_open,
    has_direct_open_untracked, render_overlay_fallback, replace_pending_modal,
};
use super::super::CONNECT;
use super::super::pending::{
    ActionContext, LoadPhase, PendingConnectAction, PendingModal, SplitOverlay, drain_nonmodal,
    notify_account_switch_cancelled, settle_failed_nonmodal,
};
use crate::App;
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale};

/// Process-wide loaded vtable for cross-window reuse.
static LOADED_ACCOUNTS: OnceLock<ConnectAccountsModule> = OnceLock::new();

thread_local! {
    static WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("connect_accounts")]`.
#[derive(Clone, Copy)]
pub(super) struct ConnectAccountsModule {
    open_connect_accounts: fn(&mut App, &str, bool, &mut Tx),
    activate_account: fn(&mut App, &str, &str, &str),
    open_unpaid: fn(&mut App, &mut Tx),
    pub(super) key_unpaid: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(super) render_unpaid: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    pub(super) dismiss_unpaid: fn(&mut App, &mut Tx),
}

fn open_connect_from_unpaid(s: &mut App, provider: Option<&str>, tx: &mut Tx) {
    if super::ready_module(s).is_none()
        && s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_unpaid_open)
    {
        s.kernel.slots.get_mut(&CONNECT).modal = Modal::Closed;
        AppOverlays::on_overlay_closed(s, UNPAID_OVERLAY_ID);
    }
    super::open_connect(s, provider, false, false, tx);
}

#[allow(unused_braces)]
mod core_loader {
    use opencode_feature_connect::accounts_split::{self, AccountsCoreOps};

    #[rune::split("connect", symbol = "connect_accounts_core_ops")]
    pub(super) async fn load_connect_accounts_core_ops() -> AccountsCoreOps {
        accounts_split::build_core_ops()
    }
}

mod loader {
    use opencode_feature_connect::{accounts_split, activate_account, unpaid};

    use super::{ConnectAccountsModule, open_connect_from_unpaid};
    use crate::App;

    #[rune::split("connect_accounts")]
    pub(super) async fn load_connect_accounts_module() -> ConnectAccountsModule {
        accounts_split::install_for::<App>();
        ConnectAccountsModule {
            open_connect_accounts: |s, provider, from_settings, tx| {
                accounts_split::open_accounts(s, provider, from_settings, tx);
            },
            activate_account: |s, name, id, label| activate_account(s, name, id, label),
            open_unpaid: |s, tx| unpaid::open(s, tx),
            key_unpaid: |s, ev, tx| unpaid::key_with(s, ev, tx, open_connect_from_unpaid),
            render_unpaid: |s, p, cx| unpaid::layer_with(s, p, cx, open_connect_from_unpaid),
            dismiss_unpaid: |s, tx| unpaid::close(s, tx),
        }
    }
}

/// Per-window loader slot, pending queue, phase, and deadline wake gate stored in [`CONNECT_SPLIT`].
pub(super) struct AccountsSplit {
    slot: SplitSlot<ConnectAccountsModule>,
    pending: VecDeque<PendingConnectAction>,
    pending_modal: PendingModal,
    phase: LoadPhase,
    coordinated_core_load: bool,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
}

impl Default for AccountsSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_connect_accounts_module),
            pending: VecDeque::new(),
            pending_modal: PendingModal::None,
            phase: LoadPhase::Idle,
            coordinated_core_load: false,
            schedule_poll: None,
            wake_gate: Arc::default(),
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for AccountsSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl AccountsSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        accounts_split::register_host(wake_registered, reload_or_retry);
        set_registered_waker(waker.clone());
        if self.schedule_poll.is_none() && !self.is_settled_terminal() { self.slot.set_waker(waker); }
    }
    #[inline] pub(super) fn slot(&self) -> &SplitSlot<ConnectAccountsModule> { &self.slot }
    #[inline] pub(super) fn ready_module(&self) -> Option<ConnectAccountsModule> { self.slot.value().copied() }
    #[inline] pub(super) fn is_failed(&self) -> bool { self.slot.is_failed() }
    #[inline] pub(super) fn has_pending_modal(&self) -> bool { !self.pending_modal.is_none() }
    #[inline] pub(super) fn pending_modal_which(&self) -> Option<SplitOverlay> { self.pending_modal.which() }
    #[inline] pub(super) fn pending_modal_is_connect_family(&self) -> bool { self.pending_modal.is_connect_family() }
    #[inline] fn has_pending_work(&self) -> bool { !self.pending.is_empty() || !self.pending_modal.is_none() }
    #[inline] fn is_active(&self) -> bool { self.slot.is_loading() || self.slot.is_waiting_retry() }

    #[inline]
    pub(super) fn needs_core(&self) -> bool {
        self.pending_modal.which() == Some(SplitOverlay::Connect)
            || self.pending.iter().any(|a| matches!(a, PendingConnectAction::ActivateAccount { .. }))
    }

    #[inline]
    fn has_pollable_pending(&self, core_ready: bool) -> bool {
        !self.pending_modal.is_none()
            || (self.phase != LoadPhase::Ready && !self.pending.is_empty())
            || self.pending.iter().any(|a| core_ready || !matches!(a, PendingConnectAction::ActivateAccount { .. }))
    }

    #[inline] fn is_stale(&self) -> bool { matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true) }
    #[inline] fn is_settled_terminal(&self) -> bool { self.phase == LoadPhase::Ready || self.slot.value().is_some() || self.is_stale() }

    fn clear_waker(&mut self) {
        self.wake_gate.disarm();
        self.schedule_poll = None;
        self.slot.clear_waker();
    }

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

    fn replace_modal(&mut self, which: SplitOverlay, ctx: ActionContext, from_settings: bool) -> Option<SplitOverlay> {
        replace_pending_modal(&mut self.pending, &mut self.pending_modal, which, ctx, from_settings)
    }

    fn clear_any_pending_modal(&mut self, direct_open: bool) -> Option<SplitOverlay> {
        let prev = std::mem::take(&mut self.pending_modal).which()?;
        self.pending.retain(|a| a.modal_overlay() != Some(prev));
        let _reset = self.maybe_reset_requested(direct_open);
        Some(prev)
    }
}

enum PollOutcome {
    Pending { due: Option<f64>, state: LoadState },
    Ready { module: ConnectAccountsModule, prev_modal: Option<SplitOverlay>, actions: Vec<PendingConnectAction> },
    Failed { stale: bool, nonmodal: Vec<PendingConnectAction> },
}

fn set_registered_waker(waker: Waker) { WAKE.with(|c| if let Ok(mut slot) = c.try_borrow_mut() { *slot = Some(waker); }); }
fn wake_registered() { WAKE.with(|c| if let Ok(slot) = c.try_borrow() && let Some(wake) = slot.as_ref() { wake(); }); }

fn reload_or_retry(any: &mut dyn Any, tx: &mut Tx) {
    if super::super::fallback::reload_browser_page() { return; }
    if let Some(s) = any.downcast_mut::<App>() { retry_load(s, tx); }
}

fn install_core_when_loaded() -> bool {
    if !accounts_split::has_core_ops()
        && rune::split::is_chunk_loaded("connect")
        && let Some(Ok(ops)) = opencode_kit::async_task::try_block_on_ready(core_loader::load_connect_accounts_core_ops())
    {
        accounts_split::install_core_ops(ops);
        return true;
    }
    false
}

#[inline] pub(super) fn ready_module(s: &App) -> Option<ConnectAccountsModule> { s.kernel.slots.try_untracked(&CONNECT_SPLIT)?.accounts_split.ready_module() }
#[inline] fn ready_or_loaded(s: &App) -> Option<ConnectAccountsModule> { ready_module(s).or_else(|| LOADED_ACCOUNTS.get().copied()) }

fn direct_open_untracked(s: &App) -> bool {
    any_accounts_direct_open_untracked(s)
        || s.kernel.slots.try_untracked(&CONNECT).and_then(Connect::dialog)
            .and_then(|o| o.dialog.provider.as_ref()).is_some_and(|p| matches!(p.step, Step::Accounts { .. }))
}

pub(super) fn needs_poll(s: &App) -> bool {
    accounts_split::has_request()
        || s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
            let acc = &st.accounts_split;
            let core_ready = st.slot.value().is_some() || super::loaded_module().is_some();
            acc.is_active()
                || acc.phase == LoadPhase::Requested
                || (acc.slot.value().is_some() && acc.phase != LoadPhase::Ready)
                || acc.has_pollable_pending(core_ready)
                || (acc.coordinated_core_load && !acc.needs_core() && !has_transferred_core(st))
        })
}

fn schedule_poll(s: &App) {
    let schedule = s.kernel.slots.try_untracked(&CONNECT_SPLIT).and_then(|st| st.accounts_split.schedule_poll.clone());
    match schedule {
        Some(wake) => wake(),
        None => super::wake_app(s),
    }
}

fn ensure_waker(s: &mut App) {
    accounts_split::register_host(wake_registered, reload_or_retry);
    let needs_waker = s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_none_or(|st| {
        st.accounts_split.schedule_poll.is_none() && !st.accounts_split.is_settled_terminal()
    });
    if !needs_waker { return; }
    let schedule = build_poll_waker(s, poll);
    let acc = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).accounts_split;
    if acc.schedule_poll.is_none() && !acc.is_settled_terminal() {
        acc.schedule_poll = Some(Arc::clone(&schedule));
        set_registered_waker(Arc::clone(&schedule));
        acc.slot.set_waker(schedule);
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
    let valid = due.filter(|d| d.is_finite());
    let wake_key = s.kernel.slots.try_untracked(&CONNECT_SPLIT).map(|st| {
        let acc = &st.accounts_split;
        match acc.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&acc.wake_gate, schedule, valid, tx.clock()),
            None => acc.wake_gate.disarm(),
        }
        acc.slot.wake_key()
    });
    if let Some(key) = wake_key {
        match valid {
            Some(d) => tx.wake_at_key(key, d),
            None => tx.cancel_wake(key),
        }
    }
}

fn drain_matching(pending: &mut VecDeque<PendingConnectAction>, mut pred: impl FnMut(&PendingConnectAction) -> bool) -> Vec<PendingConnectAction> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < pending.len() {
        if pred(&pending[i]) { if let Some(act) = pending.remove(i) { out.push(act); } } else { i += 1; }
    }
    out
}

fn settle(acc: &mut AccountsSplit, core_ready: bool) -> PollOutcome {
    if let Some(module) = acc.ready_module() {
        acc.phase = LoadPhase::Ready;
        acc.clear_waker();
        let prev_modal = std::mem::take(&mut acc.pending_modal).which();
        let actions = drain_matching(&mut acc.pending, |a| core_ready || !matches!(a, PendingConnectAction::ActivateAccount { .. }));
        return PollOutcome::Ready { module, prev_modal, actions };
    }
    if let Some(stale) = slot_failed_stale(&acc.slot) {
        acc.phase = LoadPhase::Failed { stale };
        if stale { acc.clear_waker(); } else { acc.wake_gate.disarm(); }
        return PollOutcome::Failed { stale, nonmodal: drain_nonmodal(&mut acc.pending) };
    }
    let active = acc.is_active();
    let state = if active || acc.phase == LoadPhase::Requested { LoadState::Loading } else { LoadState::Idle };
    PollOutcome::Pending { due: active.then(|| acc.slot.next_wake_at()).flatten(), state }
}

fn outcome_mutated(outcome: &PollOutcome) -> bool {
    match outcome {
        PollOutcome::Ready { prev_modal, actions, .. } => prev_modal.is_some() || !actions.is_empty(),
        PollOutcome::Failed { nonmodal, .. } => !nonmodal.is_empty(),
        PollOutcome::Pending { .. } => false,
    }
}

fn replay_actions(s: &mut App, m: ConnectAccountsModule, actions: Vec<PendingConnectAction>, tx: &mut Tx) {
    for action in actions {
        match action {
            PendingConnectAction::OpenConnect { ctx, provider, from_settings, accounts: true } => {
                let Some(id) = provider.as_deref() else { continue };
                if !ctx.matches_dialog(s, SplitOverlay::Connect, from_settings) { continue; }
                if super::ready_module(s).is_some() {
                    let _installed = install_core_when_loaded();
                    (m.open_connect_accounts)(s, id, from_settings, tx);
                } else {
                    transfer_pending_connect(s, ctx.clone(), from_settings, PendingConnectAction::OpenConnect { ctx, provider, from_settings, accounts: true }, tx);
                }
            }
            PendingConnectAction::OpenUnpaid { ctx } => {
                if ctx.matches_dialog(s, SplitOverlay::Unpaid, false) { (m.open_unpaid)(s, tx); }
            }
            PendingConnectAction::ActivateAccount { ctx, provider_name, account_id, account_label } => {
                if !ctx.matches_account_switch(s) {
                    notify_account_switch_cancelled(s, &provider_name, &account_label);
                } else if super::ready_or_loaded(s).is_some() {
                    (m.activate_account)(s, &provider_name, &account_id, &account_label);
                } else {
                    queue_activation_waiting_core(s, PendingConnectAction::ActivateAccount { ctx, provider_name, account_id, account_label });
                }
            }
            _ => {}
        }
    }
}

fn finish_outcome(s: &mut App, tx: &mut Tx, outcome: PollOutcome) -> bool {
    let progressed = match outcome {
        PollOutcome::Pending { due, state } => {
            accounts_split::set_load_state(state);
            sync_wake(s, tx, due);
            false
        }
        PollOutcome::Failed { stale, nonmodal } => {
            accounts_split::set_load_state(LoadState::Failed { stale });
            accounts_split::clear_requests();
            sync_wake(s, tx, None);
            let had_nonmodal = !nonmodal.is_empty();
            if had_nonmodal { settle_failed_nonmodal(s, nonmodal, stale, tx); }
            had_nonmodal
        }
        PollOutcome::Ready { module, prev_modal, actions } => {
            accounts_split::set_load_state(LoadState::Ready);
            accounts_split::clear_requests();
            sync_wake(s, tx, None);
            let core_installed = install_core_when_loaded();
            let installed = LOADED_ACCOUNTS.set(module).is_ok();
            let drained = !actions.is_empty();
            replay_actions(s, module, actions, tx);
            if let Some(ov) = prev_modal
                && !has_direct_open_untracked(s, ov)
                && !super::is_pending_modal_untracked(s, ov)
            {
                AppOverlays::on_overlay_closed(s, ov.overlay_id());
            }
            if installed || core_installed || drained || direct_open_untracked(s) { tx.instant(); }
            installed || core_installed || drained
        }
    };
    reset_core_if_idle(s, tx);
    progressed
}

fn start_or_enqueue(s: &mut App, action: Option<PendingConnectAction>, tx: Option<&mut Tx>) {
    ensure_waker(s);
    if let Some(tx) = tx {
        start_load(s, action, tx, false);
        return;
    }
    let (changed, ready) = {
        let acc = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).accounts_split;
        (acc.push_and_request(action), acc.ready_module().is_some())
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    if ready { let _polled = poll(s, &mut Tx::default()); } else if changed { schedule_poll(s); }
}

pub(super) fn open_connect_accounts(s: &mut App, provider: &str, from_settings: bool, tx: &mut Tx) {
    let acc_ready = ready_module(s);
    let core_ready = super::ready_module(s).is_some();
    if let Some(acc) = acc_ready && core_ready {
        let _installed = install_core_when_loaded();
        (acc.open_connect_accounts)(s, provider, from_settings, tx);
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    ConnectHost::before_dialog_open(s);
    let ctx = ActionContext::capture(s, ConnectHost::server_key(s));
    let action = PendingConnectAction::OpenConnect { ctx: ctx.clone(), provider: Some(provider.to_owned()), from_settings, accounts: true };
    if acc_ready.is_some() {
        begin_pending_modal_in(s, PendingSlot::Core, SplitOverlay::Connect, ctx, from_settings, return_focus);
        super::start_or_enqueue(s, Some(action), Some(tx));
        return;
    }
    begin_pending_modal_in(s, PendingSlot::Accounts, SplitOverlay::Connect, ctx, from_settings, return_focus);
    if !core_ready { request_coordinated_core(s, Some(tx)); }
    start_or_enqueue(s, Some(action), Some(tx));
}

pub(in super::super) fn replay_open_connect_accounts(s: &mut App, id: &str, from_settings: bool, tx: &mut Tx) {
    let _installed = install_core_when_loaded();
    if let Some(acc) = ready_or_loaded(s) && accounts_split::has_core_ops() { (acc.open_connect_accounts)(s, id, from_settings, tx); } else { open_connect_accounts(s, id, from_settings, tx); }
}

fn request_coordinated_core(s: &mut App, tx: Option<&mut Tx>) {
    s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).accounts_split.coordinated_core_load = true;
    super::start_or_enqueue(s, None, tx);
}

fn queue_activation_waiting_core(s: &mut App, action: PendingConnectAction) {
    s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).accounts_split.pending.push_back(action);
    s.kernel.slots.touch(&CONNECT_SPLIT);
    request_coordinated_core(s, None);
}

fn drain_pending_activations(s: &mut App) -> Vec<PendingConnectAction> {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return Vec::new() };
    drain_matching(&mut st.accounts_split.pending, |a| matches!(a, PendingConnectAction::ActivateAccount { .. }))
}

pub(super) fn on_core_ready(s: &mut App, tx: &mut Tx) -> bool {
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) { st.accounts_split.coordinated_core_load = false; }
    let installed = install_core_when_loaded();
    let Some(acc) = ready_or_loaded(s) else { return installed };
    let activations = drain_pending_activations(s);
    if activations.is_empty() { return installed; }
    s.kernel.slots.touch(&CONNECT_SPLIT);
    replay_actions(s, acc, activations, tx);
    true
}

fn has_transferred_core(st: &ConnectSplit) -> bool {
    st.pending_modal.which() == Some(SplitOverlay::Connect)
        && st.pending.iter().any(|a| matches!(a, PendingConnectAction::OpenConnect { accounts: true, .. }))
}

fn has_coordinated_transferred_core(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.accounts_split.coordinated_core_load && has_transferred_core(st))
}

pub(super) fn on_core_failed(s: &mut App, stale: bool, tx: &mut Tx) -> bool {
    let activations = drain_pending_activations(s);
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT)
        && !st.accounts_split.needs_core()
        && !has_transferred_core(st)
    {
        st.accounts_split.coordinated_core_load = false;
    }
    if activations.is_empty() { return false; }
    reset_if_idle(s, tx);
    s.kernel.slots.touch(&CONNECT_SPLIT);
    settle_failed_nonmodal(s, activations, stale, tx);
    true
}

fn reset_core_if_idle(s: &mut App, tx: &mut Tx) {
    let core_open = any_core_direct_open_untracked(s);
    let changed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        if !st.accounts_split.coordinated_core_load || st.accounts_split.needs_core() || has_transferred_core(st) { return; }
        st.accounts_split.coordinated_core_load = false;
        if core_open || !st.pending.is_empty() || !st.pending_modal.is_none() || st.slot.value().is_some() { return; }
        let mut changed = st.maybe_reset_requested(false);
        if st.slot.is_loading() || st.slot.is_waiting_retry() { changed |= st.slot.reset(tx); }
        changed
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
}

pub(super) fn activate_account(s: &mut App, provider_name: &str, account_id: &str, account_label: &str) {
    let acc_ready = ready_module(s);
    let core_ready = super::ready_or_loaded(s).is_some();
    if let Some(acc) = acc_ready && core_ready { (acc.activate_account)(s, provider_name, account_id, account_label); return; }
    let ctx = ActionContext::capture(s, ConnectHost::server_key(s));
    let action = PendingConnectAction::ActivateAccount { ctx, provider_name: provider_name.to_owned(), account_id: account_id.to_owned(), account_label: account_label.to_owned() };
    if acc_ready.is_some() { queue_activation_waiting_core(s, action); return; }
    if !core_ready { request_coordinated_core(s, None); }
    start_or_enqueue(s, Some(action), None);
}

pub(super) fn open_unpaid(s: &mut App, tx: &mut Tx) {
    if let Some(acc) = ready_module(s) { (acc.open_unpaid)(s, tx); return; }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    ConnectHost::before_dialog_open(s);
    let ctx = ActionContext::capture(s, ConnectHost::server_key(s));
    begin_pending_modal_in(s, PendingSlot::Accounts, SplitOverlay::Unpaid, ctx.clone(), false, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenUnpaid { ctx }), Some(tx));
}

pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
    ensure_waker(s);
    start_load(s, None, tx, true);
}

fn start_load(s: &mut App, action: Option<PendingConnectAction>, tx: &mut Tx, explicit_retry: bool) {
    let core_ready = super::ready_or_loaded(s).is_some();
    let (changed, outcome) = {
        let acc = &mut s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).accounts_split;
        let queued = acc.push_and_request(action);
        let prev_phase = acc.phase;
        let started = if acc.is_settled_terminal() { false } else if acc.slot.is_idle() { acc.slot.load(tx) } else if explicit_retry || acc.slot.is_failed() { acc.slot.retry(tx) } else { false };
        let outcome = settle(acc, core_ready);
        (queued || started || outcome_mutated(&outcome) || acc.phase != prev_phase, outcome)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    let progressed = finish_outcome(s, tx, outcome);
    if changed && !progressed && ready_module(s).is_none() { super::wake_app(s); }
}

pub(super) fn clear_pending_modal_only(s: &mut App, which: SplitOverlay) -> bool {
    let direct_open = direct_open_untracked(s);
    let (cleared, changed) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return false };
        let acc = &mut st.accounts_split;
        let before = acc.pending.len();
        acc.pending.retain(|a| a.modal_overlay() != Some(which));
        let cleared = acc.pending_modal.which() == Some(which);
        if cleared { acc.pending_modal = PendingModal::None; }
        let reset = acc.maybe_reset_requested(direct_open);
        (cleared, cleared || acc.pending.len() != before || reset)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    cleared
}

fn clear_reset_state(s: &App, tx: &mut Tx) {
    accounts_split::clear_requests();
    accounts_split::set_load_state(LoadState::Idle);
    sync_wake(s, tx, None);
}

pub(super) fn reset_if_idle(s: &mut App, tx: &mut Tx) {
    let direct_open = direct_open_untracked(s);
    let (changed, reset_slot) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        let acc = &mut st.accounts_split;
        let (rp, rs) = (acc.maybe_reset_requested(direct_open), acc.reset_if_idle_and_active(direct_open, tx));
        (rp || rs, rs)
    };
    if reset_slot { clear_reset_state(s, tx); }
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
}

pub(super) fn cancel_for_server(s: &mut App, server: &ServerKey, tx: &mut Tx) {
    let direct_open = direct_open_untracked(s);
    let (closed_overlay, cancelled_accounts, touched, reset_slot) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        let acc = &mut st.accounts_split;
        let dropped = drain_matching(&mut acc.pending, |a| crate::servers::runtime::same_peer_key(a.server(), server));
        let removed = !dropped.is_empty();
        let cancelled_accounts: Vec<_> = dropped.into_iter().filter_map(|a| match a {
            PendingConnectAction::ActivateAccount { provider_name, account_label, .. } => Some((provider_name, account_label)),
            _ => None,
        }).collect();
        let closed_overlay = match &acc.pending_modal {
            PendingModal::Active { which, ctx, .. } if crate::servers::runtime::same_peer_key(&ctx.server, server) => {
                let ov = *which; acc.pending_modal = PendingModal::None; Some(ov)
            }
            _ => None,
        };
        let (rp, rs) = (acc.maybe_reset_requested(direct_open), acc.reset_if_idle_and_active(direct_open, tx));
        (closed_overlay, cancelled_accounts, removed || closed_overlay.is_some() || rp || rs, rs)
    };
    if reset_slot { clear_reset_state(s, tx); }
    if touched { s.kernel.slots.touch(&CONNECT_SPLIT); }
    reset_core_if_idle(s, tx);
    if let Some(ov) = closed_overlay && !super::is_pending_modal_untracked(s, ov) {
        AppOverlays::on_overlay_closed(s, ov.overlay_id());
    }
    for (provider_name, account_label) in cancelled_accounts {
        notify_account_switch_cancelled(s, &provider_name, &account_label);
    }
}

/// Polls the `connect_accounts` split slot, cancels invalidated pending modals, resets cancelled
/// in-flight loads, updates deadline wakes, settles failed nonmodal account switches, and replays
/// queued actions once ready.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = direct_open_untracked(s);
    let need_direct_load = direct_open
        && s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_none_or(|st| {
            st.accounts_split.ready_module().is_none() && !matches!(st.accounts_split.phase, LoadPhase::Failed { .. })
        });
    if !need_direct_load && !needs_poll(s) { return false; }
    let core_installed = install_core_when_loaded();
    let retry_req = accounts_split::take_retry_request();
    let had_req = accounts_split::has_request() || retry_req;
    let invalidated_modal = s.kernel.slots.try_untracked(&CONNECT_SPLIT).and_then(|st| match &st.accounts_split.pending_modal {
        PendingModal::Active { which, ctx, from_settings } if !ctx.matches_dialog(s, *which, *from_settings) => Some(*which),
        _ => None,
    });
    let will_need_work = direct_open
        || s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
            (invalidated_modal.is_none() && st.accounts_split.has_pending_modal())
                || st.accounts_split.pending.iter().any(|a| invalidated_modal.is_none() || a.modal_overlay() != invalidated_modal)
        });
    if will_need_work { ensure_waker(s); }
    let core_ready = super::ready_or_loaded(s).is_some();
    let (touched, outcome) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            if had_req { accounts_split::clear_requests(); }
            return core_installed;
        };
        let acc = &mut st.accounts_split;
        let prev_phase = acc.phase;
        let mut changed = core_installed;
        if let Some(which) = invalidated_modal {
            if acc.pending_modal.which() == Some(which) { acc.pending_modal = PendingModal::None; }
            acc.pending.retain(|a| a.modal_overlay() != Some(which));
            let _reset = acc.maybe_reset_requested(direct_open);
            changed = true;
        }
        let outcome = if acc.has_pending_work() || direct_open {
            if retry_req && !acc.is_settled_terminal() { acc.phase = LoadPhase::Requested; }
            let started = if acc.phase == LoadPhase::Requested {
                if acc.slot.is_idle() { acc.slot.load(tx) } else if retry_req || (acc.slot.is_failed() && !acc.is_stale()) { acc.slot.retry(tx) } else { false }
            } else if direct_open && acc.slot.is_idle() { acc.phase = LoadPhase::Requested; acc.slot.load(tx) } else { false };
            changed |= started;
            if !started { changed |= acc.slot.poll(tx); }
            if had_req { accounts_split::clear_requests(); }
            settle(acc, core_ready)
        } else {
            if had_req { accounts_split::clear_requests(); }
            if acc.phase == LoadPhase::Requested { acc.phase = LoadPhase::Idle; }
            if acc.is_active() { acc.wake_gate.disarm(); changed |= acc.slot.reset(tx); }
            match acc.ready_module() {
                Some(module) => {
                    acc.phase = LoadPhase::Ready;
                    acc.clear_waker();
                    PollOutcome::Ready { module, prev_modal: None, actions: Vec::new() }
                }
                None => PollOutcome::Pending { due: None, state: LoadState::Idle },
            }
        };
        (changed || outcome_mutated(&outcome) || acc.phase != prev_phase, outcome)
    };
    if let Some(which) = invalidated_modal && !super::is_pending_modal_untracked(s, which) {
        AppOverlays::on_overlay_closed(s, which.overlay_id());
    }
    if touched { s.kernel.slots.touch(&CONNECT_SPLIT); }
    finish_outcome(s, tx, outcome) || touched
}

#[derive(Clone, Copy)]
enum PendingSlot { Core, Aux, Accounts }

pub(super) fn begin_pending_modal(s: &mut App, which: SplitOverlay, ctx: ActionContext, from_settings: bool, return_focus: Option<String>) {
    let target = if which.is_aux() { PendingSlot::Aux } else if which.is_accounts() { PendingSlot::Accounts } else { PendingSlot::Core };
    begin_pending_modal_in(s, target, which, ctx, from_settings, return_focus);
}

fn begin_pending_modal_in(s: &mut App, target: PendingSlot, which: SplitOverlay, ctx: ActionContext, from_settings: bool, return_focus: Option<String>) {
    let (core_open, aux_open, acc_open) = (any_core_direct_open_untracked(s), any_aux_direct_open_untracked(s), direct_open_untracked(s));
    let (prev, wake_aux, wake_acc) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let clear_core = |st: &mut ConnectSplit| {
            let p = std::mem::take(&mut st.pending_modal).which();
            if let Some(ov) = p { st.pending.retain(|a| a.modal_overlay() != Some(ov)); let _r = st.maybe_reset_requested(core_open); }
            p
        };
        match target {
            PendingSlot::Core => {
                let pa = st.aux_split.clear_any_pending_modal(aux_open);
                let pc = st.accounts_split.clear_any_pending_modal(acc_open);
                if !st.accounts_split.needs_core() { st.accounts_split.coordinated_core_load = false; }
                ([replace_pending_modal(&mut st.pending, &mut st.pending_modal, which, ctx, from_settings), pa, pc], pa.is_some() && st.aux_split.is_active(), pc.is_some() && st.accounts_split.is_active())
            }
            PendingSlot::Aux => {
                let p0 = clear_core(st);
                let pc = st.accounts_split.clear_any_pending_modal(acc_open);
                ([p0, st.aux_split.replace_modal(which, ctx, from_settings), pc], false, pc.is_some() && st.accounts_split.is_active())
            }
            PendingSlot::Accounts => {
                let p0 = clear_core(st);
                let pa = st.aux_split.clear_any_pending_modal(aux_open);
                ([p0, pa, st.accounts_split.replace_modal(which, ctx, from_settings)], pa.is_some() && st.aux_split.is_active(), false)
            }
        }
    };
    s.kernel.slots.touch(&CONNECT_SPLIT);
    if wake_aux { super::aux_loader::schedule_poll(s); }
    if wake_acc || ((prev[0] == Some(SplitOverlay::Connect) || prev[2] == Some(SplitOverlay::Connect)) && which != SplitOverlay::Connect) { schedule_poll(s); }
    for prev_ov in prev.into_iter().flatten() {
        if prev_ov != which { AppOverlays::on_overlay_closed(s, prev_ov.overlay_id()); }
    }
    AppOverlays::on_overlay_opened(s, which.overlay_id(), return_focus);
}

fn transfer_pending_connect(s: &mut App, ctx: ActionContext, from_settings: bool, action: PendingConnectAction, tx: &mut Tx) {
    let prev_core = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        st.accounts_split.coordinated_core_load = true;
        replace_pending_modal(&mut st.pending, &mut st.pending_modal, SplitOverlay::Connect, ctx, from_settings)
    };
    if let Some(prev_ov) = prev_core && prev_ov != SplitOverlay::Connect { AppOverlays::on_overlay_closed(s, prev_ov.overlay_id()); }
    super::start_or_enqueue(s, Some(action), Some(tx));
}

pub(super) fn try_dismiss_overlay(s: &mut App, tx: &mut Tx, which: SplitOverlay) -> bool {
    if which == SplitOverlay::Connect && (clear_pending_modal_only(s, which) || has_coordinated_transferred_core(s)) {
        reset_if_idle(s, tx);
        let _cleared_core = super::clear_pending_modal_only(s, which);
        if has_direct_open_untracked(s, which) { clear_direct_overlay(s, which); }
        reset_core_if_idle(s, tx);
        tx.instant();
        AppOverlays::on_overlay_closed(s, which.overlay_id());
        ConnectHost::auto_focus_composer(s, tx);
        return true;
    }
    if !which.is_accounts() { return false; }
    if let Some(acc) = ready_module(s) { (acc.dismiss_unpaid)(s, tx); return true; }
    let cleared = clear_pending_modal_only(s, which);
    let direct = has_direct_open_untracked(s, which);
    if direct { clear_direct_overlay(s, which); }
    if cleared || direct {
        reset_if_idle(s, tx);
        tx.instant();
        AppOverlays::on_overlay_closed(s, which.overlay_id());
        ConnectHost::auto_focus_composer(s, tx);
    }
    true
}

pub(super) fn overlay_open(s: &App, split: &ConnectSplit, which: SplitOverlay) -> Option<bool> {
    let acc = &split.accounts_split;
    let pending_here = acc.ready_module().is_none() && acc.pending_modal_which() == Some(which);
    if which.is_accounts() { Some(pending_here || has_direct_open(s, which)) } else if which == SplitOverlay::Connect && pending_here { Some(true) } else { None }
}

pub(super) fn render_overlay(s: &App, p: &Pal, cx: &Cx<App>, split: &ConnectSplit, which: SplitOverlay) -> Option<Vec<El>> {
    let acc = &split.accounts_split;
    if which.is_accounts() {
        if let Some(m) = acc.ready_module() { return Some((m.render_unpaid)(s, p, cx)); }
        if acc.pending_modal_which() != Some(which) && !has_direct_open(s, which) { return Some(Vec::new()); }
        return Some(render_overlay_fallback(s, p, cx, acc.slot(), which));
    }
    if which == SplitOverlay::Connect && acc.ready_module().is_none() && acc.pending_modal_which() == Some(which) {
        return Some(render_overlay_fallback(s, p, cx, acc.slot(), which));
    }
    None
}

pub(super) fn retry_flags(s: &App) -> (bool, bool, bool) {
    let (core_open, aux_open, acc_open) = (any_core_direct_open_untracked(s), any_aux_direct_open_untracked(s), direct_open_untracked(s));
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).map_or((false, false, false), |st| (
        st.slot.is_failed() && (!st.pending_modal.is_none() || core_open || st.accounts_split.pending_modal_which() == Some(SplitOverlay::Connect)),
        st.aux_split.is_failed() && (st.aux_split.has_pending_modal() || aux_open),
        st.accounts_split.is_failed() && (st.accounts_split.has_pending_modal() || acc_open),
    ))
}
