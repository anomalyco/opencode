//! Lazy WebAssembly code-splitting boundary (`#[rune::split("connect")]`) for the Connect provider
//! dialogs, MCP dialogs, server management modals (`dialog`, `remove`),
//! and the full-window `connect_screen` (plus pairing redemption and camera QR scanner; the
//! `rqrr` software QR decoder lives in its own `#[rune::split("connect_qr")]` chunk via `super::qr`).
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
pub(crate) mod servers;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod views;

use std::collections::VecDeque;
use std::sync::OnceLock;
use opencode_feature_connect::{
    Connect, ConnectHost, ConnectReply, ConnectRequest, Modal, OVERLAY_ID,
    activate_account as run_activate_account, apply_reply_on as connect_apply_reply_on,
    catalogs_changed_on, close as connect_close, close_detached as connect_close_detached_impl,
    execute_request as connect_execute_request, key as connect_key, open as connect_open,
    open_accounts as connect_open_accounts, unpaid, usage_limit, view as connect_view, welcome,
};
use opencode_feature_mcp::{
    McpReply, McpRequest, OVERLAY_ID as MCP_OVERLAY_ID, SIGN_OUT_OVERLAY_ID as MCP_SIGN_OUT_OVERLAY_ID,
    apply_reply_on as mcp_apply_reply_on, close_dialog as mcp_close_dialog, close_sign_out as mcp_close_sign_out,
    close_for_server as mcp_close_for_server_impl, execute_request as mcp_execute_request,
    key as mcp_key, open_dialog as mcp_open_dialog, sign_in as mcp_sign_in,
    toggle_dialog as mcp_toggle_dialog, view as mcp_view,
};
use opencode_kernel::{AppEnv, AppOverlays, Slot};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyState, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Cx, El, Key, KeyEvent, Tx, Waker, el};
use session_view::palette::Pal;

use super::CONNECT;
use super::fallback;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use super::fallback::reload_browser_page;
pub(crate) use super::jobs::{spawn_connect_job_on, spawn_mcp_job_on};
pub(crate) use super::pending::SplitOverlay;
use super::pending::{
    ActionContext, LoadPhase, PendingConnectAction, PendingModal,
    drain_nonmodal, notify_account_switch_cancelled, replay_actions, settle_failed_nonmodal,
};
use crate::App;
use crate::mcp::{
    MCP, active_mcp_server, auto_focus_after_mcp, before_mcp_dialog_open, can_toggle_mcp_shortcut,
    is_mcp_toggle_bind,
};
use crate::widgets::{self, DialogKind, Fit};

/// Per-window split slot and pending-action queue for the `connect` Wasm chunk (`0` new `App` fields).
pub(crate) static CONNECT_SPLIT: Slot<ConnectSplit> = Slot::new_untracked_mut();

/// Process-wide loaded vtable for background job closures and detached scanner teardown.
static LOADED_MODULE: OnceLock<ConnectDialogsModule> = OnceLock::new();

/// `Copy` vtable of plain function pointers returned across the `#[rune::split("connect")]` boundary.
#[derive(Clone, Copy)]
pub(crate) struct ConnectDialogsModule {
    pub(super) open_connect: fn(&mut App, Option<&str>, bool, &mut Tx),
    pub(super) open_connect_accounts: fn(&mut App, &str, bool, &mut Tx),
    pub(super) activate_account: fn(&mut App, &str, &str, &str),
    pub(super) open_usage_limit: fn(&mut App, bool, &mut Tx) -> bool,
    pub(super) open_unpaid: fn(&mut App, &mut Tx),
    close_connect_detached: fn(&mut App, &mut Tx),
    key_connect: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    catalogs_changed_on: fn(&mut App, &ServerKey, &mut Tx),
    pub(super) execute_connect_request: fn(&Server, ConnectRequest) -> opencode_kit::async_task::BoxFuture<'_, ConnectReply>,
    pub(super) apply_connect_reply_on: fn(&mut App, &ServerKey, ConnectReply, &mut Tx),
    toggle_mcp_dialog: fn(&mut App, &mut Tx),
    pub(super) open_mcp_dialog: fn(&mut App, &mut Tx),
    pub(super) close_mcp_for_server: fn(&mut App, &ServerKey, bool, &mut Tx),
    key_mcp: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(super) execute_mcp_request: fn(&Server, McpRequest) -> opencode_kit::async_task::BoxFuture<'_, McpReply>,
    pub(super) apply_mcp_reply_on: fn(&mut App, &ServerKey, McpReply, &mut Tx),
    render_overlay: fn(&App, &Pal, &Cx<App>, SplitOverlay) -> Vec<El>,
    dismiss_overlay: fn(&mut App, &mut Tx, SplitOverlay),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    servers: servers::ServerSplitVtable,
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
    servers: servers::PendingServers,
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
            servers: servers::PendingServers::default(),
        }
    }
}

impl ConnectSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        rune::split::set_stale_build_waker(waker.clone());
        #[cfg(target_arch = "wasm32")]
        self.qr.set_waker(waker.clone());
        self.slot.set_waker(waker);
    }

    fn has_pending_servers(&self) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { self.servers.needs_poll() }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { false }
    }

    fn needs_poll(&self) -> bool {
        self.slot.is_loading()
            || self.slot.is_waiting_retry()
            || self.phase == LoadPhase::Requested
            || !self.pending_modal.is_none()
            || self.has_pending_servers()
    }

    pub(super) fn maybe_reset_requested(&mut self, direct_open: bool) -> bool {
        if self.phase == LoadPhase::Requested
            && self.pending.is_empty()
            && self.pending_modal.is_none()
            && !self.has_pending_servers()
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
    use opencode_feature_mcp::McpHost;

    ConnectDialogsModule {
        open_connect: |s, provider, from_settings, tx| connect_open(s, provider, from_settings, tx),
        open_connect_accounts: |s, provider, from_settings, tx| connect_open_accounts(s, provider, from_settings, tx),
        activate_account: |s, name, id, label| run_activate_account(s, name, id, label),
        open_usage_limit: |s, workspace, tx| usage_limit::open(s, workspace, tx),
        open_unpaid: |s, tx| unpaid::open(s, tx),
        close_connect_detached: |s, tx| connect_close_detached_impl(s, tx),
        key_connect: |s, ev, tx| connect_key(s, ev, tx),
        catalogs_changed_on: |s, server, tx| catalogs_changed_on(s, server, tx),
        execute_connect_request: |srv, req| Box::pin(connect_execute_request(srv, req)),
        apply_connect_reply_on: |s, server, reply, tx| connect_apply_reply_on(s, server, reply, tx),
        toggle_mcp_dialog: |s, tx| mcp_toggle_dialog(s, tx),
        open_mcp_dialog: |s, tx| {
            let dir = McpHost::active_directory(s);
            mcp_open_dialog(s, dir, None, tx);
        },
        close_mcp_for_server: |s, server, permanent, tx| mcp_close_for_server_impl(s, server, permanent, tx),
        key_mcp: |s, ev, tx| mcp_key(s, ev, tx),
        execute_mcp_request: |srv, req| Box::pin(mcp_execute_request(srv, req)),
        apply_mcp_reply_on: |s, server, reply, tx| mcp_apply_reply_on(s, server, reply, tx),
        render_overlay: render_overlay_impl,
        dismiss_overlay: dismiss_overlay_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        servers: servers::build_vtable(),
    }
}

fn render_overlay_impl(s: &App, p: &Pal, cx: &Cx<App>, which: SplitOverlay) -> Vec<El> {
    match which {
        SplitOverlay::Connect => connect_view::layer(s, p, cx),
        SplitOverlay::Welcome => welcome::layer(s, p, cx),
        SplitOverlay::UsageLimit => usage_limit::layer(s, p, cx),
        SplitOverlay::Unpaid => unpaid::layer(s, p, cx),
        SplitOverlay::Mcp => mcp_view::layer(s, p, cx),
        SplitOverlay::McpSignIn => mcp_sign_in::layer(s, p, cx),
        SplitOverlay::McpSignOut => mcp_view::sign_out_layer(s, p, cx),
    }
}

fn dismiss_overlay_impl(s: &mut App, tx: &mut Tx, which: SplitOverlay) {
    match which {
        SplitOverlay::Connect => connect_close(s, tx),
        SplitOverlay::Welcome => welcome::close(s, tx),
        SplitOverlay::UsageLimit => usage_limit::close(s, tx),
        SplitOverlay::Unpaid => unpaid::close(s, tx),
        SplitOverlay::Mcp => mcp_close_dialog(s, tx),
        SplitOverlay::McpSignIn => mcp_sign_in::close(s, tx),
        SplitOverlay::McpSignOut => mcp_close_sign_out(s, tx),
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

pub(super) fn enqueue_deferred(s: &mut App, action: PendingConnectAction) {
    start_or_enqueue(s, Some(action), None);
}

fn connect_needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(ConnectSplit::needs_poll)
}

fn split_needs_poll(s: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    let qr_pending = super::qr::needs_poll(s);
    #[cfg(not(target_arch = "wasm32"))]
    let qr_pending = false;
    connect_needs_poll(s) || qr_pending
}

#[inline]
pub(crate) fn is_idle(s: &App) -> bool {
    !any_direct_open_untracked(s) && !split_needs_poll(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() { waker(); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn notify_qr_decoder_failed(s: &mut App, scan_gen: u64, stale: bool, tx: &mut Tx) -> bool {
    let Some(m) = ready_or_loaded(s) else { return false };
    (m.servers.on_qr_decoder_failed)(s, scan_gen, stale, tx);
    true
}

fn has_direct_open(s: &App, which: SplitOverlay) -> bool {
    match which {
        SplitOverlay::Connect => s.kernel.slots.get(&CONNECT).is_open(),
        SplitOverlay::Welcome => s.kernel.slots.get(&CONNECT).is_welcome_open(),
        SplitOverlay::UsageLimit => s.kernel.slots.get(&CONNECT).is_usage_limit_open(),
        SplitOverlay::Unpaid => s.kernel.slots.get(&CONNECT).is_unpaid_open(),
        SplitOverlay::Mcp => s.kernel.slots.get(&MCP).open.is_some(),
        SplitOverlay::McpSignIn => s.kernel.slots.get(&MCP).sign_in.is_some(),
        SplitOverlay::McpSignOut => s.kernel.slots.get(&MCP).sign_out.is_some(),
    }
}

fn has_direct_open_untracked(s: &App, which: SplitOverlay) -> bool {
    match which {
        SplitOverlay::Connect => s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_open),
        SplitOverlay::Welcome => s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_welcome_open),
        SplitOverlay::UsageLimit => s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_usage_limit_open),
        SplitOverlay::Unpaid => s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_unpaid_open),
        SplitOverlay::Mcp => s.kernel.slots.try_untracked(&MCP).is_some_and(|m| m.open.is_some()),
        SplitOverlay::McpSignIn => s.kernel.slots.try_untracked(&MCP).is_some_and(|m| m.sign_in.is_some()),
        SplitOverlay::McpSignOut => s.kernel.slots.try_untracked(&MCP).is_some_and(|m| m.sign_out.is_some()),
    }
}

pub(super) fn any_direct_open_untracked(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let server_open = servers::any_direct_open_untracked(s);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let server_open = false;
    server_open
        || s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_modal_open)
        || s.kernel.slots.try_untracked(&MCP).is_some_and(|m| m.open.is_some() || m.sign_in.is_some() || m.sign_out.is_some())
}

/// True when any Connect, MCP, or server modal is currently showing a lazy-loading placeholder.
pub(crate) fn has_pending_modal(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let server_modal = st.servers.has_pending_modal();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let server_modal = false;
        !st.pending_modal.is_none() || server_modal
    })
}

/// True when a Connect-family modal (Connect/Welcome/UsageLimit/Unpaid) is loading.
pub(crate) fn is_loading_connect_modal(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.pending_modal.is_connect_family())
}

fn begin_pending_modal(s: &mut App, which: SplitOverlay, ctx: ActionContext, from_settings: bool, return_focus: Option<String>) {
    let prev = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let prev = st.pending_modal.which();
        st.pending.retain(|a| {
            let ov = a.modal_overlay();
            ov != Some(which) && (prev.is_none() || ov != prev)
        });
        st.pending_modal = PendingModal::Active { which, ctx, from_settings };
        prev
    };
    s.kernel.slots.touch(&CONNECT_SPLIT);
    if let Some(prev_ov) = prev && prev_ov != which {
        AppOverlays::on_overlay_closed(s, prev_ov.overlay_id());
    }
    AppOverlays::on_overlay_opened(s, which.overlay_id(), return_focus);
}

fn clear_pending_modal_only(s: &mut App, which: SplitOverlay) -> bool {
    let direct_open = any_direct_open_untracked(s);
    let (cleared, changed) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return false };
        let before = st.pending.len();
        st.pending.retain(|a| a.modal_overlay() != Some(which));
        let removed_action = st.pending.len() != before;
        let cleared = st.pending_modal.which() == Some(which);
        if cleared { st.pending_modal = PendingModal::None; }
        let reset_phase = st.maybe_reset_requested(direct_open);
        (cleared, cleared || removed_action || reset_phase)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    cleared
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

/// Polls the `connect` and `connect_qr` split slots without short-circuiting either, cancels
/// navigated-away modals, retries fresh requests, settles terminal failures for nonmodal actions,
/// and drains queued actions once ready.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let connect_changed = poll_connect(s, tx);
    #[cfg(target_arch = "wasm32")]
    let qr_changed = super::qr::poll(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let qr_changed = false;
    connect_changed || qr_changed
}

fn poll_connect(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = any_direct_open_untracked(s);
    if !direct_open && !connect_needs_poll(s) {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let server_pruned = servers::prune_invalid(s, direct_open);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let server_pruned = false;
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
        PollOutcome::Pending => touched || server_pruned,
        PollOutcome::Failed { stale, nonmodal } => {
            let had_nonmodal = !nonmodal.is_empty();
            if had_nonmodal { settle_failed_nonmodal(s, nonmodal, stale, tx); }
            touched || server_pruned || had_nonmodal
        }
        PollOutcome::Ready { module: m, prev_modal, actions } => {
            let _ = LOADED_MODULE.set(m);
            let drained = !actions.is_empty();
            replay_actions(s, m, actions, tx);
            if let Some(ov) = prev_modal && !has_direct_open_untracked(s, ov) {
                AppOverlays::on_overlay_closed(s, ov.overlay_id());
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let server_drained = servers::drain_ready(s, m, tx);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            let server_drained = false;
            touched || server_pruned || drained || server_drained
        }
    }
}

pub(super) fn open_connect(s: &mut App, provider: Option<&str>, from_settings: bool, accounts: bool, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        if accounts && let Some(id) = provider {
            (m.open_connect_accounts)(s, id, from_settings, tx);
        } else {
            (m.open_connect)(s, provider, from_settings, tx);
        }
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

pub(super) fn activate_account(s: &mut App, provider_name: &str, account_id: &str, account_label: &str) {
    if let Some(m) = ready_module(s) {
        (m.activate_account)(s, provider_name, account_id, account_label);
        return;
    }
    let server = ConnectHost::server_key(s);
    let ctx = ActionContext::capture(s, server);
    start_or_enqueue(
        s,
        Some(PendingConnectAction::ActivateAccount {
            ctx,
            provider_name: provider_name.to_owned(),
            account_id: account_id.to_owned(),
            account_label: account_label.to_owned(),
        }),
        None,
    );
}

pub(crate) fn open_unpaid(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.open_unpaid)(s, tx);
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    ConnectHost::before_dialog_open(s);
    let server = ConnectHost::server_key(s);
    let ctx = ActionContext::capture(s, server);
    begin_pending_modal(s, SplitOverlay::Unpaid, ctx.clone(), false, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenUnpaid { ctx }), Some(tx));
}

pub(super) fn open_usage_limit_deferred(s: &mut App, workspace: bool) -> bool {
    if let Some(m) = ready_module(s) {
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
    start_or_enqueue(s, Some(PendingConnectAction::OpenUsageLimit { ctx, workspace }), None);
    true
}

pub(crate) fn toggle_mcp_dialog(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.toggle_mcp_dialog)(s, tx);
        return;
    }
    if s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.pending_modal.which() == Some(SplitOverlay::Mcp))
        || has_direct_open_untracked(s, SplitOverlay::Mcp)
    {
        dismiss_overlay(s, tx, SplitOverlay::Mcp);
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    before_mcp_dialog_open(s);
    let server = active_mcp_server(s);
    let ctx = ActionContext::capture(s, server);
    begin_pending_modal(s, SplitOverlay::Mcp, ctx.clone(), false, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenMcp { ctx }), Some(tx));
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
    if let Some(m) = ready_module(s) {
        (m.close_mcp_for_server)(s, server, permanent, tx);
        return;
    }
    let (close_open, close_sign_in, close_confirm) = s.kernel.slots.try_untracked(&MCP).map_or((false, false, false), |mcp| {
        (
            permanent && mcp.open.as_ref().is_some_and(|o| crate::servers::runtime::same_peer_key(&o.server, server)),
            mcp.sign_in.as_ref().is_some_and(|x| crate::servers::runtime::same_peer_key(&x.server, server)),
            mcp.sign_out.as_ref().is_some_and(|x| crate::servers::runtime::same_peer_key(&x.server, server)),
        )
    });
    if close_confirm {
        s.kernel.slots.get_mut(&MCP).sign_out = None;
        AppOverlays::on_overlay_closed(s, MCP_SIGN_OUT_OVERLAY_ID);
    }
    if close_open {
        s.kernel.slots.get_mut(&MCP).open = None;
        AppOverlays::on_overlay_closed(s, MCP_OVERLAY_ID);
    }
    if close_confirm || close_open {
        auto_focus_after_mcp(s, tx);
    }
    if close_sign_in {
        start_or_enqueue(
            s,
            Some(PendingConnectAction::CloseMcpForServer { server: server.clone(), permanent }),
            None,
        );
    }
}

pub(super) fn cancel_pending_for_server(s: &mut App, server: &ServerKey, _permanent: bool, _tx: &mut Tx) {
    let direct_open = any_direct_open_untracked(s);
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
    servers::cancel_for_server(s, server);
}

pub(crate) fn dismiss_overlay(s: &mut App, tx: &mut Tx, which: SplitOverlay) {
    if let Some(m) = ready_module(s) {
        (m.dismiss_overlay)(s, tx, which);
        return;
    }
    let cleared = clear_pending_modal_only(s, which);
    let direct = has_direct_open_untracked(s, which);
    if direct {
        match which {
            SplitOverlay::Connect | SplitOverlay::Welcome | SplitOverlay::UsageLimit | SplitOverlay::Unpaid => {
                s.kernel.slots.get_mut(&CONNECT).modal = Modal::Closed;
            }
            SplitOverlay::Mcp => s.kernel.slots.get_mut(&MCP).open = None,
            SplitOverlay::McpSignIn => s.kernel.slots.get_mut(&MCP).sign_in = None,
            SplitOverlay::McpSignOut => s.kernel.slots.get_mut(&MCP).sign_out = None,
        }
    }
    if cleared || direct {
        tx.instant();
        AppOverlays::on_overlay_closed(s, which.overlay_id());
        if which.is_connect_family() {
            ConnectHost::auto_focus_composer(s, tx);
        } else {
            auto_focus_after_mcp(s, tx);
        }
    }
}

pub(super) fn key_connect(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) {
        return (m.key_connect)(s, ev, tx);
    }
    if ev.key != Key::Escape { return false; }
    let pending = s.kernel.slots.try_untracked(&CONNECT_SPLIT).and_then(|st| st.pending_modal.which());
    for which in [SplitOverlay::Unpaid, SplitOverlay::UsageLimit, SplitOverlay::Welcome, SplitOverlay::Connect] {
        if pending == Some(which) || has_direct_open_untracked(s, which) {
            dismiss_overlay(s, tx, which);
            return true;
        }
    }
    false
}

pub(crate) fn key_mcp(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) {
        return (m.key_mcp)(s, ev, tx);
    }
    if ev.key == Key::Escape {
        let pending = s.kernel.slots.try_untracked(&CONNECT_SPLIT).and_then(|st| st.pending_modal.which());
        for which in [SplitOverlay::McpSignOut, SplitOverlay::McpSignIn, SplitOverlay::Mcp] {
            if pending == Some(which) || has_direct_open_untracked(s, which) {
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
    if split.slot.value().is_some() {
        has_direct_open(s, which)
    } else {
        split.pending_modal.which() == Some(which) || has_direct_open(s, which)
    }
}

/// Renders a Connect or MCP overlay through [`LazyView`], showing a themed `oc-2` modal skeleton
/// while the `connect` chunk downloads and a reload or retry prompt on failure.
pub(crate) fn render_overlay(s: &App, p: &Pal, cx: &Cx<App>, which: SplitOverlay) -> Vec<El> {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    if let Some(m) = split.slot.value().copied() {
        return (m.render_overlay)(s, p, cx, which);
    }
    let is_pending = split.pending_modal.which() == Some(which);
    if !is_pending && !has_direct_open(s, which) {
        return Vec::new();
    }
    let (modal_key, card_key, region_key, title, noun) = which.keys();
    let size = which.dialog_size();
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = LazyView::new(&split.slot)
        .region(region_key, title)
        .placeholder(|| fallback::dialog_skeleton(p, size))
        .failed(|err| fallback::dialog_failed(p, which, noun, err))
        .ready(|_| el())
        .finish()
        .w_full();
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key(card_key)
        .child(body)
        .modal_tx(true, move |s: &mut App, tx| dismiss_overlay(s, tx, which));
    widgets::sized_modal(modal_key, p, size, Fit::Content, win, card)
}

pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let prev = st.phase;
        if st.phase != LoadPhase::Ready { st.phase = LoadPhase::Requested; }
        st.slot.retry(tx) || st.phase != prev
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    if ready_module(s).is_some() { poll_connect(s, tx); }
}
