//! Lazy WebAssembly code-splitting boundary (`#[rune::split("connect")]`) for the Connect provider
//! dialogs, MCP dialogs, and software QR decoder fallback (`rqrr`).
//!
//! Frame-0 picker/catalog hydration (`picker_reads`, `catalog`, `SyncCatalogs`, `PickerRead`),
//! MCP server listing (`McpRequest::ListServers`), and `ConnectServerScreen`'s password/pairing
//! form remain in `main.wasm`. On native desktop and unsplit `-Dev` web builds, [`SplitSlot::load`]
//! resolves synchronously in zero frames.

use std::collections::VecDeque;
use std::sync::OnceLock;

use opencode_feature_connect::{
    Connect, ConnectHost, ConnectJob, ConnectReply, ConnectRequest, Modal, OVERLAY_ID,
    UNPAID_OVERLAY_ID, USAGE_LIMIT_OVERLAY_ID, WELCOME_OVERLAY_ID, activate_account as run_activate_account,
    apply_reply_on as connect_apply_reply_on, catalogs_changed_on, close as connect_close,
    close_detached as connect_close_detached_impl, execute_request as connect_execute_request,
    key as connect_key, open as connect_open, open_accounts as connect_open_accounts,
    unpaid, usage_limit, view as connect_view, welcome,
};
use opencode_feature_mcp::{
    McpHost, McpJob, McpReply, McpRequest, OVERLAY_ID as MCP_OVERLAY_ID,
    SIGN_IN_OVERLAY_ID as MCP_SIGN_IN_OVERLAY_ID,
    apply_reply_on as mcp_apply_reply_on, close_dialog as mcp_close_dialog,
    close_for_server as mcp_close_for_server_impl,
    execute_request as mcp_execute_request, key as mcp_key, open_dialog as mcp_open_dialog,
    sign_in as mcp_sign_in, toggle_dialog as mcp_toggle_dialog, view as mcp_view,
};
use opencode_kernel::{AppEnv, AppOverlays, Slot};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::lazy::LazyView;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Key, KeyEvent, Tx, Waker, el};
use session_view::dialog::DialogSize;
use session_view::palette::Pal;

use super::CONNECT;
use super::fallback;
pub(crate) use super::fallback::reload_browser_page;
pub(crate) use super::jobs::{spawn_connect_job_on, spawn_mcp_job_on};
use crate::mcp::MCP;
use crate::widgets::{self, DialogKind, Fit};
use crate::App;

/// Per-window split slot and pending-action queue for the `connect` Wasm chunk (`0` new `App` fields).
pub(crate) static CONNECT_SPLIT: Slot<ConnectSplit> = Slot::new_untracked_mut();

/// Process-wide loaded vtable for background job closures and `camera.rs` JS frame callbacks.
static LOADED_MODULE: OnceLock<ConnectDialogsModule> = OnceLock::new();

/// Overlays hosted inside the `connect` split chunk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitOverlay {
    Connect,
    Welcome,
    UsageLimit,
    Unpaid,
    Mcp,
    McpSignIn,
}

impl SplitOverlay {
    fn overlay_id(self) -> &'static str {
        match self {
            Self::Connect => OVERLAY_ID,
            Self::Welcome => WELCOME_OVERLAY_ID,
            Self::UsageLimit => USAGE_LIMIT_OVERLAY_ID,
            Self::Unpaid => UNPAID_OVERLAY_ID,
            Self::Mcp => MCP_OVERLAY_ID,
            Self::McpSignIn => MCP_SIGN_IN_OVERLAY_ID,
        }
    }

    fn pending(self) -> PendingModal {
        match self {
            Self::Connect => PendingModal::Connect,
            Self::Welcome => PendingModal::Welcome,
            Self::UsageLimit => PendingModal::UsageLimit,
            Self::Unpaid => PendingModal::Unpaid,
            Self::Mcp => PendingModal::Mcp,
            Self::McpSignIn => PendingModal::None,
        }
    }

    fn is_connect_family(self) -> bool {
        matches!(self, Self::Connect | Self::Welcome | Self::UsageLimit | Self::Unpaid)
    }

    fn dialog_size(self) -> DialogSize {
        match self {
            Self::Connect | Self::Unpaid | Self::Mcp => DialogSize::Large,
            Self::Welcome | Self::UsageLimit | Self::McpSignIn => DialogSize::Normal,
        }
    }

    fn keys(self) -> (&'static str, &'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Connect => ("connect", "connect-dialog", "connect-split-region", "Connect provider", "provider dialog"),
            Self::Welcome => ("chatgpt-welcome", "chatgpt-welcome-dialog", "connect-welcome-split-region", "Welcome", "welcome dialog"),
            Self::UsageLimit => ("chatgpt-usage-limit", "chatgpt-usage-limit-dialog", "connect-limit-split-region", "Usage limit", "usage limit dialog"),
            Self::Unpaid => ("unpaid-models", "unpaid-models-dialog", "connect-unpaid-split-region", "Models", "models dialog"),
            Self::Mcp => ("mcp", "mcp-dialog", "mcp-split-region", "MCP servers", "MCP dialog"),
            Self::McpSignIn => ("mcp-sign-in", "mcp-sign-in-dialog", "mcp-sign-in-split-region", "Sign in", "MCP sign-in dialog"),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PendingModal {
    #[default]
    None,
    Connect,
    Welcome,
    UsageLimit,
    Unpaid,
    Mcp,
}

impl PendingModal {
    fn overlay(self) -> Option<SplitOverlay> {
        match self {
            Self::None => None,
            Self::Connect => Some(SplitOverlay::Connect),
            Self::Welcome => Some(SplitOverlay::Welcome),
            Self::UsageLimit => Some(SplitOverlay::UsageLimit),
            Self::Unpaid => Some(SplitOverlay::Unpaid),
            Self::Mcp => Some(SplitOverlay::Mcp),
        }
    }

    fn is_connect_family(self) -> bool {
        matches!(self, Self::Connect | Self::Welcome | Self::UsageLimit | Self::Unpaid)
    }
}

pub(super) enum PendingConnectAction {
    OpenConnect { provider: Option<String>, from_settings: bool, accounts: bool, server: ServerKey },
    OpenUsageLimit { workspace: bool },
    OpenUnpaid,
    OpenMcp { server: ServerKey },
    ActivateAccount { provider_name: String, account_id: String, account_label: String },
    ConnectJob { server: ServerKey, job: ConnectJob },
    ConnectReply { server: ServerKey, reply: ConnectReply },
    McpJob { server: ServerKey, job: McpJob },
    McpReply { server: ServerKey, reply: McpReply },
    CloseMcpForServer { server: ServerKey, permanent: bool },
}

impl PendingConnectAction {
    fn is_modal_open(&self) -> bool {
        matches!(self, Self::OpenConnect { .. } | Self::OpenUsageLimit { .. } | Self::OpenUnpaid | Self::OpenMcp { .. })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoadPhase {
    #[default]
    Idle,
    Requested,
    Ready,
}

/// `Copy` vtable of plain function pointers returned across the `#[rune::split("connect")]` boundary.
#[derive(Clone, Copy)]
pub(crate) struct ConnectDialogsModule {
    open_connect: fn(&mut App, Option<&str>, bool, &mut Tx),
    open_connect_accounts: fn(&mut App, &str, bool, &mut Tx),
    activate_account: fn(&mut App, &str, &str, &str),
    open_usage_limit: fn(&mut App, bool, &mut Tx) -> bool,
    open_unpaid: fn(&mut App, &mut Tx),
    close_connect_detached: fn(&mut App, &mut Tx),
    key_connect: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    catalogs_changed_on: fn(&mut App, &ServerKey, &mut Tx),
    pub(super) execute_connect_request: fn(&Server, ConnectRequest) -> ConnectReply,
    pub(super) apply_connect_reply_on: fn(&mut App, &ServerKey, ConnectReply, &mut Tx),
    toggle_mcp_dialog: fn(&mut App, &mut Tx),
    open_mcp_dialog: fn(&mut App, &mut Tx),
    close_mcp_for_server: fn(&mut App, &ServerKey, bool, &mut Tx),
    key_mcp: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(super) execute_mcp_request: fn(&Server, McpRequest) -> McpReply,
    pub(super) apply_mcp_reply_on: fn(&mut App, &ServerKey, McpReply, &mut Tx),
    render_overlay: fn(&App, &Pal, &Cx<App>, SplitOverlay) -> Vec<El>,
    dismiss_overlay: fn(&mut App, &mut Tx, SplitOverlay),
    #[cfg(target_arch = "wasm32")]
    decode_qr_rgba: fn(u32, u32, &[u8]) -> Option<String>,
}

/// Per-window loader slot and pending-action queue stored in [`CONNECT_SPLIT`].
pub(crate) struct ConnectSplit {
    slot: SplitSlot<ConnectDialogsModule>,
    pending: VecDeque<PendingConnectAction>,
    pending_modal: PendingModal,
    phase: LoadPhase,
}

impl Default for ConnectSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_connect_dialogs_module),
            pending: VecDeque::new(),
            pending_modal: PendingModal::None,
            phase: LoadPhase::Idle,
        }
    }
}

impl ConnectSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || !self.pending.is_empty() || self.pending_modal != PendingModal::None || self.phase == LoadPhase::Requested
    }
}

#[rune::split("connect")]
pub(crate) async fn load_connect_dialogs_module() -> ConnectDialogsModule {
    ConnectDialogsModule {
        open_connect: |s, provider, from_settings, tx| connect_open(s, provider, from_settings, tx),
        open_connect_accounts: |s, provider, from_settings, tx| connect_open_accounts(s, provider, from_settings, tx),
        activate_account: |s, name, id, label| run_activate_account(s, name, id, label),
        open_usage_limit: |s, workspace, tx| usage_limit::open(s, workspace, tx),
        open_unpaid: |s, tx| unpaid::open(s, tx),
        close_connect_detached: |s, tx| connect_close_detached_impl(s, tx),
        key_connect: |s, ev, tx| connect_key(s, ev, tx),
        catalogs_changed_on: |s, server, tx| catalogs_changed_on(s, server, tx),
        execute_connect_request: connect_execute_request,
        apply_connect_reply_on: |s, server, reply, tx| connect_apply_reply_on(s, server, reply, tx),
        toggle_mcp_dialog: |s, tx| mcp_toggle_dialog(s, tx),
        open_mcp_dialog: |s, tx| {
            let dir = McpHost::active_directory(s);
            mcp_open_dialog(s, dir, None, tx);
        },
        close_mcp_for_server: |s, server, permanent, tx| mcp_close_for_server_impl(s, server, permanent, tx),
        key_mcp: |s, ev, tx| mcp_key(s, ev, tx),
        execute_mcp_request: mcp_execute_request,
        apply_mcp_reply_on: |s, server, reply, tx| mcp_apply_reply_on(s, server, reply, tx),
        render_overlay: render_overlay_impl,
        dismiss_overlay: dismiss_overlay_impl,
        #[cfg(target_arch = "wasm32")]
        decode_qr_rgba: crate::servers::connect_screen::decode_qr_rgba_impl,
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

fn split_needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(ConnectSplit::needs_poll)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() { waker(); }
}

fn has_direct_open(s: &App, which: SplitOverlay) -> bool {
    match which {
        SplitOverlay::Connect => s.kernel.slots.get(&CONNECT).is_open(),
        SplitOverlay::Welcome => s.kernel.slots.get(&CONNECT).is_welcome_open(),
        SplitOverlay::UsageLimit => s.kernel.slots.get(&CONNECT).is_usage_limit_open(),
        SplitOverlay::Unpaid => s.kernel.slots.get(&CONNECT).is_unpaid_open(),
        SplitOverlay::Mcp => s.kernel.slots.get(&MCP).open.is_some(),
        SplitOverlay::McpSignIn => s.kernel.slots.get(&MCP).sign_in.is_some(),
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
    }
}

fn any_direct_open_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_modal_open)
        || s.kernel.slots.try_untracked(&MCP).is_some_and(|m| m.open.is_some() || m.sign_in.is_some())
}

/// True when any Connect or MCP modal is currently showing a lazy-loading placeholder.
pub(crate) fn has_pending_modal(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.pending_modal != PendingModal::None)
}

/// True when a Connect-family modal (Connect/Welcome/UsageLimit/Unpaid) is loading.
pub(crate) fn is_loading_connect_modal(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.pending_modal.is_connect_family())
}

fn begin_pending_modal(s: &mut App, modal: PendingModal, return_focus: Option<String>) {
    let prev = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let prev = st.pending_modal;
        st.pending.retain(|a| !a.is_modal_open());
        st.pending_modal = modal;
        prev
    };
    s.kernel.slots.touch(&CONNECT_SPLIT);
    if prev != modal && let Some(prev_ov) = prev.overlay() {
        AppOverlays::on_overlay_closed(s, prev_ov.overlay_id());
    }
    if let Some(ov) = modal.overlay() {
        AppOverlays::on_overlay_opened(s, ov.overlay_id(), return_focus);
    }
}

fn clear_pending_modal_only(s: &mut App, which: SplitOverlay) -> bool {
    let (cleared, changed) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return false };
        let had_pending = !st.pending.is_empty();
        st.pending.retain(|a| !a.is_modal_open());
        let cleared = st.pending_modal == which.pending() && st.pending_modal != PendingModal::None;
        if cleared { st.pending_modal = PendingModal::None; }
        let reset_phase = st.pending.is_empty() && st.pending_modal == PendingModal::None && st.phase == LoadPhase::Requested;
        if reset_phase { st.phase = LoadPhase::Idle; }
        (cleared, cleared || had_pending != !st.pending.is_empty() || reset_phase)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    cleared
}

fn start_or_enqueue(s: &mut App, action: Option<PendingConnectAction>, mut tx: Option<&mut Tx>) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        if let Some(act) = action { st.pending.push_back(act); }
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        match tx.as_deref_mut() {
            Some(tx) if st.slot.is_idle() => st.slot.load(tx),
            Some(tx) if st.slot.is_failed() => st.slot.retry(tx),
            _ => false,
        }
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { drain_with_opt_tx(s, tx); } else { wake_app(s); }
}

fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    match tx {
        Some(tx) => { poll(s, tx); }
        None => { poll(s, &mut Tx::default()); }
    }
}

/// Polls the `connect` split slot, starts deferred loads with a real `Tx`, and drains queued actions.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let direct_open = any_direct_open_untracked(s);
    if !direct_open && !split_needs_poll(s) {
        return false;
    }
    let (changed, became_ready, module, prev_modal, actions) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        let mut changed = false;
        let want = direct_open || st.pending_modal != PendingModal::None || st.phase == LoadPhase::Requested || !st.pending.is_empty();
        if want && st.slot.is_idle() {
            changed |= st.slot.load(tx);
        }
        changed |= st.slot.poll(tx);
        let module = st.slot.value().copied();
        let became_ready = module.is_some() && st.phase != LoadPhase::Ready;
        if became_ready { st.phase = LoadPhase::Ready; }
        let (prev_modal, actions) = if module.is_some() {
            (std::mem::take(&mut st.pending_modal), st.pending.drain(..).collect::<Vec<_>>())
        } else {
            (PendingModal::None, Vec::new())
        };
        (changed, became_ready, module, prev_modal, actions)
    };
    if changed || became_ready || prev_modal != PendingModal::None {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    let Some(m) = module else { return changed; };
    let _ = LOADED_MODULE.set(m);
    let drained = !actions.is_empty();
    for action in actions {
        match action {
            PendingConnectAction::OpenConnect { provider, from_settings, accounts, .. } => {
                if accounts && let Some(id) = provider.as_deref() {
                    (m.open_connect_accounts)(s, id, from_settings, tx);
                } else {
                    (m.open_connect)(s, provider.as_deref(), from_settings, tx);
                }
            }
            PendingConnectAction::OpenUsageLimit { workspace } => {
                let _ = (m.open_usage_limit)(s, workspace, tx);
            }
            PendingConnectAction::OpenUnpaid => (m.open_unpaid)(s, tx),
            PendingConnectAction::OpenMcp { .. } => (m.open_mcp_dialog)(s, tx),
            PendingConnectAction::ActivateAccount { provider_name, account_id, account_label } => {
                (m.activate_account)(s, &provider_name, &account_id, &account_label);
            }
            PendingConnectAction::ConnectJob { server, job } => spawn_connect_job_on(s, &server, job),
            PendingConnectAction::ConnectReply { server, reply } => (m.apply_connect_reply_on)(s, &server, reply, tx),
            PendingConnectAction::McpJob { server, job } => spawn_mcp_job_on(s, &server, job),
            PendingConnectAction::McpReply { server, reply } => (m.apply_mcp_reply_on)(s, &server, reply, tx),
            PendingConnectAction::CloseMcpForServer { server, permanent } => (m.close_mcp_for_server)(s, &server, permanent, tx),
        }
    }
    if let Some(ov) = prev_modal.overlay() && !has_direct_open_untracked(s, ov) {
        AppOverlays::on_overlay_closed(s, ov.overlay_id());
    }
    changed || became_ready || drained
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
    begin_pending_modal(s, PendingModal::Connect, return_focus);
    start_or_enqueue(
        s,
        Some(PendingConnectAction::OpenConnect {
            provider: provider.map(str::to_owned),
            from_settings,
            accounts,
            server,
        }),
        Some(tx),
    );
}

pub(super) fn activate_account(s: &mut App, provider_name: &str, account_id: &str, account_label: &str) {
    if let Some(m) = ready_module(s) {
        (m.activate_account)(s, provider_name, account_id, account_label);
        return;
    }
    start_or_enqueue(
        s,
        Some(PendingConnectAction::ActivateAccount {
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
    begin_pending_modal(s, PendingModal::Unpaid, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenUnpaid), Some(tx));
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
    begin_pending_modal(s, PendingModal::UsageLimit, None);
    start_or_enqueue(s, Some(PendingConnectAction::OpenUsageLimit { workspace }), None);
    true
}

pub(crate) fn toggle_mcp_dialog(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.toggle_mcp_dialog)(s, tx);
        return;
    }
    if s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.pending_modal == PendingModal::Mcp) {
        dismiss_overlay(s, tx, SplitOverlay::Mcp);
        return;
    }
    if has_direct_open_untracked(s, SplitOverlay::Mcp) {
        dismiss_overlay(s, tx, SplitOverlay::Mcp);
        return;
    }
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    McpHost::before_dialog_open(s);
    let server = McpHost::active_server(s);
    begin_pending_modal(s, PendingModal::Mcp, return_focus);
    start_or_enqueue(s, Some(PendingConnectAction::OpenMcp { server }), Some(tx));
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
    let (close_open, close_sign_in) = s.kernel.slots.try_untracked(&MCP).map_or((false, false), |mcp| {
        (
            permanent && mcp.open.as_ref().is_some_and(|o| crate::servers::runtime::same_peer_key(&o.server, server)),
            mcp.sign_in.as_ref().is_some_and(|x| crate::servers::runtime::same_peer_key(&x.server, server)),
        )
    });
    if close_open {
        s.kernel.slots.get_mut(&MCP).open = None;
        AppOverlays::on_overlay_closed(s, MCP_OVERLAY_ID);
        McpHost::auto_focus_composer(s, tx);
    }
    if close_sign_in {
        start_or_enqueue(
            s,
            Some(PendingConnectAction::CloseMcpForServer { server: server.clone(), permanent }),
            None,
        );
    }
}

pub(super) fn cancel_pending_for_server(s: &mut App, server: &ServerKey, permanent: bool, _tx: &mut Tx) {
    let (close_connect, close_mcp) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        let mut close_connect = false;
        let mut close_mcp = false;
        st.pending.retain(|act| match act {
            PendingConnectAction::OpenConnect { server: srv, .. }
                if crate::servers::runtime::same_peer_key(srv, server) =>
            {
                close_connect = true;
                false
            }
            PendingConnectAction::OpenMcp { server: srv }
                if permanent && crate::servers::runtime::same_peer_key(srv, server) =>
            {
                close_mcp = true;
                false
            }
            _ => true,
        });
        if close_connect && st.pending_modal == PendingModal::Connect { st.pending_modal = PendingModal::None; }
        if close_mcp && st.pending_modal == PendingModal::Mcp { st.pending_modal = PendingModal::None; }
        if st.pending.is_empty() && st.pending_modal == PendingModal::None && st.phase == LoadPhase::Requested {
            st.phase = LoadPhase::Idle;
        }
        (close_connect, close_mcp)
    };
    if close_connect || close_mcp {
        s.kernel.slots.touch(&CONNECT_SPLIT);
    }
    if close_connect { AppOverlays::on_overlay_closed(s, OVERLAY_ID); }
    if close_mcp { AppOverlays::on_overlay_closed(s, MCP_OVERLAY_ID); }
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
        }
    }
    if cleared || direct {
        tx.instant();
        AppOverlays::on_overlay_closed(s, which.overlay_id());
        if which.is_connect_family() {
            ConnectHost::auto_focus_composer(s, tx);
        } else {
            McpHost::auto_focus_composer(s, tx);
        }
    }
}

pub(super) fn key_connect(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) {
        return (m.key_connect)(s, ev, tx);
    }
    if ev.key != Key::Escape { return false; }
    let pending = s.kernel.slots.try_untracked(&CONNECT_SPLIT).map_or(PendingModal::None, |st| st.pending_modal);
    for which in [SplitOverlay::Unpaid, SplitOverlay::UsageLimit, SplitOverlay::Welcome, SplitOverlay::Connect] {
        if pending == which.pending() || has_direct_open_untracked(s, which) {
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
        for which in [SplitOverlay::McpSignIn, SplitOverlay::Mcp] {
            let is_pending = s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.pending_modal == which.pending() && which != SplitOverlay::McpSignIn);
            if is_pending || has_direct_open_untracked(s, which) {
                dismiss_overlay(s, tx, which);
                return true;
            }
        }
    }
    if McpHost::can_toggle_shortcut(s) && McpHost::is_toggle_bind(s, ev, tx) {
        toggle_mcp_dialog(s, tx);
        return true;
    }
    false
}

/// Starts loading the `connect` chunk so the pure-Rust `rqrr` QR decoder fallback becomes ready
/// when the browser lacks native `BarcodeDetector` support.
#[cfg(target_arch = "wasm32")]
pub(crate) fn request_qr_decoder(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_some() || LOADED_MODULE.get().is_some() { return; }
    start_or_enqueue(s, None, Some(tx));
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn qr_decoder_ready() -> bool {
    LOADED_MODULE.get().is_some()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn decode_qr_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    (LOADED_MODULE.get()?.decode_qr_rgba)(width, height, rgba)
}

/// Renders a Connect or MCP overlay through [`LazyView`], showing a themed `oc-2` modal skeleton
/// while the `connect` chunk downloads and a reload or retry prompt on failure.
pub(crate) fn render_overlay(s: &App, p: &Pal, cx: &Cx<App>, which: SplitOverlay) -> Vec<El> {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    if let Some(m) = split.slot.value().copied() {
        return (m.render_overlay)(s, p, cx, which);
    }
    let is_pending = split.pending_modal == which.pending() && split.pending_modal != PendingModal::None;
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
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        st.slot.retry(tx)
    };
    if changed { s.kernel.slots.touch(&CONNECT_SPLIT); }
    if ready_module(s).is_some() { poll(s, tx); }
}

