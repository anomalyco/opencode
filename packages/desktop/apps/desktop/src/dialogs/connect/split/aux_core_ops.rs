//! `Copy` vtable, builder, and shared overlay-state helpers for the auxiliary Connect and MCP
//! dialogs hosted behind `#[rune::split("connect_aux")]` on split WebAssembly builds (`Welcome`,
//! `UsageLimit`, `Mcp`, `McpSignIn`, `McpSignOut`, plus their 7 action/job entrypoints and
//! auxiliary key dispatch).
//!
//! Compiled across all targets so `super::load_connect_dialogs_module` embeds the exact same
//! vtable on native desktop and unsplit `wasm32` (resolving synchronously in zero frames on
//! `SplitSlot::load`), while split `wasm32` builds omit it from `connect` and call
//! [`build_module`] exclusively from `super::aux_loader` (`#[rune::split("connect_aux")]`).
//!
//! `SplitOverlay::Unpaid` (and `open_unpaid`) live in `connect_accounts` via `accounts_loader`
//! using `unpaid::{key_with, layer_with}` so provider-card presses route through `main`'s
//! `split::open_connect` without retaining a static edge into `opencode_feature_connect::open`.
//! `<App as ConnectHost>` is already in `main` (via `integrations`, `provider_infos`,
//! `sync_catalogs`, and `run::apply_catalog_reply_on`), while `<App as McpHost>` stays isolated
//! in `connect_aux` (Settings row trailing controls use `mcp::view::trailing_with` and route
//! clicks through `aux_loader::run_mcp_row_action`).

#![deny(unsafe_code)]

use std::collections::VecDeque;

use opencode_feature_connect::{Connect, Modal, usage_limit, welcome};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_mcp::{
    Toggle, prompt_sign_out as mcp_prompt_sign_out, run_reserved_toggle as mcp_run_reserved_toggle,
};
use opencode_feature_mcp::{
    McpReply, McpRequest, OVERLAY_ID as MCP_OVERLAY_ID, SIGN_OUT_OVERLAY_ID as MCP_SIGN_OUT_OVERLAY_ID, apply_reply_on as mcp_apply_reply_on, close_dialog as mcp_close_dialog,
    close_for_server as mcp_close_for_server_impl, close_sign_out as mcp_close_sign_out,
    execute_request as mcp_execute_request, key as mcp_key, open_dialog as mcp_open_dialog,
    sign_in as mcp_sign_in, toggle_dialog as mcp_toggle_dialog, view as mcp_view,
};
use opencode_kernel::{AppEnv, AppOverlays};
use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::lazy::LazyView;
use rune::split::SplitSlot;
use rune::{Cx, El, KeyEvent, Tx, el};
use session_view::palette::Pal;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::super::pending::McpRowAction;
use super::super::pending::{ActionContext, PendingConnectAction, PendingModal, SplitOverlay};
use super::super::{CONNECT, fallback};
use crate::App;
use crate::mcp::{MCP, active_mcp_directory, auto_focus_after_mcp};
use crate::widgets::{self, DialogKind, Fit};

/// `Copy` vtable of plain function pointers for auxiliary Connect (`Welcome`, `UsageLimit`) and
/// MCP (`Mcp`, `McpSignIn`, `McpSignOut`) overlays and handlers.
#[derive(Clone, Copy)]
pub(in super::super) struct ConnectAuxModule {
    pub(in super::super) open_usage_limit: fn(&mut App, bool, &mut Tx) -> bool,
    pub(super) toggle_mcp_dialog: fn(&mut App, &mut Tx),
    pub(in super::super) open_mcp_dialog: fn(&mut App, &mut Tx),
    pub(in super::super) close_mcp_for_server: fn(&mut App, &ServerKey, bool, &mut Tx),
    pub(super) key_mcp: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(super) key_connect_aux: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(in super::super) execute_mcp_request: fn(&Server, McpRequest) -> BoxFuture<'_, McpReply>,
    pub(in super::super) apply_mcp_reply_on: fn(&mut App, &ServerKey, McpReply, &mut Tx),
    pub(super) render_overlay: fn(&App, &Pal, &Cx<App>, SplitOverlay) -> Vec<El>,
    pub(super) dismiss_overlay: fn(&mut App, &mut Tx, SplitOverlay),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(in super::super) run_mcp_row_action: fn(&mut App, &ServerKey, &str, &str, McpRowAction, &mut Tx),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(in super::super) run_reserved_mcp_toggle: fn(&mut App, Toggle, bool, &mut Tx),
}

/// Builds [`ConnectAuxModule`]. On split `wasm32`, called solely inside
/// `#[rune::split("connect_aux")]` so `connect.wasm` retains no edge to these handlers.
#[inline(never)]
pub(super) fn build_module() -> ConnectAuxModule {
    ConnectAuxModule {
        open_usage_limit: |s, workspace, tx| usage_limit::open(s, workspace, tx),
        toggle_mcp_dialog: |s, tx| mcp_toggle_dialog(s, tx),
        open_mcp_dialog: |s, tx| {
            let dir = active_mcp_directory(s);
            mcp_open_dialog(s, dir, None, tx);
        },
        close_mcp_for_server: |s, server, permanent, tx| mcp_close_for_server_impl(s, server, permanent, tx),
        key_mcp: |s, ev, tx| mcp_key(s, ev, tx),
        key_connect_aux: |s, ev, tx| welcome::key(s, ev, tx) || usage_limit::key(s, ev, tx),
        execute_mcp_request: |srv, req| Box::pin(mcp_execute_request(srv, req)),
        apply_mcp_reply_on: |s, server, reply, tx| mcp_apply_reply_on(s, server, reply, tx),
        render_overlay: render_aux_overlay,
        dismiss_overlay: dismiss_aux_overlay,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        run_mcp_row_action: run_mcp_row_action_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        run_reserved_mcp_toggle: |s, toggle, enabled, tx| mcp_run_reserved_toggle(s, toggle, enabled, tx),
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn run_mcp_row_action_impl(
    s: &mut App,
    server: &ServerKey,
    dir: &str,
    name: &str,
    action: McpRowAction,
    tx: &mut Tx,
) {
    match action {
        McpRowAction::ViewError => mcp_view::open_error_from_row(s, server, dir, name, tx),
        McpRowAction::Toggle { enabled } => mcp_view::toggle_from_ui(s, server, dir, name, enabled, tx),
        McpRowAction::SignOut => mcp_prompt_sign_out(s, server.clone(), dir, name, tx),
    }
}

fn render_aux_overlay(s: &App, p: &Pal, cx: &Cx<App>, which: SplitOverlay) -> Vec<El> {
    match which {
        SplitOverlay::Welcome => welcome::layer(s, p, cx),
        SplitOverlay::UsageLimit => usage_limit::layer(s, p, cx),
        SplitOverlay::Mcp => mcp_view::layer(s, p, cx),
        SplitOverlay::McpSignIn => mcp_sign_in::layer(s, p, cx),
        SplitOverlay::McpSignOut => mcp_view::sign_out_layer(s, p, cx),
        SplitOverlay::Connect | SplitOverlay::Unpaid => Vec::new(),
    }
}

fn dismiss_aux_overlay(s: &mut App, tx: &mut Tx, which: SplitOverlay) {
    match which {
        SplitOverlay::Welcome => welcome::close(s, tx),
        SplitOverlay::UsageLimit => usage_limit::close(s, tx),
        SplitOverlay::Mcp => mcp_close_dialog(s, tx),
        SplitOverlay::McpSignIn => mcp_sign_in::close(s, tx),
        SplitOverlay::McpSignOut => mcp_close_sign_out(s, tx),
        SplitOverlay::Connect | SplitOverlay::Unpaid => {}
    }
}

pub(super) fn has_direct_open(s: &App, which: SplitOverlay) -> bool {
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

pub(super) fn has_direct_open_untracked(s: &App, which: SplitOverlay) -> bool {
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

pub(super) fn any_core_direct_open_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_open)
}

pub(super) fn any_accounts_direct_open_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT).is_some_and(Connect::is_unpaid_open)
}

pub(super) fn any_aux_direct_open_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT).is_some_and(|c| c.is_welcome_open() || c.is_usage_limit_open())
        || s.kernel.slots.try_untracked(&MCP).is_some_and(|m| m.open.is_some() || m.sign_in.is_some() || m.sign_out.is_some())
}

pub(super) fn core_direct_open_untracked(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { any_core_direct_open_untracked(s) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { any_direct_open_untracked(s) }
}

pub(in super::super) fn any_direct_open_untracked(s: &App) -> bool {
    any_core_direct_open_untracked(s) || any_accounts_direct_open_untracked(s) || any_aux_direct_open_untracked(s)
}

pub(super) fn replace_pending_modal(
    pending: &mut VecDeque<PendingConnectAction>,
    pending_modal: &mut PendingModal,
    which: SplitOverlay,
    ctx: ActionContext,
    from_settings: bool,
) -> Option<SplitOverlay> {
    let prev = pending_modal.which();
    pending.retain(|a| {
        let ov = a.modal_overlay();
        ov != Some(which) && (prev.is_none() || ov != prev)
    });
    *pending_modal = PendingModal::Active { which, ctx, from_settings };
    prev
}

pub(super) fn render_overlay_fallback<T>(s: &App, p: &Pal, cx: &Cx<App>, slot: &SplitSlot<T>, which: SplitOverlay) -> Vec<El> {
    let (modal_key, card_key, region_key, title, noun) = which.keys();
    let size = which.dialog_size();
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = LazyView::new(slot)
        .region(region_key, title)
        .placeholder(|| fallback::dialog_skeleton(p, size))
        .failed(|err| fallback::dialog_failed(p, which, noun, err))
        .ready(|_| el())
        .finish()
        .w_full();
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key(card_key)
        .child(body)
        .modal_tx(true, move |s: &mut App, tx| super::dismiss_overlay(s, tx, which));
    widgets::sized_modal(modal_key, p, size, Fit::Content, win, card)
}

pub(super) fn clear_direct_overlay(s: &mut App, which: SplitOverlay) {
    match which {
        SplitOverlay::Connect | SplitOverlay::Welcome | SplitOverlay::UsageLimit | SplitOverlay::Unpaid => {
            s.kernel.slots.get_mut(&CONNECT).modal = Modal::Closed;
        }
        SplitOverlay::Mcp => s.kernel.slots.get_mut(&MCP).open = None,
        SplitOverlay::McpSignIn => s.kernel.slots.get_mut(&MCP).sign_in = None,
        SplitOverlay::McpSignOut => s.kernel.slots.get_mut(&MCP).sign_out = None,
    }
}

/// Clears any directly open MCP list or sign-out overlay belonging to `server` while `connect_aux`
/// is not yet loaded. Returns `(closed_any, close_sign_in)` so the caller can defer sign-in teardown
/// or reset an idle `connect_aux` load.
pub(super) fn close_mcp_unloaded(s: &mut App, server: &ServerKey, permanent: bool, tx: &mut Tx) -> (bool, bool) {
    let (close_open, close_sign_in, close_confirm) = s.kernel.slots.try_untracked(&MCP).map_or((false, false, false), |mcp| (
        permanent && mcp.open.as_ref().is_some_and(|o| crate::servers::runtime::same_peer_key(&o.server, server)),
        mcp.sign_in.as_ref().is_some_and(|x| crate::servers::runtime::same_peer_key(&x.server, server)),
        mcp.sign_out.as_ref().is_some_and(|x| crate::servers::runtime::same_peer_key(&x.server, server)),
    ));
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
    (close_confirm || close_open, close_sign_in)
}
