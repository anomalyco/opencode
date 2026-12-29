//! Per-frame poll for MCP Apps: starts queued document loads, settles completed loads, drains
//! inbound RPC messages, propagates theme/locale changes, dismisses unauthorized browser prompts,
//! confines drifted URLs, and lazily opens/syncs embedded `browser-pane` tabs.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use browser_pane::PermissionDecision;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use serde_json::{Map, Value};

use super::bridge::handle_inbound;
use super::host::McpAppsHost;
use super::lifecycle::{
    can_open_tab, current_host_context, evict_excess_entries, evict_hidden_tabs, is_drifted_url,
    is_entry_wanted, open_tab, register_document, remove_keys, spawn_resource_load,
};
use super::machine::{
    Placement, SentContext, TabEvent, TabPhase, ViewEffect, ViewEvent, ViewPhase, initial_phase,
    new_ready, step_tab, step_view,
};
use super::protocol::{build_document, rpc_notification};
use super::server::McpAppHttpServer;
use super::state::{
    LoadReply, MAX_ENTRIES, MAX_LIVE_TABS, McpAppEntry, PendingEnsure, PendingWork, ViewKey,
    bump_panel_rev, bump_session_rev, pending_work,
};

pub fn poll(host: &mut dyn McpAppsHost, tx: &mut Tx) -> bool {
    let prefetched_ctx = match pending_work(host) {
        PendingWork::Idle => return false,
        PendingWork::Immediate => None,
        PendingWork::WithContext(ctx) => Some(ctx),
    };
    let mut changed = false;
    let mut touched_sessions: HashSet<(ServerKey, String)> = HashSet::new();
    let mut touched_panel = false;

    changed |= drain_ensures(host, &mut touched_sessions);
    changed |= prune_disabled_sessions(host, tx);
    let ctx = prefetched_ctx.unwrap_or_else(|| current_host_context(host));
    let (dark, bg_hex, locale) = (ctx.dark, &*ctx.bg_hex, ctx.locale);
    changed |= drain_loads(
        host,
        dark,
        bg_hex,
        locale,
        &mut touched_sessions,
        &mut touched_panel,
    );
    for pkt in McpAppHttpServer::drain_inbound() {
        if handle_inbound(host, pkt, dark, locale, &mut touched_sessions, tx) {
            changed = true;
        }
    }
    sync_host_context(host, dark, bg_hex, locale);
    changed |= sync_tabs(host, &mut touched_sessions, &mut touched_panel);

    for (srv, sid) in touched_sessions {
        bump_session_rev(host, &srv, &sid);
    }
    if touched_panel {
        bump_panel_rev(host);
        host.bump_panels_scope();
    }
    if changed {
        host.sync_visible_browser_tabs();
        tx.instant();
    }
    changed
}

fn drain_ensures(host: &mut dyn McpAppsHost, touched: &mut HashSet<(ServerKey, String)>) -> bool {
    let ensures: Vec<PendingEnsure> = {
        let state = host.mcp_apps_untracked();
        if state.pending_ensure_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let mut q = state.pending_ensure.borrow_mut();
        state.pending_ensure_count.store(0, Ordering::Release);
        std::mem::take(&mut *q)
    };
    let mut changed = false;
    for item in ensures {
        if host.mcp_apps_untracked().entries.contains_key(&item.key) {
            continue;
        }
        if *host.active_server() == item.key.server && !host.mcp_apps_enabled(&item.key.session) {
            continue;
        }
        let (phase, effect) = initial_phase();
        let server_name = item.call.server.clone();
        let uri = item.call.resource_uri.clone();
        {
            let state = host.mcp_apps_mut();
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
            spawn_resource_load(host, item.key.clone(), attempt, server_name, uri);
        }
        touched.insert((item.key.server, item.key.session));
        changed = true;
    }
    if host.mcp_apps_untracked().entries.len() > MAX_ENTRIES {
        evict_excess_entries(host);
    }
    changed
}

fn prune_disabled_sessions(host: &mut dyn McpAppsHost, tx: &mut Tx) -> bool {
    let disabled: Vec<ViewKey> = {
        let h: &dyn McpAppsHost = host;
        let active = h.active_server();
        h.mcp_apps_untracked()
            .entries
            .keys()
            .filter(|k| k.server == *active && h.mcp_apps_disabled(&k.session))
            .cloned()
            .collect()
    };
    if disabled.is_empty() {
        return false;
    }
    remove_keys(host, &disabled, Some(tx));
    true
}

fn drain_loads(
    host: &mut dyn McpAppsHost,
    dark: bool,
    bg_hex: &str,
    locale: &'static str,
    touched_sessions: &mut HashSet<(ServerKey, String)>,
    touched_panel: &mut bool,
) -> bool {
    let replies: Vec<LoadReply> = {
        let state = host.mcp_apps_untracked();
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
        let expected = host
            .mcp_apps_untracked()
            .entries
            .get(&reply.key)
            .and_then(|e| match e.phase {
                ViewPhase::Loading { attempt } if attempt == reply.attempt => Some((
                    e.call.resource_uri.clone(),
                    e.placement == Placement::SidePanel,
                )),
                _ => None,
            });
        let Some((uri, is_panel)) = expected else {
            continue;
        };
        let event = match reply.result {
            Ok(content) => match build_document(&content, &uri) {
                Ok(Some(doc)) => match register_document(host, &doc.html, dark, bg_hex) {
                    Ok((token, url)) => {
                        let ctx = SentContext {
                            dark,
                            bg_hex: bg_hex.to_owned(),
                            locale,
                        };
                        let ready = new_ready(doc, token.clone(), url, ctx);
                        host.mcp_apps_mut()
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
        if let Some(entry) = host.mcp_apps_mut().entries.get_mut(&reply.key) {
            step_view(&mut entry.phase, event);
        }
        touched_sessions.insert((reply.key.server, reply.key.session));
        *touched_panel |= is_panel;
        changed = true;
    }
    changed
}

fn sync_host_context(host: &mut dyn McpAppsHost, dark: bool, bg_hex: &str, locale: &'static str) {
    let Some(srv) = McpAppHttpServer::try_global() else {
        return;
    };
    let needs_sync = host.mcp_apps_untracked().entries.values().any(|entry| {
        entry.ready().is_some_and(|ready| {
            ready.sent_context.dark != dark
                || ready.sent_context.bg_hex != bg_hex
                || ready.sent_context.locale != locale
        })
    });
    if !needs_sync {
        return;
    }
    let state = host.mcp_apps_mut();
    for entry in state.entries.values_mut() {
        let Some(ready) = entry.ready_mut() else {
            continue;
        };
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
                &rpc_notification(
                    "ui/notifications/host-context-changed",
                    Value::Object(params),
                ),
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
    host: &mut dyn McpAppsHost,
    touched_sessions: &mut HashSet<(ServerKey, String)>,
    touched_panel: &mut bool,
) -> bool {
    let status_seq = host.browser_host_untracked().status_seq();
    let can_open = can_open_tab(host);
    let app_zoom = host.zoom();
    let mut need_open: Vec<(ViewKey, String, String, f64)> = Vec::new();
    let mut need_zoom: Vec<(u64, f64)> = Vec::new();
    let mut drifted: Vec<(u64, String)> = Vec::new();
    let mut deny_perms: Vec<(u64, u64)> = Vec::new();
    let mut deny_dialogs: Vec<(u64, u64)> = Vec::new();
    let mut deny_auth: Vec<(u64, u64)> = Vec::new();
    let mut changed = false;
    let status_changed = {
        let h: &dyn McpAppsHost = host;
        let state = h.mcp_apps_untracked();
        let browser = h.browser_host_untracked();
        let sc = state.last_status_seq != status_seq;
        for (key, entry) in &state.entries {
            if sc {
                touched_sessions.insert((key.server.clone(), key.session.clone()));
                *touched_panel |= entry.placement == Placement::SidePanel;
            }
            let Some(ready) = entry.ready() else { continue };
            match &ready.tab {
                TabPhase::Spawning if can_open && is_entry_wanted(h, state, key, entry) => {
                    let want_zoom = super::group::target_page_zoom(app_zoom, entry.placement);
                    need_open.push((key.clone(), ready.url.clone(), entry.call.server.clone(), want_zoom));
                }
                TabPhase::Spawning => {}
                TabPhase::Attached {
                    tab_id,
                    last_loading,
                    last_load_error,
                } => match browser.tab(*tab_id) {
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
                        let want_zoom = super::group::target_page_zoom(app_zoom, entry.placement);
                        if (tab.zoom - want_zoom).abs() > 0.001 {
                            need_zoom.push((*tab_id, want_zoom));
                        }
                        if is_drifted_url(&tab.url, &ready.url) {
                            drifted.push((*tab_id, ready.url.clone()));
                        }
                    }
                    None if can_open && is_entry_wanted(h, state, key, entry) => {
                        let want_zoom = super::group::target_page_zoom(app_zoom, entry.placement);
                        need_open.push((key.clone(), ready.url.clone(), entry.call.server.clone(), want_zoom));
                    }
                    None => {}
                },
            }
        }
        sc
    };
    if status_changed {
        host.mcp_apps_mut().last_status_seq = status_seq;
        changed = true;
    }
    for (tid, req_id) in deny_perms {
        host.browser_host_mut()
            .answer_permission(tid, req_id, PermissionDecision::BlockOnce);
        changed = true;
    }
    for (tid, dlg_id) in deny_dialogs {
        host.browser_host_mut()
            .answer_dialog(tid, dlg_id, false, String::new(), false);
        changed = true;
    }
    for (tid, auth_id) in deny_auth {
        host.browser_host_mut().answer_auth(tid, auth_id, None);
        changed = true;
    }
    for (tid, own_url) in drifted {
        if host.use_mock_browser() {
            host.browser_host_mut().set_mock_page(tid, &own_url, "");
        } else {
            host.browser_host_mut()
                .navigate_with_policy(tid, &own_url, false);
        }
        changed = true;
    }
    for (tid, factor) in need_zoom {
        host.browser_host_mut().set_zoom(tid, factor);
    }
    if !need_open.is_empty() {
        evict_hidden_tabs(host, MAX_LIVE_TABS.saturating_sub(need_open.len()));
        for (key, url, title, want_zoom) in need_open {
            let tid = open_tab(host, &url, &title);
            host.browser_host_mut().set_zoom(tid, want_zoom);
            let state = host.mcp_apps_mut();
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
        let h: &dyn McpAppsHost = host;
        let state = h.mcp_apps_untracked();
        let browser = h.browser_host_untracked();
        state
            .entries
            .iter()
            .filter_map(|(k, e)| {
                let TabPhase::Attached {
                    tab_id,
                    last_loading,
                    last_load_error,
                } = &e.ready()?.tab
                else {
                    return None;
                };
                let tab = browser.tab(*tab_id)?;
                if tab.loading == *last_loading && tab.load_error == *last_load_error {
                    return None;
                }
                Some((k.clone(), tab.loading, tab.load_error.clone()))
            })
            .collect()
    };
    if !snaps.is_empty() {
        let state = host.mcp_apps_mut();
        for (k, loading, load_error) in snaps {
            if let Some(ready) = state.entries.get_mut(&k).and_then(McpAppEntry::ready_mut) {
                step_tab(
                    &mut ready.tab,
                    TabEvent::SnapshotSynced {
                        loading,
                        load_error,
                    },
                );
            }
        }
    }
    changed
}
