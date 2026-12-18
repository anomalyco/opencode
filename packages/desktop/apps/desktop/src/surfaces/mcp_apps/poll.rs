//! Per-frame poll for MCP Apps: starts queued document loads, settles completed loads, drains
//! inbound RPC messages, propagates theme/locale changes, dismisses unauthorized browser prompts,
//! confines drifted URLs, and lazily opens/syncs embedded `browser-pane` tabs.

use std::sync::atomic::Ordering;

use browser_pane::PermissionDecision;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use rustc_hash::FxHashSet;
use serde_json::{Map, Value};

use super::bridge::handle_inbound;
use super::machine::{
    Placement, SentContext, TabEvent, TabPhase, ViewEffect, ViewEvent, ViewPhase, initial_phase,
    new_ready, step_tab, step_view,
};
use super::protocol::{build_document, rpc_notification};
use super::server::McpAppHttpServer;
use super::{
    LoadReply, MAX_ENTRIES, MAX_LIVE_TABS, MCP_APPS, McpAppEntry, PendingEnsure, PendingWork,
    ViewKey, bump_panel_rev, bump_session_rev, can_open_tab, current_host_context,
    evict_excess_entries, evict_hidden_tabs, is_drifted_url, is_entry_wanted, open_tab,
    pending_work, register_document, remove_keys, spawn_resource_load,
};
use crate::App;

pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let prefetched_ctx = match pending_work(app) {
        PendingWork::Idle => return false,
        PendingWork::Immediate => None,
        PendingWork::WithContext(ctx) => Some(ctx),
    };
    let mut changed = false;
    let mut touched_sessions: FxHashSet<(ServerKey, String)> = FxHashSet::default();
    let mut touched_panel = false;

    changed |= drain_ensures(app, &mut touched_sessions);
    changed |= prune_disabled_sessions(app, tx);
    let ctx = prefetched_ctx.unwrap_or_else(|| current_host_context(app));
    let (dark, bg_hex, locale) = (ctx.dark, &*ctx.bg_hex, ctx.locale);
    changed |= drain_loads(app, dark, bg_hex, locale, &mut touched_sessions, &mut touched_panel);
    for pkt in McpAppHttpServer::drain_inbound() {
        if handle_inbound(app, pkt, dark, locale, &mut touched_sessions, tx) {
            changed = true;
        }
    }
    sync_host_context(app, dark, bg_hex, locale);
    changed |= sync_tabs(app, &mut touched_sessions, &mut touched_panel);

    for (srv, sid) in touched_sessions {
        bump_session_rev(app, &srv, &sid);
    }
    if touched_panel {
        bump_panel_rev(app);
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }
    if changed {
        app.sync_visible_browser_tabs();
        tx.instant();
    }
    changed
}

fn drain_ensures(app: &mut App, touched: &mut FxHashSet<(ServerKey, String)>) -> bool {
    let ensures: Vec<PendingEnsure> = {
        let state = app.kernel.slots.untracked(&MCP_APPS);
        if state.pending_ensure_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let mut q = state.pending_ensure.borrow_mut();
        state.pending_ensure_count.store(0, Ordering::Release);
        std::mem::take(&mut *q)
    };
    let mut changed = false;
    for item in ensures {
        if app.kernel.slots.untracked(&MCP_APPS).entries.contains_key(&item.key) {
            continue;
        }
        if *crate::servers::runtime::active(app) == item.key.server
            && !crate::session::meta::flags::mcp_apps(app, &item.key.session)
        {
            continue;
        }
        let (phase, effect) = initial_phase();
        let server_name = item.call.server.clone();
        let uri = item.call.resource_uri.clone();
        {
            let state = app.kernel.slots.get_mut(&MCP_APPS);
            let mount_gen = state.alloc_mount_gen();
            state.entries.insert(
                item.key.clone(),
                McpAppEntry {
                    call: item.call,
                    input: item.input,
                    phase,
                    placement: Placement::Inline,
                    last_used: Instant::now(),
                    mount_gen,
                },
            );
        }
        if let ViewEffect::Load { attempt } = effect {
            spawn_resource_load(app, item.key.clone(), attempt, server_name, uri);
        }
        touched.insert((item.key.server, item.key.session));
        changed = true;
    }
    if app.kernel.slots.untracked(&MCP_APPS).entries.len() > MAX_ENTRIES {
        evict_excess_entries(app);
    }
    changed
}

fn prune_disabled_sessions(app: &mut App, tx: &mut Tx) -> bool {
    let active = crate::servers::runtime::active(app).clone();
    let disabled: Vec<ViewKey> = {
        let state = app.kernel.slots.untracked(&MCP_APPS);
        state
            .entries
            .keys()
            .filter(|k| {
                k.server == active
                    && crate::session::meta::flags::mcp_apps_disabled(app, &k.session)
            })
            .cloned()
            .collect()
    };
    if disabled.is_empty() {
        return false;
    }
    remove_keys(app, &disabled, Some(tx));
    true
}

fn drain_loads(
    app: &mut App,
    dark: bool,
    bg_hex: &str,
    locale: &'static str,
    touched_sessions: &mut FxHashSet<(ServerKey, String)>,
    touched_panel: &mut bool,
) -> bool {
    let replies: Vec<LoadReply> = {
        let state = app.kernel.slots.untracked(&MCP_APPS);
        if state.load_ready.load(Ordering::Acquire) == 0 {
            return false;
        }
        let mut out = Vec::new();
        while let Ok(r) = state.load_rx.try_recv() {
            out.push(r);
        }
        if !out.is_empty() {
            state.load_ready.fetch_sub(out.len(), Ordering::AcqRel);
        }
        out
    };
    if replies.is_empty() {
        return false;
    }
    let mut changed = false;
    for reply in replies {
        let expected = app
            .kernel
            .slots
            .untracked(&MCP_APPS)
            .entries
            .get(&reply.key)
            .and_then(|e| match e.phase {
                ViewPhase::Loading { attempt } if attempt == reply.attempt => {
                    Some((e.call.resource_uri.clone(), e.placement == Placement::SidePanel))
                }
                _ => None,
            });
        let Some((uri, is_panel)) = expected else {
            continue;
        };
        let event = match reply.result {
            Ok(content) => match build_document(&content, &uri) {
                Ok(Some(doc)) => match register_document(app, &doc.html, dark, bg_hex) {
                    Ok((token, url)) => {
                        let ctx = SentContext {
                            dark,
                            bg_hex: bg_hex.to_owned(),
                            locale,
                        };
                        let ready = new_ready(doc, token.clone(), url, ctx);
                        app.kernel
                            .slots
                            .get_mut(&MCP_APPS)
                            .token_to_key
                            .insert(token, reply.key.clone());
                        ViewEvent::Loaded {
                            attempt: reply.attempt,
                            ready,
                        }
                    }
                    Err(message) => ViewEvent::Failed {
                        attempt: reply.attempt,
                        message,
                    },
                },
                Ok(None) => ViewEvent::Failed {
                    attempt: reply.attempt,
                    message: opencode_i18n::t!("rune.mcpApp.unsupported").to_owned(),
                },
                Err(message) => ViewEvent::Failed {
                    attempt: reply.attempt,
                    message,
                },
            },
            Err(message) => ViewEvent::Failed {
                attempt: reply.attempt,
                message,
            },
        };
        if let Some(entry) = app.kernel.slots.get_mut(&MCP_APPS).entries.get_mut(&reply.key) {
            step_view(&mut entry.phase, event);
        }
        touched_sessions.insert((reply.key.server, reply.key.session));
        *touched_panel |= is_panel;
        changed = true;
    }
    changed
}

fn sync_host_context(app: &mut App, dark: bool, bg_hex: &str, locale: &'static str) {
    let Some(srv) = McpAppHttpServer::try_global() else {
        return;
    };
    let state = app.kernel.slots.get_mut(&MCP_APPS);
    for entry in state.entries.values_mut() {
        let Some(ready) = entry.ready_mut() else { continue };
        let dark_changed = ready.sent_context.dark != dark;
        let bg_changed = ready.sent_context.bg_hex != bg_hex;
        let locale_changed = ready.sent_context.locale != locale;
        if !(dark_changed || bg_changed || locale_changed) {
            continue;
        }
        if dark_changed || bg_changed {
            srv.push_bg(&ready.token, dark, bg_hex);
        }
        if dark_changed || locale_changed {
            let mut params = Map::new();
            if dark_changed {
                params.insert(
                    "theme".into(),
                    Value::String(if dark { "dark" } else { "light" }.into()),
                );
            }
            if locale_changed {
                params.insert("locale".into(), Value::String(locale.into()));
            }
            srv.push_rpc(
                &ready.token,
                &rpc_notification("ui/notifications/host-context-changed", Value::Object(params)),
            );
        }
        ready.sent_context = SentContext {
            dark,
            bg_hex: bg_hex.to_owned(),
            locale,
        };
    }
}

fn sync_tabs(
    app: &mut App,
    touched_sessions: &mut FxHashSet<(ServerKey, String)>,
    touched_panel: &mut bool,
) -> bool {
    let status_seq = rune::Tracked::untracked(&app.workspace_panes.browser)
        .host
        .status_seq();
    let can_open = can_open_tab(app);
    let mut need_open: Vec<(ViewKey, String, String)> = Vec::new();
    let mut drifted: Vec<(u64, String)> = Vec::new();
    let mut deny_perms: Vec<(u64, u64)> = Vec::new();
    let mut deny_dialogs: Vec<(u64, u64)> = Vec::new();
    let mut deny_auth: Vec<(u64, u64)> = Vec::new();
    let mut changed = false;
    let status_changed = {
        let state = app.kernel.slots.untracked(&MCP_APPS);
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let sc = state.last_status_seq != status_seq;
        for (key, entry) in &state.entries {
            if sc {
                touched_sessions.insert((key.server.clone(), key.session.clone()));
                *touched_panel |= entry.placement == Placement::SidePanel;
            }
            let Some(ready) = entry.ready() else { continue };
            match &ready.tab {
                TabPhase::Spawning if can_open && is_entry_wanted(app, state, key, entry) => {
                    need_open.push((key.clone(), ready.url.clone(), entry.call.server.clone()));
                }
                TabPhase::Spawning => {}
                TabPhase::Attached {
                    tab_id,
                    last_loading,
                    last_load_error,
                } => match host.tab(*tab_id) {
                    Some(tab) => {
                        if tab.loading != *last_loading || tab.load_error != *last_load_error {
                            touched_sessions.insert((key.server.clone(), key.session.clone()));
                            *touched_panel |= entry.placement == Placement::SidePanel;
                            changed = true;
                        }
                        if let Some(perm) = tab.prompts.permission.active() {
                            deny_perms.push((*tab_id, perm.request.id));
                        }
                        if let Some(dlg) = tab.prompts.dialog.open() {
                            deny_dialogs.push((*tab_id, dlg.id));
                        }
                        if let Some(auth) = tab.prompts.auth.active() {
                            deny_auth.push((*tab_id, auth.challenge.id));
                        }
                        if is_drifted_url(&tab.url, &ready.url) {
                            drifted.push((*tab_id, ready.url.clone()));
                        }
                    }
                    None if can_open && is_entry_wanted(app, state, key, entry) => {
                        need_open.push((key.clone(), ready.url.clone(), entry.call.server.clone()));
                    }
                    None => {}
                },
            }
        }
        sc
    };
    if status_changed {
        app.kernel.slots.get_mut(&MCP_APPS).last_status_seq = status_seq;
        changed = true;
    }
    for (tid, req_id) in deny_perms {
        app.workspace_panes
            .browser
            .host
            .answer_permission(tid, req_id, PermissionDecision::BlockOnce);
        changed = true;
    }
    for (tid, dlg_id) in deny_dialogs {
        app.workspace_panes
            .browser
            .host
            .answer_dialog(tid, dlg_id, false, String::new(), false);
        changed = true;
    }
    for (tid, auth_id) in deny_auth {
        app.workspace_panes.browser.host.answer_auth(tid, auth_id, None);
        changed = true;
    }
    for (tid, own_url) in drifted {
        if app.use_mock_browser() {
            app.workspace_panes.browser.host.set_mock_page(tid, &own_url, "");
        } else {
            app.workspace_panes
                .browser
                .host
                .navigate_with_policy(tid, &own_url, false);
        }
        changed = true;
    }
    if !need_open.is_empty() {
        evict_hidden_tabs(app, MAX_LIVE_TABS.saturating_sub(need_open.len()));
        for (key, url, title) in need_open {
            let tid = open_tab(app, &url, &title);
            let state = app.kernel.slots.get_mut(&MCP_APPS);
            if let Some(entry) = state.entries.get_mut(&key) {
                *touched_panel |= entry.placement == Placement::SidePanel;
                if let Some(ready) = entry.ready_mut()
                    && let Some(old) = step_tab(&mut ready.tab, TabEvent::Attach(tid))
                {
                    state.tab_to_key.remove(&old);
                }
                state.tab_to_key.insert(tid, key.clone());
            }
            touched_sessions.insert((key.server, key.session));
            changed = true;
        }
    }
    let snaps: Vec<(ViewKey, bool, Option<String>)> = {
        let state = app.kernel.slots.untracked(&MCP_APPS);
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        state
            .entries
            .iter()
            .filter_map(|(k, e)| {
                let tid = e.ready()?.tab.tab_id()?;
                let tab = host.tab(tid)?;
                Some((k.clone(), tab.loading, tab.load_error.clone()))
            })
            .collect()
    };
    if !snaps.is_empty() {
        let state = app.kernel.slots.get_mut(&MCP_APPS);
        for (k, loading, load_error) in snaps {
            if let Some(ready) = state.entries.get_mut(&k).and_then(McpAppEntry::ready_mut) {
                step_tab(&mut ready.tab, TabEvent::SnapshotSynced { loading, load_error });
            }
        }
    }
    changed
}