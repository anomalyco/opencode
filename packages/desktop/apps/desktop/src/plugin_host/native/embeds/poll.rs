//! Per-frame polling, mounted visibility tracking, engine-close handling, IME, and lifecycle
//! cleanup for plugin-owned embedded web surfaces.

#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::js::json_to_data;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
use rune::Tx;
use rune_psychoscript::Data;

#[cfg(not(target_arch = "wasm32"))]
use super::bridge::BridgeReply;
use super::machine::{self, EMBEDS, EmbedPhase, PendingEmbedCdpKind};
#[cfg(not(target_arch = "wasm32"))]
use super::machine::{BridgeWaitEvent, DrainMode, EmbedEvent, EngineSyncPayload};
use super::cancel_pending_for_tab;
#[cfg(not(target_arch = "wasm32"))]
use super::{cancel_drain_for_tab, dispatch_html_injection, run_effects};
use crate::App;

/// Whether `tab_id` is a plugin-owned embed tab (strictly hidden from the `Browser` service).
pub fn is_embed_tab(app: &App, tab_id: u64) -> bool {
    app.kernel.slots.get(&EMBEDS).is_embed_tab(tab_id)
        || crate::surfaces::files::pdf::is_pdf_tab(app, tab_id)
        || crate::surfaces::files::html_preview::is_html_tab(app, tab_id)
        || crate::surfaces::mcp_apps::is_mcp_app_tab(app, tab_id)
}

/// Embed tab IDs currently mounted in a visible surface (panel, dialog, popover, slot, or open
/// auxiliary window) plus embeds currently loading their initial document.
pub fn active_mounted_tab_ids(app: &App) -> Vec<u64> {
    #[cfg(not(target_arch = "wasm32"))]
    let mut out = {
        let mut ids = crate::surfaces::files::pdf::active_visible_tab_ids(app);
        for tid in crate::surfaces::files::html_preview::active_visible_tab_ids(app) {
            if !ids.contains(&tid) {
                ids.push(tid);
            }
        }
        for tid in crate::surfaces::mcp_apps::active_visible_tab_ids(app) {
            if !ids.contains(&tid) {
                ids.push(tid);
            }
        }
        ids
    };
    #[cfg(target_arch = "wasm32")]
    let mut out = Vec::new();
    let embeds = app.kernel.slots.get(&EMBEDS);
    if embeds.entries.is_empty() {
        return out;
    }
    let parent_visible = !app.window.hidden
        && { #[cfg(not(target_arch = "wasm32"))] { !app.workspace_panes.browser.visibility.window.is_hidden() } #[cfg(target_arch = "wasm32")] { true } };
    for entry in embeds.entries.values() {
        if let EmbedPhase::Loading { tab_id, .. } = &entry.phase
            && !out.contains(tab_id)
        {
            out.push(*tab_id);
        }
    }
    let surfaces = embeds.surface_embeds.borrow();
    for ((plugin, surface), tabs) in surfaces.iter() {
        let mounted = if let Some(win_id) = surface.strip_prefix("window:") {
            crate::plugin_host::aux_windows::is_open_in(app, plugin, win_id)
        } else if !parent_visible {
            false
        } else if let Some(dlg_id) = surface.strip_prefix("dialog:") {
            app.plugins.dialog.as_ref().is_some_and(|d| d.plugin == *plugin && d.id == dlg_id)
        } else if let Some(pop_id) = surface.strip_prefix("popover:") {
            app.plugins.overlay.popover_open(plugin, pop_id)
        } else if let Some(pill_id) = surface.strip_prefix("pill:") {
            app.plugins.overlay.pill_open(plugin, pill_id)
        } else if surface.starts_with("panel:") {
            !app.settings_open() && !app.narrow() && (app.side_open() || app.bottom_open())
        } else {
            !app.settings_open()
        };
        if mounted {
            for &tid in tabs {
                if embeds.tab_to_embed.contains_key(&tid) && !out.contains(&tid) {
                    out.push(tid);
                }
            }
        }
    }
    out
}

/// Records a main-window `ui.embed` mount without mutating any `Tracked` slot.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn note_embed_mounted(app: &mut App, plugin: &Rc<str>, surface: &str, tab_id: u64, tx: &mut Tx) {
    let changed = app.kernel.slots.try_untracked(&EMBEDS).is_some_and(|embeds| {
        embeds.tab_to_embed.contains_key(&tab_id)
            && embeds.note_mounted(Rc::clone(plugin), surface.to_owned(), tab_id)
    });
    if changed {
        app.sync_visible_browser_tabs();
        tx.wake_after(Duration::ZERO);
    }
    tx.live_only();
}

/// Records a main-window `ui.embed` unmount without mutating any `Tracked` slot.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn note_embed_unmounted(app: &mut App, plugin: &Rc<str>, surface: &str, tab_id: u64, tx: &mut Tx) {
    let changed = app
        .kernel
        .slots
        .try_untracked(&EMBEDS)
        .is_some_and(|embeds| embeds.note_unmounted(plugin, surface, tab_id));
    if changed {
        app.sync_visible_browser_tabs();
        tx.wake_after(Duration::ZERO);
    }
    tx.live_only();
}

/// Handles an engine-initiated tab close for a plugin embed tab.
pub fn on_engine_tab_closed(app: &mut App, tab_id: u64) -> bool {
    if crate::surfaces::files::pdf::on_engine_tab_closed(app, tab_id)
        || crate::surfaces::files::html_preview::on_engine_tab_closed(app, tab_id)
        || crate::surfaces::mcp_apps::on_engine_tab_closed(app, tab_id)
    {
        return true;
    }
    let Some(embed_id) = app.kernel.slots.get_mut(&EMBEDS).tab_to_embed.remove(&tab_id) else {
        return false;
    };
    cancel_pending_for_tab(app, tab_id, "Embedded web surface closed");
    let embeds = app.kernel.slots.get_mut(&EMBEDS);
    if embeds.focused_embed_tab == Some(tab_id) {
        embeds.focused_embed_tab = None;
    }
    embeds.surface_embeds.borrow_mut().retain(|_, ids| {
        ids.retain(|&x| x != tab_id);
        !ids.is_empty()
    });
    embeds.remove_mounted_tab(tab_id);
    if let Some(entry) = embeds.entries.get_mut(&embed_id) {
        let _ = machine::step(&mut entry.phase, machine::EmbedEvent::EngineClosed);
    }
    embeds.entries.remove(&embed_id);
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    true
}

/// Closes every embed owned by `plugin_id` whose VM differs from `keep_vm` (or all when `None`).
pub fn reap_plugin(app: &mut App, plugin_id: &str, keep_vm: Option<u64>) {
    {
        let embeds = app.kernel.slots.untracked(&EMBEDS);
        embeds
            .message_listeners
            .borrow_mut()
            .retain(|(p, vm), _| !(&**p == plugin_id && (keep_vm.is_none() || Some(*vm) != keep_vm)));
    }
    if app
        .kernel
        .slots
        .untracked(&EMBEDS)
        .inbound_messages
        .iter()
        .any(|(p, vm, _, _)| &**p == plugin_id && (keep_vm.is_none() || *vm != keep_vm))
    {
        app.kernel
            .slots
            .get_mut(&EMBEDS)
            .inbound_messages
            .retain(|(p, vm, _, _)| !(&**p == plugin_id && (keep_vm.is_none() || *vm != keep_vm)));
    }
    let to_close: Vec<(String, Option<u64>)> = app
        .kernel
        .slots
        .get(&EMBEDS)
        .entries
        .iter()
        .filter(|(_, e)| &*e.plugin_id == plugin_id && (keep_vm.is_none() || e.vm_id != keep_vm))
        .map(|(id, e)| (id.clone(), e.phase.tab_id()))
        .collect();
    if to_close.is_empty() {
        return;
    }
    for (embed_id, tab_id) in to_close {
        if let Some(tid) = tab_id {
            cancel_pending_for_tab(app, tid, "Plugin unloaded");
            let embeds = app.kernel.slots.get_mut(&EMBEDS);
            embeds.tab_to_embed.remove(&tid);
            if embeds.focused_embed_tab == Some(tid) {
                embeds.focused_embed_tab = None;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if app.workspace_panes.browser.host.tab(tid).is_some() {
                app.workspace_panes.browser.host.close_tab(tid);
            }
        }
        app.kernel.slots.get_mut(&EMBEDS).entries.remove(&embed_id);
    }
    let embeds = app.kernel.slots.get_mut(&EMBEDS);
    embeds
        .surface_embeds
        .borrow_mut()
        .retain(|(p, _), _| &**p != plugin_id);
    embeds.remove_mounted_plugin(plugin_id);
    #[cfg(not(target_arch = "wasm32"))]
    app.sync_visible_browser_tabs();
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
}

/// Closes every embed owned by this window (called on window close/quit).
pub fn close_all(app: &mut App) {
    crate::surfaces::files::pdf::close_all(app);
    crate::surfaces::files::html_preview::close_all(app);
    crate::surfaces::mcp_apps::close_all(app);
    let tabs: Vec<u64> = app.kernel.slots.get(&EMBEDS).tab_to_embed.keys().copied().collect();
    for _tid in tabs {
        #[cfg(not(target_arch = "wasm32"))]
        if app.workspace_panes.browser.host.tab(_tid).is_some() {
            app.workspace_panes.browser.host.close_tab(_tid);
        }
    }
    let pending = std::mem::take(&mut app.kernel.slots.get_mut(&EMBEDS).pending_cdp);
    for (req_id, p) in pending {
        #[cfg(not(target_arch = "wasm32"))]
        app.workspace_panes.browser.host.cancel_cdp(req_id);
        #[cfg(target_arch = "wasm32")]
        let _ = req_id;
        match p.kind {
            PendingEmbedCdpKind::Eval(done) => {
                done.reject("Window closed");
            }
            PendingEmbedCdpKind::Capture { done, .. } => done.complete(Data::Nil),
            PendingEmbedCdpKind::HtmlInject | PendingEmbedCdpKind::DrainMessages(_) => {}
        }
    }
    let embeds = app.kernel.slots.get_mut(&EMBEDS);
    embeds.entries.clear();
    embeds.tab_to_embed.clear();
    embeds.inbound_messages.clear();
    embeds.message_listeners.borrow_mut().clear();
    embeds.focused_embed_tab = None;
    embeds.surface_embeds.borrow_mut().clear();
    embeds.clear_mounted();
}

/// IME routing for a focused embed surface in the main window.
pub fn on_ime(app: &mut App, ime: &rune::Ime) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, ime);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.composer.focused || crate::plugin_host::field_focused(app) {
            return false;
        }
        let Some(tid) = app.kernel.slots.get(&EMBEDS).focused_embed_tab else {
            return false;
        };
        if !rune::Tracked::untracked(&app.workspace_panes.browser)
            .host
            .tab_ime_needs_dispatch(tid, ime)
        {
            return false;
        }
        app.workspace_panes.browser.host.embed_ime(tid, ime)
    }
}

/// Polls live embed tab state, inline HTML injection, and pending `EvalAsync` CDP replies.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, tx);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let embeds = app.kernel.slots.untracked(&EMBEDS);
        if embeds.entries.is_empty() && embeds.pending_cdp.is_empty() {
            return false;
        }
        let mut changed = false;
        let now = Instant::now();
        let mut to_inject: Vec<(String, u64, String)> = Vec::new();
        let mut snapshots: Vec<(String, EmbedEvent)> = Vec::new();
        {
            let embeds = app.kernel.slots.get(&EMBEDS);
            let host = &app.workspace_panes.browser.host;
            let sidecar_live = host.has_live_sidecar();
            for (id, entry) in &embeds.entries {
                let Some(tid) = entry.phase.tab_id() else { continue };
                let Some(tab) = host.tab(tid) else { continue };
                let err = tab.refusal.as_deref().or(tab.load_error.as_deref());
                if sidecar_live
                    && tab.engine_confirmed()
                    && !tab.loading
                    && tab.url.eq_ignore_ascii_case("about:blank")
                    && let Some((t, html)) = entry.phase.pending_html()
                {
                    to_inject.push((id.clone(), t, html.to_owned()));
                }
                if !entry.phase.matches_engine(&tab.url, &tab.title, tab.loading, tab.can_go_back, tab.can_go_forward, err) {
                    snapshots.push((
                        id.clone(),
                        EmbedEvent::EngineSync(Box::new(EngineSyncPayload {
                            url: tab.url.clone(),
                            title: tab.title.clone(),
                            loading: tab.loading,
                            can_go_back: tab.can_go_back,
                            can_go_forward: tab.can_go_forward,
                            error: err.map(str::to_owned),
                        })),
                    ));
                }
            }
        }
        for (id, ev) in snapshots {
            let (effects, cancel_tab) = match app.kernel.slots.get_mut(&EMBEDS).entries.get_mut(&id) {
                Some(entry) => {
                    let prev_url = entry.phase.url().to_owned();
                    let eff = machine::step(&mut entry.phase, ev);
                    let invalidate = entry.phase.url() != prev_url
                        || matches!(entry.phase, EmbedPhase::Loading { .. } | EmbedPhase::Error { .. });
                    if invalidate {
                        entry.synced_ready = false;
                        entry.bridge_wait.step(BridgeWaitEvent::Unsynced);
                        entry.pending_inbound.clear();
                    }
                    let cancel_tab = if invalidate { entry.phase.tab_id() } else { None };
                    (eff, cancel_tab)
                }
                None => (Vec::new(), None),
            };
            if let Some(tab_id) = cancel_tab {
                cancel_drain_for_tab(app, tab_id);
            }
            if !effects.is_empty() {
                changed = true;
                run_effects(app, &id, effects, tx);
            }
        }
        for (id, tid, html) in to_inject {
            changed |= dispatch_html_injection(app, &id, tid, &html);
        }
        let req_ids: Vec<u64> = app.kernel.slots.get(&EMBEDS).pending_cdp.keys().copied().collect();
        let mut sync_visibility = false;
        for req_id in req_ids {
            let sidecar_live = app.workspace_panes.browser.host.has_live_sidecar();
            let expired = app
                .kernel
                .slots
                .get(&EMBEDS)
                .pending_cdp
                .get(&req_id)
                .is_some_and(|p| p.deadline <= now);
            let (reply, timed_out) = match app.workspace_panes.browser.host.take_cdp_response(req_id) {
                Some(r) => (r, false),
                None if !sidecar_live => {
                    (Err(serde_json::json!({ "message": "Embedded web engine disconnected." })), false)
                }
                None if expired => {
                    let grace_tab = {
                        let embeds = app.kernel.slots.get(&EMBEDS);
                        embeds.pending_cdp.get(&req_id).and_then(|p| {
                            if !matches!(
                                p.kind,
                                PendingEmbedCdpKind::DrainMessages(DrainMode::Awaiting)
                            ) {
                                return None;
                            }
                            let ready = embeds.entries.get(&p.embed_id).is_some_and(|e| {
                                e.synced_ready
                                    && matches!(e.phase, EmbedPhase::Ready { tab_id, .. } if tab_id == p.tab_id)
                            });
                            (ready && app.workspace_panes.browser.host.tab(p.tab_id).is_some())
                                .then_some(p.tab_id)
                        })
                    };
                    if let Some(tab_id) = grace_tab {
                        super::bridge::begin_cancel_drain(app, req_id, tab_id, now);
                        continue;
                    }
                    app.workspace_panes.browser.host.cancel_cdp(req_id);
                    (Err(serde_json::json!({ "message": "Embed script evaluation timed out." })), true)
                }
                None => continue,
            };
            let Some(pending) = app.kernel.slots.get_mut(&EMBEDS).pending_cdp.remove(&req_id) else {
                continue;
            };
            match pending.kind {
                PendingEmbedCdpKind::Eval(done) => {
                    match decode_eval_reply(reply) {
                        Ok(val) => done.complete(val),
                        Err(err) => done.reject(err),
                    }
                    changed = true;
                }
                PendingEmbedCdpKind::HtmlInject => {
                    let ev = match extract_eval_error(&reply) {
                        Some(err) => EmbedEvent::HtmlInjectFailed(err),
                        None => EmbedEvent::HtmlInjected,
                    };
                    if let Some(entry) = app.kernel.slots.get_mut(&EMBEDS).entries.get_mut(&pending.embed_id) {
                        let _ = machine::step(&mut entry.phase, ev);
                        entry.synced_ready = false;
                        entry.bridge_wait.step(BridgeWaitEvent::Unsynced);
                        entry.pending_inbound.clear();
                    }
                    changed = true;
                }
                PendingEmbedCdpKind::Capture { plugin_id, vm_id, done } => {
                    super::bridge::finish_capture(app, &plugin_id, vm_id, reply, done);
                    changed = true;
                }
                PendingEmbedCdpKind::DrainMessages(mode) => {
                    match super::bridge::decode_drained_messages(reply) {
                        BridgeReply::Messages(msgs) => {
                            changed |= super::bridge::deliver_or_buffer_messages(
                                app,
                                &pending.embed_id,
                                pending.tab_id,
                                msgs,
                            );
                        }
                        BridgeReply::Empty { had_raw } if had_raw || mode == DrainMode::Cancelling => {
                            reset_bridge_wait(app, &pending.embed_id, sidecar_live);
                        }
                        BridgeReply::Error
                            if timed_out
                                || (mode == DrainMode::Cancelling
                                    && !super::bridge::has_listener_for_embed(app, &pending.embed_id)) =>
                        {
                            reset_bridge_wait(app, &pending.embed_id, sidecar_live);
                        }
                        BridgeReply::Empty { .. } | BridgeReply::Missing | BridgeReply::Error => {
                            if let Some(entry) = app.kernel.slots.get_mut(&EMBEDS).entries.get_mut(&pending.embed_id) {
                                let still_ready = sidecar_live
                                    && matches!(entry.phase, EmbedPhase::Ready { .. })
                                    && entry.synced_ready;
                                entry.bridge_wait.step(BridgeWaitEvent::Failed { now, still_ready });
                            }
                        }
                    }
                    if mode == DrainMode::Cancelling
                        && sidecar_live
                        && !active_mounted_tab_ids(app).contains(&pending.tab_id)
                    {
                        sync_visibility = true;
                    }
                }
            }
        }
        if sync_visibility {
            app.sync_visible_browser_tabs();
        }
        let unsynced: Vec<String> = app
            .kernel
            .slots
            .get(&EMBEDS)
            .entries
            .iter()
            .filter(|(_, e)| matches!(e.phase, EmbedPhase::Ready { .. }) && !e.synced_ready)
            .map(|(id, _)| id.clone())
            .collect();
        for id in unsynced {
            super::bridge::sync_ready_embed(app, &id);
        }
        let (flushed_inbound, bridge_wake) = super::bridge::poll_message_bridges(app, now);
        changed |= flushed_inbound;
        let cdp_wake = app.kernel.slots.untracked(&EMBEDS).pending_cdp.values().map(|p| p.deadline).min();
        let earliest = match (bridge_wake, cdp_wake) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let wake_cell = &app.kernel.slots.untracked(&EMBEDS).poll_wake;
        let mut wake = wake_cell.get();
        if let Some(delay) = wake.step(now, earliest) {
            tx.wake_after(delay);
        }
        wake_cell.set(wake);
        if changed {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }
        changed
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn reset_bridge_wait(app: &mut App, embed_id: &str, sidecar_live: bool) {
    if let Some(entry) = app.kernel.slots.get_mut(&EMBEDS).entries.get_mut(embed_id) {
        let still_ready = sidecar_live
            && matches!(entry.phase, EmbedPhase::Ready { .. })
            && entry.synced_ready;
        entry.bridge_wait.step(if still_ready {
            BridgeWaitEvent::Synced
        } else {
            BridgeWaitEvent::Unsynced
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_eval_error(reply: &Result<serde_json::Value, serde_json::Value>) -> Option<String> {
    match reply {
        Err(e) => Some(e["message"].as_str().map(str::to_owned).unwrap_or_else(|| e.to_string())),
        Ok(v) => v.get("exceptionDetails").map(|ex| {
            ex.get("exception")
                .and_then(|o| o.get("description"))
                .and_then(serde_json::Value::as_str)
                .or_else(|| ex.get("text").and_then(serde_json::Value::as_str))
                .unwrap_or("Uncaught JavaScript exception")
                .to_owned()
        }),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_eval_reply(reply: Result<serde_json::Value, serde_json::Value>) -> Result<Data, String> {
    if let Some(err) = extract_eval_error(&reply) {
        return Err(err);
    }
    Ok(reply
        .ok()
        .and_then(|v| v.get("result").and_then(|r| r.get("value")).cloned())
        .map_or(Data::Nil, |v| json_to_data(&v)))
}

/// Version hash for `Dep::EmbedEngine` (engine availability/status only, decoupled from user tabs).
pub fn engine_version(app: &App) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        app.use_mock_browser().hash(&mut h);
        super::super::browser::hash_engine_status(&app.workspace_panes.browser.host.status(), &mut h);
        h.finish()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        0
    }
}

/// Version hash for `Dep::Embed(plugin, id)`.
pub fn version(app: &App, plugin: &str, id: &str) -> u64 {
    let Some(entry) = app.kernel.slots.get(&EMBEDS).get_owned(plugin, id) else {
        return 0;
    };
    let base = entry.phase.version_hash();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(tab_id) = entry.phase.tab_id() {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        let key = format!("plugin-embed-{id}");
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        (base, host.surface_ime_stamp(&key, tab_id)).hash(&mut h);
        return h.finish();
    }
    base
}

/// Whether `plugin` currently has any embed entries.
pub fn has_any(app: &App, plugin: &str) -> bool {
    app.kernel.slots.get(&EMBEDS).entries.values().any(|e| &*e.plugin_id == plugin)
}

/// Per-plugin embed state hashes for `Embeds.Changed`.
pub fn changes(app: &App, plugin: &str) -> Vec<(String, u64)> {
    app.kernel
        .slots
        .get(&EMBEDS)
        .entries
        .iter()
        .filter(|(_, e)| &*e.plugin_id == plugin)
        .map(|(id, e)| (id.clone(), e.phase.version_hash()))
        .collect()
}
