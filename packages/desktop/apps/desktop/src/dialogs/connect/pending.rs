//! Originating-context capture, per-overlay pending modal tracking, and terminal failure
//! settlement for deferred actions waiting on the lazy `connect` Wasm chunk.

use std::collections::{HashSet, VecDeque};
use std::sync::Weak;

use opencode_feature_connect::{
    ConnectHost, ConnectJob, ConnectReply, ConnectRequest, OVERLAY_ID, UNPAID_OVERLAY_ID,
    USAGE_LIMIT_OVERLAY_ID, WELCOME_OVERLAY_ID,
};
use opencode_feature_mcp::{
    McpJob, McpReply, McpRequest, OVERLAY_ID as MCP_OVERLAY_ID,
    SIGN_IN_OVERLAY_ID as MCP_SIGN_IN_OVERLAY_ID, SIGN_OUT_OVERLAY_ID as MCP_SIGN_OUT_OVERLAY_ID, Toggle,
};
use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use session_view::dialog::DialogSize;

use super::jobs::{spawn_connect_job_on, spawn_mcp_job_on};
use super::split::{ConnectAuxModule, ConnectDialogsModule};
use crate::mcp::{MCP, active_mcp_directory, active_mcp_server};
use crate::{App, Route};

/// Overlays hosted inside the `connect` split chunk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitOverlay {
    Connect,
    Welcome,
    UsageLimit,
    Unpaid,
    Mcp,
    McpSignIn,
    McpSignOut,
}

impl SplitOverlay {
    pub(super) fn overlay_id(self) -> &'static str {
        match self {
            Self::Connect => OVERLAY_ID,
            Self::Welcome => WELCOME_OVERLAY_ID,
            Self::UsageLimit => USAGE_LIMIT_OVERLAY_ID,
            Self::Unpaid => UNPAID_OVERLAY_ID,
            Self::Mcp => MCP_OVERLAY_ID,
            Self::McpSignIn => MCP_SIGN_IN_OVERLAY_ID,
            Self::McpSignOut => MCP_SIGN_OUT_OVERLAY_ID,
        }
    }

    pub(super) fn is_connect_family(self) -> bool {
        matches!(self, Self::Connect | Self::Welcome | Self::UsageLimit | Self::Unpaid)
    }

    pub(super) fn is_aux(self) -> bool {
        matches!(self, Self::Welcome | Self::UsageLimit | Self::Mcp | Self::McpSignIn | Self::McpSignOut)
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) fn is_accounts(self) -> bool {
        matches!(self, Self::Unpaid)
    }

    pub(super) fn dialog_size(self) -> DialogSize {
        match self {
            Self::Connect | Self::Unpaid | Self::Mcp => DialogSize::Large,
            Self::Welcome | Self::UsageLimit | Self::McpSignIn | Self::McpSignOut => DialogSize::Normal,
        }
    }

    pub(super) fn keys(self) -> (&'static str, &'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Connect => ("connect", "connect-dialog", "connect-split-region", "Connect provider", "provider dialog"),
            Self::Welcome => ("chatgpt-welcome", "chatgpt-welcome-dialog", "connect-welcome-split-region", "Welcome", "welcome dialog"),
            Self::UsageLimit => ("chatgpt-usage-limit", "chatgpt-usage-limit-dialog", "connect-limit-split-region", "Usage limit", "usage limit dialog"),
            Self::Unpaid => ("unpaid-models", "unpaid-models-dialog", "connect-unpaid-split-region", "Models", "models dialog"),
            Self::Mcp => ("mcp", "mcp-dialog", "mcp-split-region", "MCP servers", "MCP dialog"),
            Self::McpSignIn => ("mcp-sign-in", "mcp-sign-in-dialog", "mcp-sign-in-split-region", "Sign in", "MCP sign-in dialog"),
            Self::McpSignOut => ("mcp-sign-out", "mcp-sign-out-dialog", "mcp-sign-out-split-region", "Sign out", "MCP sign-out dialog"),
        }
    }
}

/// Snapshot of the originating window/server/session context when a deferred action was queued.
/// Validated before replay so switching servers, directories, routes, tabs, or replacing a server
/// connection never opens a dialog or mutates state in the wrong context.
#[derive(Clone)]
pub(super) struct ActionContext {
    pub(super) server: ServerKey,
    pub(super) agent_dir: Option<String>,
    pub(super) active_dir: String,
    pub(super) mcp_dir: String,
    pub(super) route: Route,
    pub(super) settings_open: bool,
    pub(super) server_token: Option<Weak<()>>,
}

impl ActionContext {
    pub(super) fn capture(s: &mut App, server: ServerKey) -> Self {
        let agent_dir = ConnectHost::agent_directory(s).filter(|d| !d.is_empty());
        let active_dir = ConnectHost::active_directory(s);
        let mcp_dir = active_mcp_directory(s);
        let route = rune::Tracked::untracked(&s.route).clone();
        let settings_open = s.settings_open();
        let server_token = capture_server_token(s, &server);
        Self { server, agent_dir, active_dir, mcp_dir, route, settings_open, server_token }
    }

    pub(super) fn token_alive(&self) -> bool {
        self.server_token.as_ref().is_none_or(|t| t.strong_count() > 0)
    }

    pub(super) fn matches_account_switch(&self, s: &App) -> bool {
        let cur_server = ConnectHost::server_key(s);
        let cur_agent_dir = ConnectHost::agent_directory(s).filter(|d| !d.is_empty());
        crate::servers::runtime::same_peer_key(&self.server, &cur_server)
            && self.agent_dir == cur_agent_dir
            && self.token_alive()
    }

    pub(super) fn matches_dialog(&self, s: &App, which: SplitOverlay, from_settings: bool) -> bool {
        if !self.token_alive()
            || s.settings_open() != self.settings_open
            || *rune::Tracked::untracked(&s.route) != self.route
        {
            return false;
        }
        match which {
            SplitOverlay::Connect => {
                let cur_server = ConnectHost::server_key(s);
                if !crate::servers::runtime::same_peer_key(&self.server, &cur_server) {
                    return false;
                }
                from_settings
                    || (ConnectHost::agent_directory(s).filter(|d| !d.is_empty()) == self.agent_dir
                        && ConnectHost::active_directory(s) == self.active_dir)
            }
            SplitOverlay::Mcp | SplitOverlay::McpSignIn | SplitOverlay::McpSignOut => {
                let cur_server = active_mcp_server(s);
                crate::servers::runtime::same_peer_key(&self.server, &cur_server)
                    && active_mcp_directory(s) == self.mcp_dir
            }
            SplitOverlay::Welcome | SplitOverlay::UsageLimit | SplitOverlay::Unpaid => {
                let cur_server = ConnectHost::server_key(s);
                crate::servers::runtime::same_peer_key(&self.server, &cur_server)
                    && ConnectHost::agent_directory(s).filter(|d| !d.is_empty()) == self.agent_dir
                    && ConnectHost::active_directory(s) == self.active_dir
            }
        }
    }
}

pub(super) fn capture_server_token(s: &mut App, server: &ServerKey) -> Option<Weak<()>> {
    crate::servers::runtime::with_server_no_snap(s, server, |s| s.server_jobs_token())
}

pub(super) fn token_is_alive(token: &Option<Weak<()>>) -> bool {
    token.as_ref().is_none_or(|t| t.strong_count() > 0)
}

/// Explicit placeholder modal currently displayed while the `connect` chunk loads.
#[derive(Clone, Default)]
pub(super) enum PendingModal {
    #[default]
    None,
    Active { which: SplitOverlay, ctx: ActionContext, from_settings: bool },
}

impl PendingModal {
    pub(super) fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub(super) fn which(&self) -> Option<SplitOverlay> {
        match self {
            Self::None => None,
            Self::Active { which, .. } => Some(*which),
        }
    }

    pub(super) fn is_connect_family(&self) -> bool {
        self.which().is_some_and(SplitOverlay::is_connect_family)
    }
}

/// Explicit coordination phase for loading the `connect` chunk.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum LoadPhase {
    #[default]
    Idle,
    Requested,
    Failed { stale: bool },
    Ready,
}

/// Click action forwarded from a split Settings MCP row into `connect_aux`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Clone, Copy)]
pub(crate) enum McpRowAction {
    ViewError,
    Toggle { enabled: bool },
    SignOut,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl McpRowAction {
    pub(super) fn modal_overlay(self) -> Option<SplitOverlay> {
        match self {
            Self::ViewError => Some(SplitOverlay::Mcp),
            Self::Toggle { .. } => None,
            Self::SignOut => Some(SplitOverlay::McpSignOut),
        }
    }
}

pub(super) enum PendingConnectAction {
    OpenConnect { ctx: ActionContext, provider: Option<String>, from_settings: bool, accounts: bool },
    OpenGoUpsell { ctx: ActionContext },
    OpenUsageLimit { ctx: ActionContext, workspace: bool },
    OpenUnpaid { ctx: ActionContext },
    OpenMcp { ctx: ActionContext },
    ActivateAccount { ctx: ActionContext, provider_name: String, account_id: String, account_label: String },
    ConnectJob { server: ServerKey, server_token: Option<Weak<()>>, job: ConnectJob },
    ConnectReply { server: ServerKey, server_token: Option<Weak<()>>, reply: ConnectReply },
    McpJob { server: ServerKey, server_token: Option<Weak<()>>, job: McpJob },
    McpReply { server: ServerKey, server_token: Option<Weak<()>>, reply: McpReply },
    CloseMcpForServer { server: ServerKey, permanent: bool },
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    McpRowAction { ctx: ActionContext, dir: String, name: String, action: McpRowAction },
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    McpToggle { ctx: ActionContext, toggle: Toggle, enabled: bool },
}

impl PendingConnectAction {
    pub(super) fn modal_overlay(&self) -> Option<SplitOverlay> {
        match self {
            Self::OpenConnect { .. } | Self::OpenGoUpsell { .. } => Some(SplitOverlay::Connect),
            Self::OpenUsageLimit { .. } => Some(SplitOverlay::UsageLimit),
            Self::OpenUnpaid { .. } => Some(SplitOverlay::Unpaid),
            Self::OpenMcp { .. } => Some(SplitOverlay::Mcp),
            Self::ActivateAccount { .. }
            | Self::ConnectJob { .. }
            | Self::ConnectReply { .. }
            | Self::McpJob { .. }
            | Self::McpReply { .. }
            | Self::CloseMcpForServer { .. } => None,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Self::McpRowAction { action, .. } => action.modal_overlay(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Self::McpToggle { .. } => None,
        }
    }

    pub(super) fn server(&self) -> &ServerKey {
        match self {
            Self::OpenConnect { ctx, .. }
            | Self::OpenGoUpsell { ctx }
            | Self::OpenUsageLimit { ctx, .. }
            | Self::OpenUnpaid { ctx }
            | Self::OpenMcp { ctx }
            | Self::ActivateAccount { ctx, .. } => &ctx.server,
            Self::ConnectJob { server, .. }
            | Self::ConnectReply { server, .. }
            | Self::McpJob { server, .. }
            | Self::McpReply { server, .. }
            | Self::CloseMcpForServer { server, .. } => server,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            Self::McpRowAction { ctx, .. } | Self::McpToggle { ctx, .. } => &ctx.server,
        }
    }
}

/// Drains and returns every nonmodal pending action, keeping any visible placeholder modal open
/// action so the user can retry or reload from the failure card.
pub(super) fn drain_nonmodal(pending: &mut VecDeque<PendingConnectAction>) -> Vec<PendingConnectAction> {
    let mut nonmodal = Vec::new();
    let mut i = 0;
    while i < pending.len() {
        if pending[i].modal_overlay().is_none() {
            if let Some(act) = pending.remove(i) {
                nonmodal.push(act);
            }
        } else {
            i += 1;
        }
    }
    nonmodal
}

/// Clears a single pending MCP toggle from `MCP.toggles` and notifies any waiting new-session start.
pub(super) fn settle_dropped_mcp_toggle(s: &mut App, server: &ServerKey, toggle: &Toggle, tx: &mut Tx) -> bool {
    let removed = s.kernel.slots.try_get_mut(&MCP).is_some_and(|mcp| mcp.clear_toggle(toggle));
    if removed {
        crate::servers::runtime::with_server(s, server, |s| {
            s.start_mcp_settled(&toggle.dir, toggle.attempt, false, tx);
        });
    }
    removed
}

/// Clears a deferred `McpJob` or `McpReply`'s in-flight toggle when dropped due to server teardown
/// or an expired connection generation.
pub(super) fn settle_expired_mcp_job(s: &mut App, server: &ServerKey, job: &McpJob, tx: &mut Tx) {
    match job {
        McpJob::Server { request: McpRequest::Toggle { toggle, .. } | McpRequest::SignOut { toggle }, .. }
        | McpJob::Timer { reply: McpReply::ToggleTimedOut { toggle }, .. }
        | McpJob::Defer { reply: McpReply::ToggleSettled { toggle, .. } | McpReply::ToggleTimedOut { toggle } } => {
            settle_dropped_mcp_toggle(s, server, toggle, tx);
        }
        _ => {}
    }
}

pub(super) fn settle_expired_mcp_reply(s: &mut App, server: &ServerKey, reply: &McpReply, tx: &mut Tx) {
    if let McpReply::ToggleSettled { toggle, .. } | McpReply::ToggleTimedOut { toggle } = reply {
        settle_dropped_mcp_toggle(s, server, toggle, tx);
    }
}

pub(super) fn notify_account_switch_cancelled(s: &mut App, provider_name: &str, account_label: &str) {
    crate::status_toast::say(
        s,
        "Account switch cancelled",
        format!("Switched away before activating {account_label} on {provider_name}."),
    );
}

/// Settles and discards all queued nonmodal actions after the `connect` chunk hits a terminal
/// load failure (`Failed` or `Stale`), so MCP toggles never stay busy forever and abandoned
/// mutations never replay on a later unrelated load.
pub(super) fn settle_failed_nonmodal(s: &mut App, actions: Vec<PendingConnectAction>, stale: bool, tx: &mut Tx) {
    let mut toasted_toggles: HashSet<(String, String)> = HashSet::new();
    let mut reported_generic_mcp = false;
    let mut reported_generic_connect = false;
    for action in actions {
        match action {
            PendingConnectAction::ActivateAccount { provider_name, account_label, .. } => {
                let (title, detail) = if stale {
                    ("Reload to switch accounts", format!("A new version is available. Reload the page to activate {account_label} on {provider_name}."))
                } else {
                    ("Couldn't switch account", format!("Failed to load provider actions for {account_label} on {provider_name}. Try again."))
                };
                crate::status_toast::fail(s, title, detail);
            }
            PendingConnectAction::McpJob { server, job, .. } => match job {
                McpJob::Server { request: McpRequest::Toggle { toggle, .. } | McpRequest::SignOut { toggle }, .. } => {
                    settle_dropped_mcp_toggle(s, &server, &toggle, tx);
                    if toasted_toggles.insert((toggle.dir, toggle.name.clone())) {
                        toast_mcp_failure(s, &toggle.name, stale);
                    }
                }
                McpJob::Timer { reply: McpReply::ToggleTimedOut { toggle }, .. }
                | McpJob::Defer { reply: McpReply::ToggleSettled { toggle, .. } | McpReply::ToggleTimedOut { toggle } } => {
                    if settle_dropped_mcp_toggle(s, &server, &toggle, tx)
                        && toasted_toggles.insert((toggle.dir, toggle.name.clone()))
                    {
                        toast_mcp_failure(s, &toggle.name, stale);
                    }
                }
                _ if !reported_generic_mcp => {
                    reported_generic_mcp = true;
                    let (title, detail) = if stale {
                        ("Reload to update MCP server", "A new version is available. Reload the page and try again.")
                    } else {
                        ("Couldn't update MCP server", "Failed to load the MCP module. Try again.")
                    };
                    crate::status_toast::fail(s, title, detail);
                }
                _ => {}
            },
            PendingConnectAction::McpReply { server, reply, .. } => {
                if let McpReply::ToggleSettled { toggle, .. } | McpReply::ToggleTimedOut { toggle } = reply
                    && settle_dropped_mcp_toggle(s, &server, &toggle, tx)
                    && toasted_toggles.insert((toggle.dir, toggle.name.clone()))
                {
                    toast_mcp_failure(s, &toggle.name, stale);
                }
            }
            PendingConnectAction::ConnectJob { job, .. } => match job {
                ConnectJob::Server { request: ConnectRequest::AccountActivate(op) | ConnectRequest::AccountRemove(op), .. } => {
                    let (title, detail) = if stale {
                        ("Reload to update account", format!("A new version is available. Reload the page to update {} on {}.", op.account_label, op.provider_name))
                    } else {
                        ("Couldn't update account", format!("Failed to load provider actions for {} on {}. Try again.", op.account_label, op.provider_name))
                    };
                    crate::status_toast::fail(s, title, detail);
                }
                _ if !reported_generic_connect => {
                    reported_generic_connect = true;
                    let (title, detail) = if stale {
                        ("Reload to continue", "A new version is available. Reload the page and try again.")
                    } else {
                        ("Couldn't load provider actions", "Check your connection and try again.")
                    };
                    crate::status_toast::fail(s, title, detail);
                }
                _ => {}
            },
            PendingConnectAction::CloseMcpForServer { server, .. } => {
                let clear = s
                    .kernel
                    .slots
                    .try_untracked(&MCP)
                    .and_then(|m| m.sign_in.as_ref())
                    .is_some_and(|x| crate::servers::runtime::same_peer_key(&x.server, &server));
                if clear {
                    s.kernel.slots.get_mut(&MCP).sign_in = None;
                    AppOverlays::on_overlay_closed(s, MCP_SIGN_IN_OVERLAY_ID);
                }
            }
            PendingConnectAction::ConnectReply { .. }
            | PendingConnectAction::OpenConnect { .. }
            | PendingConnectAction::OpenGoUpsell { .. }
            | PendingConnectAction::OpenUsageLimit { .. }
            | PendingConnectAction::OpenUnpaid { .. }
            | PendingConnectAction::OpenMcp { .. } => {}
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            PendingConnectAction::McpToggle { ctx, toggle, .. } => {
                if settle_dropped_mcp_toggle(s, &ctx.server, &toggle, tx)
                    && toasted_toggles.insert((toggle.dir, toggle.name.clone()))
                {
                    toast_mcp_failure(s, &toggle.name, stale);
                }
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            PendingConnectAction::McpRowAction { .. } => {}
        }
    }
}

fn toast_mcp_failure(s: &mut App, name: &str, stale: bool) {
    let (title, detail) = if stale {
        ("Reload to update MCP server", format!("A new version is available. Reload the page to toggle {name}."))
    } else {
        ("Couldn't update MCP server", format!("Failed to load the MCP module for {name}. Try again."))
    };
    crate::status_toast::fail(s, title, detail);
}

fn replay_aux_action(s: &mut App, m: ConnectAuxModule, action: PendingConnectAction, tx: &mut Tx) {
    match action {
        PendingConnectAction::OpenUsageLimit { ctx, workspace } => {
            if ctx.matches_dialog(s, SplitOverlay::UsageLimit, false) {
                let _ = (m.open_usage_limit)(s, workspace, tx);
            }
        }
        PendingConnectAction::OpenMcp { ctx } => {
            if ctx.matches_dialog(s, SplitOverlay::Mcp, false) {
                (m.open_mcp_dialog)(s, tx);
            }
        }
        PendingConnectAction::McpJob { server, server_token, job } => {
            if token_is_alive(&server_token) {
                spawn_mcp_job_on(s, &server, job);
            } else {
                settle_expired_mcp_job(s, &server, &job, tx);
            }
        }
        PendingConnectAction::McpReply { server, server_token, reply } => {
            if token_is_alive(&server_token) {
                (m.apply_mcp_reply_on)(s, &server, reply, tx);
            } else {
                settle_expired_mcp_reply(s, &server, &reply, tx);
            }
        }
        PendingConnectAction::CloseMcpForServer { server, permanent } => {
            (m.close_mcp_for_server)(s, &server, permanent, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        PendingConnectAction::McpRowAction { ctx, dir, name, action } => {
            if let Some(which) = action.modal_overlay() && ctx.matches_dialog(s, which, false) {
                (m.run_mcp_row_action)(s, &ctx.server, &dir, &name, action, tx);
            }
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        PendingConnectAction::McpToggle { ctx, toggle, enabled } => {
            if ctx.token_alive() && crate::servers::runtime::same_peer_key(&ctx.server, &active_mcp_server(s)) {
                (m.run_reserved_mcp_toggle)(s, toggle, enabled, tx);
            } else {
                settle_dropped_mcp_toggle(s, &ctx.server, &toggle, tx);
            }
        }
        PendingConnectAction::OpenConnect { .. }
        | PendingConnectAction::OpenGoUpsell { .. }
        | PendingConnectAction::OpenUnpaid { .. }
        | PendingConnectAction::ActivateAccount { .. }
        | PendingConnectAction::ConnectJob { .. }
        | PendingConnectAction::ConnectReply { .. } => {}
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn replay_aux_actions(s: &mut App, m: ConnectAuxModule, actions: Vec<PendingConnectAction>, tx: &mut Tx) {
    for action in actions {
        replay_aux_action(s, m, action, tx);
    }
}

pub(super) fn replay_actions(s: &mut App, m: ConnectDialogsModule, actions: Vec<PendingConnectAction>, tx: &mut Tx) {
    for action in actions {
        match action {
            PendingConnectAction::OpenConnect { ctx, provider, from_settings, accounts } => {
                if !ctx.matches_dialog(s, SplitOverlay::Connect, from_settings) { continue; }
                if accounts && let Some(id) = provider.as_deref() {
                    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
                    (m.open_connect_accounts)(s, id, from_settings, tx);
                    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                    super::split::replay_open_connect_accounts(s, id, from_settings, tx);
                } else {
                    (m.open_connect)(s, provider.as_deref(), from_settings, tx);
                }
            }
            PendingConnectAction::OpenGoUpsell { ctx } => {
                if ctx.matches_dialog(s, SplitOverlay::Connect, false) {
                    (m.open_go_upsell)(s, tx);
                }
            }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            PendingConnectAction::OpenUnpaid { ctx } => {
                if ctx.matches_dialog(s, SplitOverlay::Unpaid, false) {
                    (m.open_unpaid)(s, tx);
                }
            }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            PendingConnectAction::ActivateAccount { ctx, provider_name, account_id, account_label } => {
                if ctx.matches_account_switch(s) {
                    (m.activate_account)(s, &provider_name, &account_id, &account_label);
                } else {
                    notify_account_switch_cancelled(s, &provider_name, &account_label);
                }
            }
            PendingConnectAction::ConnectJob { server, server_token, job } => {
                if token_is_alive(&server_token) { spawn_connect_job_on(s, &server, job); }
            }
            PendingConnectAction::ConnectReply { server, server_token, reply } => {
                if token_is_alive(&server_token) { (m.apply_connect_reply_on)(s, &server, reply, tx); }
            }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            other => replay_aux_action(s, m.aux, other, tx),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            PendingConnectAction::OpenUsageLimit { .. }
            | PendingConnectAction::OpenUnpaid { .. }
            | PendingConnectAction::ActivateAccount { .. }
            | PendingConnectAction::OpenMcp { .. }
            | PendingConnectAction::McpJob { .. }
            | PendingConnectAction::McpReply { .. }
            | PendingConnectAction::CloseMcpForServer { .. }
            | PendingConnectAction::McpRowAction { .. } => {}
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            PendingConnectAction::McpToggle { ctx, toggle, .. } => {
                settle_dropped_mcp_toggle(s, &ctx.server, &toggle, tx);
            }
        }
    }
}
