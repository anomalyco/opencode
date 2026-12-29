//! Lazy WebAssembly code-splitting boundary (`#[rune::split("connect")]`) for the Connect provider
//! dialog. Multi-account management (`steps::accounts`, `dialog::accounts`, `open_connect_accounts`,
//! `activate_account`) and `SplitOverlay::Unpaid` live in `#[rune::split("connect_accounts")]` via
//! `accounts_loader`, auxiliary overlays (`Welcome`, `UsageLimit`) and MCP dialogs live in
//! `#[rune::split("connect_aux")]` via `aux_loader`, server management modals and `connect_screen`
//! live in `#[rune::split("connect_servers")]` via `servers_loader`, and the `rqrr` software QR
//! decoder lives in `#[rune::split("connect_qr")]` via `super::qr`.
//!
//! Frame-0 picker/catalog hydration (`picker_reads`, `catalog`, `SyncCatalogs`, `PickerRead`),
//! MCP server listing (`McpRequest::ListServers`), and lightweight server-surface slots/predicates
//! remain in `main.wasm`. On native desktop and unsplit `-Dev` web builds, [`SplitSlot::load`]
//! resolves synchronously in zero frames (and server surfaces call their `*_impl` entrypoints
//! directly with zero deferral).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod accounts_loader;
mod aux_core_ops;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod aux_loader;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod servers;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod servers_loader;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod views;

use std::collections::VecDeque;
use std::sync::OnceLock;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_connect::{
    activate_account as run_activate_account, open_accounts as connect_open_accounts, unpaid,
};
use opencode_feature_connect::{
    Connect, ConnectHost, ConnectJob, ConnectReply, Modal, OVERLAY_ID,
    apply_reply_on as connect_apply_reply_on, catalogs_changed_on, close as connect_close,
    close_detached as connect_close_detached_impl, key as connect_key, open as connect_open,
    usage_limit, view as connect_view,
};
use opencode_kernel::{AppEnv, AppOverlays, Slot};
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyState};
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Cx, El, Key, KeyEvent, Tx, Waker};
use session_view::palette::Pal;

use super::CONNECT;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::fallback;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use super::fallback::reload_browser_page;
pub(crate) use super::jobs::{spawn_connect_job_on, spawn_mcp_job_on};
pub(super) use aux_core_ops::{ConnectAuxModule, any_direct_open_untracked};
use aux_core_ops::{clear_direct_overlay, close_mcp_unloaded, core_direct_open_untracked, has_direct_open, has_direct_open_untracked, render_overlay_fallback};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use aux_core_ops::replace_pending_modal;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use accounts_loader::replay_open_connect_accounts;
pub(crate) use super::pending::SplitOverlay;
use super::pending::{
    ActionContext, LoadPhase, PendingConnectAction, PendingModal,
    drain_nonmodal, notify_account_switch_cancelled, replay_actions, settle_failed_nonmodal,
};
use crate::App;
use crate::mcp::{active_mcp_server, auto_focus_after_mcp, before_mcp_dialog_open, can_toggle_mcp_shortcut, is_mcp_toggle_bind};

/// Per-window split slot and pending-action queue for the `connect` Wasm chunk (`0` new `App` fields).
pub(crate) static CONNECT_SPLIT: Slot<ConnectSplit> = Slot::new_untracked_mut();

/// Process-wide loaded vtable for background job closures and detached scanner teardown.
static LOADED_MODULE: OnceLock<ConnectDialogsModule> = OnceLock::new();

/// `Copy` vtable of plain function pointers returned across the `#[rune::split("connect")]` boundary.
#[derive(Clone, Copy)]
pub(crate) struct ConnectDialogsModule {
    pub(super) open_connect: fn(&mut App, Option<&str>, bool, &mut Tx),
    pub(super) open_go_upsell: fn(&mut App, &mut Tx),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) open_connect_accounts: fn(&mut App, &str, bool, &mut Tx),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) activate_account: fn(&mut App, &str, &str, &str),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) open_unpaid: fn(&mut App, &mut Tx),
    close_connect_detached: fn(&mut App, &mut Tx),
    key_connect: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    catalogs_changed_on: fn(&mut App, &ServerKey, &mut Tx),
    pub(super) spawn_connect_job_on: fn(&mut App, ServerKey, ConnectJob),
    pub(super) apply_connect_reply_on: fn(&mut App, &ServerKey, ConnectReply, &mut Tx),
    render_overlay: fn(&App, &Pal, &Cx<App>, SplitOverlay) -> Vec<El>,
    dismiss_overlay: fn(&mut App, &mut Tx, SplitOverlay),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(super) aux: ConnectAuxModule,
}

/// Per-window loader slot and pending-action queue stored in [`CONNECT_SPLIT`].
pub(crate) struct ConnectSplit {
    slot: SplitSlot<ConnectDialogsModule>,
    pending: VecDeque<PendingConnectAction>,
    pending_modal: PendingModal,
    phase: LoadPhase,
    #[cfg(target_arch = "wasm32")]
    pub(super) qr: super::qr::QrSplit,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    aux_split: aux_loader::AuxSplit,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    accounts_split: accounts_loader::AccountsSplit,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    servers: servers::PendingServers,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    servers_split: servers_loader::ServersSplit,
}

impl Default for ConnectSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_connect_dialogs_module),
            pending: VecDeque::new(),
            pending_modal: PendingModal::None,
            phase: LoadPhase::Idle,
            #[cfg(target_arch = "wasm32")]
            qr: super::qr::QrSplit::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            aux_split: aux_loader::AuxSplit::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            accounts_split: accounts_loader::AccountsSplit::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            servers: servers::PendingServers::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            servers_split: servers_loader::ServersSplit::default(),
        }
    }
}

impl ConnectSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        rune::split::set_stale_build_waker(waker.clone());
        #[cfg(target_arch = "wasm32")]
        self.qr.set_waker(waker.clone());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        self.aux_split.set_waker(waker.clone());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        self.accounts_split.set_waker(waker.clone());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        self.servers_split.set_waker(waker.clone());
        self.slot.set_waker(waker);
    }

    fn needs_poll(&self) -> bool {
        self.slot.is_loading()
            || self.slot.is_waiting_retry()
            || self.phase == LoadPhase::Requested
            || !self.pending_modal.is_none()
    }

    pub(super) fn maybe_reset_requested(&mut self, direct_open: bool) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if self.accounts_split.needs_core() { return false; }
        if self.phase == LoadPhase::Requested
            && self.pending.is_empty()
            && self.pending_modal.is_none()
            && !direct_open
        {
            self.phase = LoadPhase::Idle;
            true
        } else {
            false
        }
    }
}

#[rune::split("connect")]
pub(crate) async fn load_connect_dialogs_module() -> ConnectDialogsModule {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !opencode_feature_connect::accounts_split::has_core_ops() { opencode_feature_connect::accounts_split::install_core_ops(opencode_feature_connect::accounts_split::build_core_ops()); }
    ConnectDialogsModule {
        open_connect: |s, provider, from_settings, tx| connect_open(s, provider, from_settings, tx),
        open_go_upsell: |s, tx| opencode_feature_connect::open_go_upsell(s, tx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        open_connect_accounts: |s, provider, from_settings, tx| connect_open_accounts(s, provider, from_settings, tx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        activate_account: |s, name, id, label| run_activate_account(s, name, id, label),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        open_unpaid: |s, tx| unpaid::open(s, tx),
        close_connect_detached: |s, tx| connect_close_detached_impl(s, tx),
        key_connect: |s, ev, tx| {
            #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
            { connect_key(s, ev, tx) || unpaid::key(s, ev, tx) }
            #[cfg(not(all(target_arch = "wasm32", not(rune_wasm_split))))]
            { connect_key(s, ev, tx) }
        },
        catalogs_changed_on: |s, server, tx| catalogs_changed_on(s, server, tx),
        spawn_connect_job_on: super::jobs::spawn_connect_job_loaded,
        apply_connect_reply_on: |s, server, reply, tx| connect_apply_reply_on(s, server, reply, tx),
        render_overlay: render_overlay_impl,
        dismiss_overlay: dismiss_overlay_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        aux: aux_core_ops::build_module(),
    }
}

fn render_overlay_impl(s: &App, p: &Pal, cx: &Cx<App>, which: SplitOverlay) -> Vec<El> {
    match which {
        SplitOverlay::Connect => connect_view::layer(s, p, cx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        SplitOverlay::Unpaid => unpaid::layer(s, p, cx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        SplitOverlay::Unpaid => Vec::new(),
        SplitOverlay::Welcome | SplitOverlay::UsageLimit | SplitOverlay::Mcp | SplitOverlay::McpSignIn | SplitOverlay::McpSignOut => Vec::new(),
    }
}

fn dismiss_overlay_impl(s: &mut App, tx: &mut Tx, which: SplitOverlay) {
    match which {
        SplitOverlay::Connect => connect_close(s, tx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        SplitOverlay::Unpaid => unpaid::close(s, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        SplitOverlay::Unpaid => {}
        SplitOverlay::Welcome | SplitOverlay::UsageLimit | SplitOverlay::Mcp | SplitOverlay::McpSignIn | SplitOverlay::McpSignOut => {}
    }
}

#[inline]
fn ready_module(s: &App) -> Option<ConnectDialogsModule> {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT)?.slot.value().copied()
}

#[inline]
pub(super) fn loaded_module() -> Option<ConnectDialogsModule> {
    LOADED_MODULE.get().copied()
}

#[inline]
pub(super) fn ready_or_loaded(s: &App) -> Option<ConnectDialogsModule> {
    ready_module(s).or_else(loaded_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline] fn aux_ready_module(s: &App) -> Option<ConnectAuxModule> { aux_loader::ready_module(s) }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline] fn aux_ready_module(s: &App) -> Option<ConnectAuxModule> { ready_module(s).map(|m| m.aux) }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline] pub(super) fn aux_loaded_module() -> Option<ConnectAuxModule> { aux_loader::loaded_module() }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline] pub(super) fn aux_loaded_module() -> Option<ConnectAuxModule> { loaded_module().map(|m| m.aux) }
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline] pub(super) fn aux_ready_or_loaded(s: &App) -> Option<ConnectAuxModule> { aux_loader::ready_or_loaded(s) }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline] pub(super) fn aux_ready_or_loaded(s: &App) -> Option<ConnectAuxModule> { ready_or_loaded(s).map(|m| m.aux) }

pub(super) fn enqueue_deferred(s: &mut App, action: PendingConnectAction) { start_or_enqueue(s, Some(action), None); }
pub(super) fn enqueue_deferred_aux(s: &mut App, action: PendingConnectAction) { start_or_enqueue_aux(s, Some(action), None); }
fn start_or_enqueue_aux(s: &mut App, action: Option<PendingConnectAction>, tx: Option<&mut Tx>) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    aux_loader::start_or_enqueue(s, action, tx);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    start_or_enqueue(s, action, tx);
}

fn connect_needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(ConnectSplit::needs_poll)
}

fn split_needs_poll(s: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    let qr_pending = super::qr::needs_poll(s);
    #[cfg(not(target_arch = "wasm32"))]
    let qr_pending = false;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let sub_pending = aux_loader::needs_poll(s) || accounts_loader::needs_poll(s) || servers_loader::needs_poll(s);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let sub_pending = false;
    connect_needs_poll(s) || sub_pending || qr_pending
}

#[inline]
pub(crate) fn is_idle(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let server_open = servers::any_direct_open_untracked(s);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let server_open = false;
    !any_direct_open_untracked(s) && !server_open && !split_needs_poll(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() { waker(); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn notify_qr_decoder_failed(s: &mut App, scan_gen: u64, stale: bool, tx: &mut Tx) -> bool {
    let Some(m) = servers_loader::ready_or_loaded(s) else { return false };
    (m.on_qr_decoder_failed)(s, scan_gen, stale, tx);
    true
}

/// True when any Connect, MCP, or server modal is currently showing a lazy-loading placeholder.
pub(crate) fn has_pending_modal(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let sub = st.aux_split.has_pending_modal() || st.accounts_split.has_pending_modal() || st.servers.has_pending_modal();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let sub = false;
        !st.pending_modal.is_none() || sub
    })
}

/// True when a Connect-family modal (Connect/Welcome/UsageLimit/Unpaid) is loading.
pub(crate) fn is_loading_connect_modal(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let sub = st.aux_split.pending_modal_is_connect_family() || st.accounts_split.pending_modal_is_connect_family();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let sub = false;
        st.pending_modal.is_connect_family() || sub
    })
}

fn is_pending_modal_untracked(s: &App, which: SplitOverlay) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if which.is_aux() { return st.aux_split.pending_modal_which() == Some(which); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if which.is_accounts() { return st.accounts_split.pending_modal_which() == Some(which); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if which == SplitOverlay::Connect && st.accounts_split.pending_modal_which() == Some(which) { return true; }
        st.pending_modal.which() == Some(which)
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn begin_pending_modal(s: &mut App, which: SplitOverlay, ctx: ActionContext, from_settings: bool, return_focus: Option<String>) {
    accounts_loader::begin_pending_modal(s, which, ctx, from_settings, return_focus);
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn begin_pending_modal(s: &mut App, which: SplitOverlay, ctx: ActionContext, from_settings: bool, return_focus: Option<String>) {
    let prev_core = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        replace_pending_modal(&mut st.pending, &mut st.pending_modal, which, ctx, from_settings)
    };
    s.kernel.slots.touch(&CONNECT_SPLIT);
    if let Some(prev_ov) = prev_core && prev_ov != which { AppOverlays::on_overlay_closed(s, prev_ov.overlay_id()); }
    AppOverlays::on_overlay_opened(s, which.overlay_id(), return_focus);
}

fn clear_pending_modal_only(s: &mut App, which: SplitOverlay) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if which.is_aux() { return aux_loader::clear_pending_modal_only(s, which); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if which.is_accounts() { return accounts_loader::clear_pending_modal_only(s, which); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let cleared_acc = if which == SplitOverlay::Connect { accounts_loader::clear_pending_modal_only(s, which) } else { false };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let cleared_acc = false;
    let direct_open = core_direct_open_untracked(s);
    let (cleared, changed) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return cleared_acc };
        let before = st.pending.len();
        st.pending.retain(|a| a.modal_overlay() != Some(which));
        let cleared = st.pending_modal.which() == Some(which);
        if cleared { st.pending_modal = PendingModal::None; }
        let reset_phase = st.maybe_reset_requested(direct_open);
        (cleared, cleared || st.pending.len() != before || reset_phase)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    cleared || cleared_acc
}

pub(super) fn start_or_enqueue(s: &mut App, action: Option<PendingConnectAction>, mut tx: Option<&mut Tx>) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        if let Some(act) = action { st.pending.push_back(act); }
        let prev_phase = st.phase;
        if st.phase != LoadPhase::Ready { st.phase = LoadPhase::Requested; }
        let started = match tx.as_deref_mut() {
            Some(tx) if st.slot.is_idle() => st.slot.load(tx),
            Some(tx) if st.slot.is_failed() => st.slot.retry(tx),
            _ => false,
        };
        started || st.phase != prev_phase
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { drain_with_opt_tx(s, tx); } else if changed { wake_app(s); }
}

fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    match tx {
        Some(tx) => { poll_connect(s, tx); }
        None => { poll_connect(s, &mut Tx::default()); }
    }
}

enum PollOutcome {
    Pending,
    Ready { module: ConnectDialogsModule, prev_modal: Option<SplitOverlay>, actions: Vec<PendingConnectAction> },
    Failed { stale: bool, nonmodal: Vec<PendingConnectAction> },
}

/// Polls the `connect`, `connect_aux`, `connect_accounts`, `connect_servers`, and `connect_qr`
/// split slots without short-circuiting any.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let connect_changed = poll_connect(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let sub_changed = aux_loader::poll(s, tx) | accounts_loader::poll(s, tx) | servers_loader::poll(s, tx);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let sub_changed = false;
    #[cfg(target_arch = "wasm32")]
    let qr_changed = super::qr::poll(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let qr_changed = false;
    connect_changed || sub_changed || qr_changed
}

fn poll_connect(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = core_direct_open_untracked(s);
    if !direct_open && !connect_needs_poll(s) {
        return false;
    }
    let invalidated_modal = s
        .kernel
        .slots
        .try_untracked(&CONNECT_SPLIT)
        .and_then(|st| match &st.pending_modal {
            PendingModal::Active { which, ctx, from_settings } if !ctx.matches_dialog(s, *which, *from_settings) => {
                Some(*which)
            }
            _ => None,
        });
    let (touched, outcome) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let mut changed = false;
        if let Some(which) = invalidated_modal {
            if st.pending_modal.which() == Some(which) { st.pending_modal = PendingModal::None; }
            st.pending.retain(|a| a.modal_overlay() != Some(which));
            let _ = st.maybe_reset_requested(direct_open);
            changed = true;
        }
        if st.phase == LoadPhase::Requested {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if st.slot.is_failed() {
                changed |= st.slot.retry(tx);
            }
        } else if direct_open && st.slot.is_idle() {
            st.phase = LoadPhase::Requested;
            changed |= st.slot.load(tx);
        }
        changed |= st.slot.poll(tx);
        let outcome = match st.slot.state() {
            LazyState::Ready(m) => {
                let module = *m;
                if st.phase != LoadPhase::Ready { st.phase = LoadPhase::Ready; changed = true; }
                let prev_modal = std::mem::take(&mut st.pending_modal).which();
                if prev_modal.is_some() { changed = true; }
                let actions = st.pending.drain(..).collect();
                PollOutcome::Ready { module, prev_modal, actions }
            }
            LazyState::Failed(err) => {
                let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
                let next_phase = LoadPhase::Failed { stale };
                if st.phase != next_phase { st.phase = next_phase; changed = true; }
                let nonmodal = drain_nonmodal(&mut st.pending);
                if !nonmodal.is_empty() { changed = true; }
                PollOutcome::Failed { stale, nonmodal }
            }
            LazyState::Idle | LazyState::Loading => PollOutcome::Pending,
        };
        (changed, outcome)
    };
    if let Some(which) = invalidated_modal {
        AppOverlays::on_overlay_closed(s, which.overlay_id());
    }
    if touched { s.kernel.slots.touch(&CONNECT_SPLIT); }
    match outcome {
        PollOutcome::Pending => touched,
        PollOutcome::Failed { stale, nonmodal } => {
            let had_nonmodal = !nonmodal.is_empty();
            if had_nonmodal { settle_failed_nonmodal(s, nonmodal, stale, tx); }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let had_acc = accounts_loader::on_core_failed(s, stale, tx);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            let had_acc = false;
            touched || had_nonmodal || had_acc
        }
        PollOutcome::Ready { module: m, prev_modal, actions } => {
            let _installed = LOADED_MODULE.set(m).is_ok();
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let acc_ready = accounts_loader::on_core_ready(s, tx);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            let acc_ready = false;
            let drained = !actions.is_empty();
            replay_actions(s, m, actions, tx);
            if let Some(ov) = prev_modal && !has_direct_open_untracked(s, ov) {
                AppOverlays::on_overlay_closed(s, ov.overlay_id());
            }
            touched || drained || acc_ready
        }
    }
}

pub(super) fn open_connect(s: &mut App, provider: Option<&str>, from_settings: bool, accounts: bool, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if accounts && let Some(id) = provider {
        accounts_loader::open_connect_accounts(s, id, from_settings, tx);
        return;
    }
    if let Some(m) = ready_module(s) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        if accounts && let Some(id) = provider {
            (m.open_connect_accounts)(s, id, from_settings, tx);
            return;
        }
        (m.open_connect)(s, provider, from_settings, tx);
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    ConnectHost::before_dialog_open(s);
    let server = ConnectHost::server_key(s);
    let ctx = ActionContext::capture(s, server);
    begin_pending_modal(s, SplitOverlay::Connect, ctx.clone(), from_settings, return_focus);
    start_or_enqueue(
        s,
        Some(PendingConnectAction::OpenConnect {
            ctx,
            provider: provider.map(str::to_owned),
            from_settings,
            accounts,
        }),
        Some(tx),
    );
}

pub(super) fn open_go_upsell(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.open_go_upsell)(s, tx); return; }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    ConnectHost::before_dialog_open(s);
    let ctx = ActionContext::capture(s, ConnectHost::server_key(s));
    begin_pending_modal(s, SplitOverlay::Connect, ctx.clone(), false, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenGoUpsell { ctx }), Some(tx));
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn activate_account(s: &mut App, provider_name: &str, account_id: &str, account_label: &str) {
    accounts_loader::activate_account(s, provider_name, account_id, account_label);
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn activate_account(s: &mut App, provider_name: &str, account_id: &str, account_label: &str) {
    if let Some(m) = ready_module(s) { (m.activate_account)(s, provider_name, account_id, account_label); return; }
    let ctx = ActionContext::capture(s, ConnectHost::server_key(s));
    start_or_enqueue(s, Some(PendingConnectAction::ActivateAccount {
        ctx, provider_name: provider_name.to_owned(), account_id: account_id.to_owned(), account_label: account_label.to_owned(),
    }), None);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn open_unpaid(s: &mut App, tx: &mut Tx) { accounts_loader::open_unpaid(s, tx); }

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn open_unpaid(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.open_unpaid)(s, tx); return; }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    ConnectHost::before_dialog_open(s);
    let ctx = ActionContext::capture(s, ConnectHost::server_key(s));
    begin_pending_modal(s, SplitOverlay::Unpaid, ctx.clone(), false, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenUnpaid { ctx }), Some(tx));
}

pub(super) fn open_usage_limit_deferred(s: &mut App, workspace: bool) -> bool {
    if let Some(m) = aux_ready_module(s) {
        return (m.open_usage_limit)(s, workspace, &mut Tx::default());
    }
    if s.kernel.slots.get(&CONNECT).is_modal_open() || has_pending_modal(s) {
        return false;
    }
    let now = AppEnv::now_ms(s);
    if ConnectHost::chatgpt_usage_limit_seen_at(s).is_some_and(|seen| now.saturating_sub(seen) < usage_limit::WINDOW_MS) {
        return false;
    }
    let server = ConnectHost::server_key(s);
    let ctx = ActionContext::capture(s, server);
    begin_pending_modal(s, SplitOverlay::UsageLimit, ctx.clone(), false, None);
    start_or_enqueue_aux(s, Some(PendingConnectAction::OpenUsageLimit { ctx, workspace }), None);
    true
}

pub(crate) fn toggle_mcp_dialog(s: &mut App, tx: &mut Tx) {
    if let Some(m) = aux_ready_module(s) {
        (m.toggle_mcp_dialog)(s, tx);
        return;
    }
    if is_pending_modal_untracked(s, SplitOverlay::Mcp) || has_direct_open_untracked(s, SplitOverlay::Mcp) {
        dismiss_overlay(s, tx, SplitOverlay::Mcp);
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    before_mcp_dialog_open(s);
    let server = active_mcp_server(s);
    let ctx = ActionContext::capture(s, server);
    begin_pending_modal(s, SplitOverlay::Mcp, ctx.clone(), false, return_focus);
    start_or_enqueue_aux(s, Some(PendingConnectAction::OpenMcp { ctx }), Some(tx));
}

pub(super) fn on_catalogs_changed(s: &mut App, server: &ServerKey, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.catalogs_changed_on)(s, server, tx);
    }
}

pub(super) fn close_connect_detached(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.close_connect_detached)(s, tx);
        return;
    }
    let cleared = clear_pending_modal_only(s, SplitOverlay::Connect);
    let had_direct = s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_open);
    if had_direct {
        s.kernel.slots.get_mut(&CONNECT).modal = Modal::Closed;
    }
    if cleared || had_direct {
        tx.instant();
        AppOverlays::on_overlay_closed(s, OVERLAY_ID);
        ConnectHost::auto_focus_composer(s, tx);
    }
}

pub(super) fn close_mcp_for_server(s: &mut App, server: &ServerKey, permanent: bool, tx: &mut Tx) {
    if let Some(m) = aux_ready_module(s) {
        (m.close_mcp_for_server)(s, server, permanent, tx);
        return;
    }
    let (closed_any, close_sign_in) = close_mcp_unloaded(s, server, permanent, tx);
    if close_sign_in {
        enqueue_deferred_aux(s, PendingConnectAction::CloseMcpForServer { server: server.clone(), permanent });
    } else {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if closed_any { aux_loader::reset_if_idle(s, tx); }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let _ = closed_any;
    }
}

pub(super) fn cancel_pending_for_server(s: &mut App, server: &ServerKey, _permanent: bool, tx: &mut Tx) {
    let direct_open = core_direct_open_untracked(s);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let _ = tx;
    let (closed_overlay, cancelled_accounts, touched) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        let mut cancelled_accounts = Vec::new();
        let mut removed = false;
        let mut i = 0;
        while i < st.pending.len() {
            if crate::servers::runtime::same_peer_key(st.pending[i].server(), server) {
                removed = true;
                if let Some(PendingConnectAction::ActivateAccount { provider_name, account_label, .. }) = st.pending.remove(i) {
                    cancelled_accounts.push((provider_name, account_label));
                }
            } else {
                i += 1;
            }
        }
        let closed_overlay = match &st.pending_modal {
            PendingModal::Active { which, ctx, .. } if crate::servers::runtime::same_peer_key(&ctx.server, server) => {
                let ov = *which;
                st.pending_modal = PendingModal::None;
                Some(ov)
            }
            _ => None,
        };
        let reset = st.maybe_reset_requested(direct_open);
        (closed_overlay, cancelled_accounts, removed || closed_overlay.is_some() || reset)
    };
    if touched { s.kernel.slots.touch(&CONNECT_SPLIT); }
    if let Some(ov) = closed_overlay {
        AppOverlays::on_overlay_closed(s, ov.overlay_id());
    }
    for (provider_name, account_label) in cancelled_accounts {
        notify_account_switch_cancelled(s, &provider_name, &account_label);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        aux_loader::cancel_for_server(s, server, tx);
        accounts_loader::cancel_for_server(s, server, tx);
        servers::cancel_for_server(s, server);
    }
}

pub(crate) fn dismiss_overlay(s: &mut App, tx: &mut Tx, which: SplitOverlay) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if accounts_loader::try_dismiss_overlay(s, tx, which) { return; }
    if which.is_aux() {
        if let Some(m) = aux_ready_module(s) { (m.dismiss_overlay)(s, tx, which); return; }
    } else if let Some(m) = ready_module(s) {
        (m.dismiss_overlay)(s, tx, which);
        return;
    }
    let cleared = clear_pending_modal_only(s, which);
    let direct = has_direct_open_untracked(s, which);
    if direct { clear_direct_overlay(s, which); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if which.is_aux() && (cleared || direct) { aux_loader::reset_if_idle(s, tx); }
    if cleared || direct {
        tx.instant();
        AppOverlays::on_overlay_closed(s, which.overlay_id());
        if which.is_connect_family() { ConnectHost::auto_focus_composer(s, tx); } else { auto_focus_after_mcp(s, tx); }
    }
}

pub(super) fn key_connect(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(acc) = accounts_loader::ready_module(s) && (acc.key_unpaid)(s, ev, tx) { return true; }
    if let Some(m) = ready_module(s) && (m.key_connect)(s, ev, tx) { return true; }
    if let Some(aux) = aux_ready_module(s) && (aux.key_connect_aux)(s, ev, tx) { return true; }
    if ev.key != Key::Escape { return false; }
    for which in [SplitOverlay::Unpaid, SplitOverlay::UsageLimit, SplitOverlay::Welcome, SplitOverlay::Connect] {
        if is_pending_modal_untracked(s, which) || has_direct_open_untracked(s, which) {
            dismiss_overlay(s, tx, which);
            return true;
        }
    }
    false
}

pub(crate) fn key_mcp(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = aux_ready_module(s) { return (m.key_mcp)(s, ev, tx); }
    if ev.key == Key::Escape {
        for which in [SplitOverlay::McpSignOut, SplitOverlay::McpSignIn, SplitOverlay::Mcp] {
            if is_pending_modal_untracked(s, which) || has_direct_open_untracked(s, which) {
                dismiss_overlay(s, tx, which);
                return true;
            }
        }
    }
    if can_toggle_mcp_shortcut(s) && is_mcp_toggle_bind(ev, tx) {
        toggle_mcp_dialog(s, tx);
        return true;
    }
    false
}

/// Whether `which` is currently open or showing a lazy-loading fallback placeholder.
pub(crate) fn is_overlay_open(s: &App, which: SplitOverlay) -> bool {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if which.is_aux() {
        return (split.aux_split.ready_module().is_none() && split.aux_split.pending_modal_which() == Some(which))
            || has_direct_open(s, which);
    } else if let Some(open) = accounts_loader::overlay_open(s, split, which) { return open; }
    (split.slot.value().is_none() && split.pending_modal.which() == Some(which)) || has_direct_open(s, which)
}

/// Renders a Connect or MCP overlay, showing a themed `oc-2` modal skeleton while its owning
/// `connect`, `connect_aux`, or `connect_accounts` chunk downloads and a retry/reload prompt on failure.
pub(crate) fn render_overlay(s: &App, p: &Pal, cx: &Cx<App>, which: SplitOverlay) -> Vec<El> {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if which.is_aux() {
        if let Some(m) = split.aux_split.ready_module() { return (m.render_overlay)(s, p, cx, which); }
        if split.aux_split.pending_modal_which() != Some(which) && !has_direct_open(s, which) { return Vec::new(); }
        return render_overlay_fallback(s, p, cx, split.aux_split.slot(), which);
    } else if let Some(els) = accounts_loader::render_overlay(s, p, cx, split, which) { return els; }
    if let Some(m) = split.slot.value().copied() {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        if which.is_aux() { return (m.aux.render_overlay)(s, p, cx, which); }
        return (m.render_overlay)(s, p, cx, which);
    }
    if split.pending_modal.which() != Some(which) && !has_direct_open(s, which) { return Vec::new(); }
    render_overlay_fallback(s, p, cx, &split.slot, which)
}

pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let (retry_connect, retry_aux, retry_accounts) = accounts_loader::retry_flags(s);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let retry_connect = true;
    if retry_connect {
        let changed = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
            let prev = st.phase;
            if st.phase != LoadPhase::Ready { st.phase = LoadPhase::Requested; }
            st.slot.retry(tx) || st.phase != prev
        };
        if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
        if ready_module(s).is_some() { poll_connect(s, tx); }
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if retry_aux { aux_loader::retry_load(s, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if retry_accounts { accounts_loader::retry_load(s, tx); }
}
