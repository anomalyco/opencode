//! `Embeds` service and `ui.embed` host node: isolated per-plugin live web surfaces
//! (parity with Desktop's `ctx.embeds.View`).
//!
//! Every embed runs in an ephemeral `ContextKind::Private` browser context scoped strictly to
//! its creating plugin (`plugin_id`), with zero access to user cookies, history, extensions, or
//! `file://` URLs. All embeds owned by a plugin are closed automatically on plugin dispose,
//! reload, or window close.
//!
//! On `wasm32`, no CEF sidecar runs in a browser, so this module exposes zero-sized no-op stubs
//! and omits `adapter`, `bridge`, `create`, `host`, `machine`, `poll`, `service`, and `view`.

#[cfg(not(target_arch = "wasm32"))]
mod adapter;
#[cfg(not(target_arch = "wasm32"))]
mod bridge;
#[cfg(not(target_arch = "wasm32"))]
mod create;
#[cfg(not(target_arch = "wasm32"))]
mod host;
#[cfg(not(target_arch = "wasm32"))]
pub mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod poll;
#[cfg(not(target_arch = "wasm32"))]
mod service;
#[cfg(not(target_arch = "wasm32"))]
mod view;

#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::*;

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::js::Data;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
pub use adapter::{apply_action, take_messages};
#[cfg(not(target_arch = "wasm32"))]
use host::{EmbedsHost, TabNav};
#[cfg(not(target_arch = "wasm32"))]
pub use machine::{
    EMBEDS, EmbedDocMeta, EmbedEffect, EmbedEntry, EmbedEvent, EmbedPhase, EmbedTarget, HtmlInjection,
};
#[cfg(not(target_arch = "wasm32"))]
use machine::{BridgeWaitEvent, PendingEmbedCdp, PendingEmbedCdpKind, validate_embed_url};
#[cfg(not(target_arch = "wasm32"))]
pub use poll::{
    active_mounted_tab_ids, changes, close_all, engine_version, has_any, is_embed_tab,
    on_engine_tab_closed, on_ime, poll, reap_plugin, version,
};
#[cfg(not(target_arch = "wasm32"))]
pub use service::build;
#[cfg(not(target_arch = "wasm32"))]
pub use view::view;

#[cfg(not(target_arch = "wasm32"))]
const EVAL_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_arch = "wasm32"))]
const UNAVAILABLE_MSG: &str = "Embedded web surfaces are not available on this build.";

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Buffered `ui.embed` `tab_id`s rendered while executing a plugin surface render.
    static RENDERING_EMBEDS: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
}

/// RAII guard recording which embed `tab_id`s an auxiliary `window:` surface rendered (only
/// committed when the render script actually ran; main-window surfaces track mounts via
/// `El::on_mount` / `El::on_unmount` so inner memo hits cannot clear live embeds).
#[cfg(not(target_arch = "wasm32"))]
pub struct EmbedSurfaceGuard {
    prev: Option<Option<Vec<u64>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl EmbedSurfaceGuard {
    fn finish_host(mut self, host: &dyn EmbedsHost, plugin_id: Rc<str>, surface: &str, executed: bool) {
        let prev = self.prev.take().flatten();
        let buffered = RENDERING_EMBEDS.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), prev));
        if !executed || !surface.starts_with("window:") {
            return;
        }
        let tabs = buffered.unwrap_or_default();
        let key = (plugin_id, surface.to_owned());
        let mut map = host.embeds().surface_embeds.borrow_mut();
        let changed = if tabs.is_empty() {
            map.remove(&key).is_some()
        } else if map.get(&key) != Some(&tabs) {
            map.insert(key, tabs);
            true
        } else {
            false
        };
        drop(map);
        if changed {
            host.wake_untracked();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for EmbedSurfaceGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            RENDERING_EMBEDS.with(|slot| *slot.borrow_mut() = prev);
        }
    }
}

/// Begins buffering `ui.embed` tab IDs drawn during a plugin surface render.
#[cfg(not(target_arch = "wasm32"))]
pub fn begin_surface_render() -> EmbedSurfaceGuard {
    let prev = RENDERING_EMBEDS.with(|slot| slot.borrow_mut().replace(Vec::new()));
    EmbedSurfaceGuard { prev: Some(prev) }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn note_embed_drawn(tab_id: u64) {
    RENDERING_EMBEDS.with(|slot| {
        if let Some(buf) = &mut *slot.borrow_mut()
            && !buf.contains(&tab_id)
        {
            buf.push(tab_id);
        }
    });
}

/// Mutation actions queued via `cx::Request::Embed`.
#[cfg(not(target_arch = "wasm32"))]
pub enum EmbedAction {
    Navigate { id: String, url: String },
    Reload { id: String },
    Back { id: String },
    Forward { id: String },
    Close { id: String },
    InsertCss { id: String, key: String, css: String },
    RemoveCss { id: String, key: String },
    PostMessage { id: String, payload_json: String },
}

#[cfg(not(target_arch = "wasm32"))]
fn step_embed(
    host: &mut dyn EmbedsHost,
    plugin: &str,
    id: &str,
    event: EmbedEvent,
    remove_after: bool,
    tx: &mut Tx,
) {
    let (effects, loading_tab) = {
        let embeds = host.embeds_mut();
        let Some(entry) = embeds.get_owned_mut(plugin, id) else {
            return;
        };
        let eff = machine::step(&mut entry.phase, event);
        let loading_tab = if let EmbedPhase::Loading { tab_id, .. } = &entry.phase {
            entry.synced_ready = false;
            entry.bridge_wait.step(BridgeWaitEvent::Unsynced);
            entry.pending_inbound.clear();
            Some(*tab_id)
        } else {
            if matches!(entry.phase, EmbedPhase::Error { .. }) {
                entry.synced_ready = false;
                entry.bridge_wait.step(BridgeWaitEvent::Unsynced);
                entry.pending_inbound.clear();
            }
            None
        };
        (eff, loading_tab)
    };
    if let Some(tab_id) = loading_tab {
        cancel_drain_for_tab(host, tab_id);
    }
    run_effects(host, id, effects, tx);
    if remove_after {
        host.embeds_mut().entries.remove(id);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_action_on(host: &mut dyn EmbedsHost, plugin: &Rc<str>, action: EmbedAction, tx: &mut Tx) {
    match action {
        EmbedAction::InsertCss { id, key, css } => {
            let ready_tab = {
                let embeds = host.embeds_mut();
                let Some(entry) = embeds.get_owned_mut(plugin, &id) else { return };
                let used: usize = entry.injected_css.iter().filter(|(k, _)| **k != key).map(|(_, v)| v.len()).sum();
                if (entry.injected_css.len() >= bridge::MAX_CSS_PER_EMBED && !entry.injected_css.contains_key(&key))
                    || used.saturating_add(css.len()) > bridge::MAX_TOTAL_CSS_BYTES_PER_EMBED
                {
                    return;
                }
                entry.injected_css.insert(key.clone(), css.clone());
                matches!(entry.phase, EmbedPhase::Ready { .. }).then(|| entry.phase.tab_id()).flatten()
            };
            if let Some(tab_id) = ready_tab {
                bridge::dispatch_insert_css(host, tab_id, &key, &css);
            }
        }
        EmbedAction::RemoveCss { id, key } => {
            let tab_id = {
                let embeds = host.embeds_mut();
                let Some(entry) = embeds.get_owned_mut(plugin, &id) else { return };
                entry.injected_css.remove(&key);
                entry.phase.tab_id()
            };
            if let Some(tab_id) = tab_id {
                bridge::dispatch_remove_css(host, tab_id, &key);
            }
        }
        EmbedAction::PostMessage { id, payload_json } => {
            let ready_tab = {
                let embeds = host.embeds_mut();
                let Some(entry) = embeds.get_owned_mut(plugin, &id) else { return };
                if matches!(entry.phase, EmbedPhase::Ready { .. }) {
                    entry.phase.tab_id()
                } else {
                    if entry.pending_messages.len() >= bridge::MAX_PENDING_OUTBOUND_MSGS {
                        entry.pending_messages.pop_front();
                    }
                    entry.pending_messages.push_back(payload_json.clone());
                    None
                }
            };
            if let Some(tab_id) = ready_tab {
                bridge::dispatch_post_message(host, tab_id, &payload_json);
            }
        }
        EmbedAction::Navigate { id, url } => {
            let event = match validate_embed_url(&url) {
                Ok(target) => EmbedEvent::Navigate(Box::new(target)),
                Err(error) => EmbedEvent::NavigateRefused { url, error },
            };
            step_embed(host, plugin, &id, event, false, tx);
        }
        EmbedAction::Reload { id } => step_embed(host, plugin, &id, EmbedEvent::Reload, false, tx),
        EmbedAction::Back { id } => step_embed(host, plugin, &id, EmbedEvent::Back, false, tx),
        EmbedAction::Forward { id } => step_embed(host, plugin, &id, EmbedEvent::Forward, false, tx),
        EmbedAction::Close { id } => step_embed(host, plugin, &id, EmbedEvent::Close, true, tx),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_tab_nav(host: &mut dyn EmbedsHost, effect: EmbedEffect) {
    let (id, nav) = match effect {
        EmbedEffect::ReloadTab(id) => (id, TabNav::Reload),
        EmbedEffect::BackTab(id) => (id, TabNav::Back),
        EmbedEffect::ForwardTab(id) => (id, TabNav::Forward),
        _ => return,
    };
    host.navigate_history(id, nav);
}

#[cfg(not(target_arch = "wasm32"))]
fn run_effects(host: &mut dyn EmbedsHost, embed_id: &str, effects: Vec<EmbedEffect>, tx: &mut Tx) {
    let mut changed = false;
    for effect in effects {
        match effect {
            EmbedEffect::NavigateTab { tab_id, url } => {
                cancel_html_inject_for_tab(host, tab_id);
                cancel_drain_for_tab(host, tab_id);
                if host.navigate_tab(tab_id, &url)
                    && let Some(entry) = host.embeds_mut().entries.get_mut(embed_id)
                    && entry.phase.pending_html().is_some()
                {
                    let _ = machine::step(&mut entry.phase, EmbedEvent::HtmlInjected);
                    changed = true;
                }
            }
            eff @ (EmbedEffect::ReloadTab(_) | EmbedEffect::BackTab(_) | EmbedEffect::ForwardTab(_)) => {
                apply_tab_nav(host, eff);
            }
            EmbedEffect::CloseTab(tab_id) => {
                cancel_pending_for_tab(host, tab_id, "Embed closed");
                let embeds = host.embeds_mut();
                embeds.tab_to_embed.remove(&tab_id);
                if embeds.focused_embed_tab == Some(tab_id) {
                    embeds.focused_embed_tab = None;
                }
                embeds.surface_embeds.borrow_mut().retain(|_, ids| {
                    ids.retain(|&x| x != tab_id);
                    !ids.is_empty()
                });
                embeds.remove_mounted_tab(tab_id);
                host.close_tab(tab_id);
                host.sync_visible_browser_tabs();
            }
            EmbedEffect::EmitChanged => changed = true,
        }
    }
    if changed {
        tx.instant();
        host.bump_panels_scope();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn dispatch_html_injection(host: &mut dyn EmbedsHost, embed_id: &str, tab_id: u64, html: &str) -> bool {
    if !host.has_live_sidecar() {
        return false;
    }
    let Ok(encoded) = serde_json::to_string(html) else {
        return false;
    };
    let expr = format!("document.open();document.write({encoded});document.close();true");
    let params = serde_json::json!({ "expression": expr, "returnByValue": true });
    match host.send_cdp(tab_id, "Runtime.evaluate", params) {
        Ok(req_id) => {
            let embeds = host.embeds_mut();
            if let Some(entry) = embeds.entries.get_mut(embed_id) {
                let _ = machine::step(&mut entry.phase, EmbedEvent::HtmlInjectionDispatched);
            }
            embeds.pending_cdp.insert(
                req_id,
                PendingEmbedCdp {
                    embed_id: embed_id.to_owned(),
                    tab_id,
                    deadline: Instant::now() + EVAL_TIMEOUT,
                    kind: PendingEmbedCdpKind::HtmlInject,
                },
            );
            true
        }
        Err(err) => {
            let embeds = host.embeds_mut();
            embeds.entries.get_mut(embed_id).is_some_and(|entry| {
                machine::step(&mut entry.phase, EmbedEvent::HtmlInjectFailed(err))
                    .iter()
                    .any(|e| matches!(e, EmbedEffect::EmitChanged))
            })
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_html_inject_for_tab(host: &mut dyn EmbedsHost, tab_id: u64) {
    host.embeds_mut().pending_cdp.retain(|_, p| {
        !(p.tab_id == tab_id && matches!(p.kind, PendingEmbedCdpKind::HtmlInject))
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_drain_for_tab(host: &mut dyn EmbedsHost, tab_id: u64) {
    if !host
        .embeds_untracked()
        .pending_cdp
        .values()
        .any(|p| p.tab_id == tab_id && matches!(p.kind, PendingEmbedCdpKind::DrainMessages(_)))
    {
        return;
    }
    let mut cancelled = Vec::new();
    host.embeds_mut().pending_cdp.retain(|&req_id, p| {
        if p.tab_id == tab_id && matches!(p.kind, PendingEmbedCdpKind::DrainMessages(_)) {
            cancelled.push(req_id);
            false
        } else {
            true
        }
    });
    for req_id in cancelled {
        host.cancel_cdp(req_id);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_pending_for_tab(host: &mut dyn EmbedsHost, tab_id: u64, reason: &str) {
    let embeds = host.embeds_mut();
    let ids: Vec<u64> = embeds
        .pending_cdp
        .iter()
        .filter(|(_, p)| p.tab_id == tab_id)
        .map(|(k, _)| *k)
        .collect();
    let mut cancelled = Vec::new();
    let mut cancelled_capture = false;
    for req_id in ids {
        if let Some(pending) = embeds.pending_cdp.remove(&req_id) {
            cancelled.push(req_id);
            match pending.kind {
                PendingEmbedCdpKind::Eval(done) => done.reject(reason),
                PendingEmbedCdpKind::Capture { done, .. } => {
                    cancelled_capture = true;
                    done.complete(Data::Nil);
                }
                PendingEmbedCdpKind::HtmlInject | PendingEmbedCdpKind::DrainMessages(_) => {}
            }
        }
    }
    for req_id in cancelled {
        host.cancel_cdp(req_id);
    }
    if cancelled_capture {
        host.sync_visible_browser_tabs();
    }
}
