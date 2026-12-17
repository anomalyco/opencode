//! `Embeds` service and `ui.embed` host node: isolated per-plugin live web surfaces
//! (parity with Desktop's `ctx.embeds.View`).
//!
//! Every embed runs in an ephemeral `ContextKind::Private` browser context scoped strictly to
//! its creating plugin (`plugin_id`), with zero access to user cookies, history, extensions, or
//! `file://` URLs. All embeds owned by a plugin are closed automatically on plugin dispose,
//! reload, or window close.
//!
//! On `wasm32`, no CEF sidecar runs in a browser, so this module exposes zero-sized no-op stubs
//! and omits `bridge`, `create`, `machine`, `poll`, `service`, and `view`.

#[cfg(not(target_arch = "wasm32"))]
mod bridge;
#[cfg(not(target_arch = "wasm32"))]
mod create;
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
use opencode_plugin_runtime::js::{Data, HostCtx, JsError, JsResult};
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
pub use machine::{
    EMBEDS, EmbedDocMeta, EmbedEffect, EmbedEntry, EmbedEvent, EmbedPhase, EmbedTarget, HtmlInjection,
};
#[cfg(not(target_arch = "wasm32"))]
use machine::{PendingEmbedCdp, PendingEmbedCdpKind, validate_embed_url};
#[cfg(not(target_arch = "wasm32"))]
pub use bridge::take_messages;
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
use super::vmx_of;
#[cfg(not(target_arch = "wasm32"))]
use crate::App;

#[cfg(not(target_arch = "wasm32"))]
const EVAL_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_arch = "wasm32"))]
const UNAVAILABLE_MSG: &str = "Embedded web surfaces are not available on this build.";

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Buffered `ui.embed` `tab_id`s rendered while executing a plugin surface render.
    static RENDERING_EMBEDS: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
}

/// RAII guard recording which embed `tab_id`s a plugin surface rendered (only committed when the
/// render script actually ran, preserving cached surfaces on memo hits).
#[cfg(not(target_arch = "wasm32"))]
pub struct EmbedSurfaceGuard {
    prev: Option<Option<Vec<u64>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl EmbedSurfaceGuard {
    pub fn finish(mut self, app: &App, plugin_id: Rc<str>, surface: &str, executed: bool) {
        let prev = self.prev.take().flatten();
        let buffered = RENDERING_EMBEDS.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), prev));
        if !executed {
            return;
        }
        let tabs = buffered.unwrap_or_default();
        let key = (plugin_id, surface.to_owned());
        let mut map = app.kernel.slots.get(&EMBEDS).surface_embeds.borrow_mut();
        let changed = if tabs.is_empty() {
            map.remove(&key).is_some()
        } else if map.get(&key) != Some(&tabs) {
            map.insert(key, tabs);
            true
        } else {
            false
        };
        drop(map);
        if changed && let Some(w) = rune::Tracked::untracked(&app.waker).as_ref() {
            w();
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
fn caller_identity(ctx: &HostCtx<'_>) -> JsResult<(String, Option<u64>)> {
    let vmx = vmx_of(ctx).ok_or_else(|| JsError::runtime("the plugin host isn't set up"))?;
    let vm = vmx.vm.get();
    Ok((vmx.half.id.to_string(), (vm != 0).then_some(vm)))
}

#[cfg(not(target_arch = "wasm32"))]
fn defer_to_owner(app: &App, f: impl FnOnce(&mut App, &mut Tx) + Send + 'static) {
    if let Some(parent) = crate::plugin_host::aux_windows::parent_app(app) {
        parent.update(move |s: &mut App, tx: &mut Tx| f(s, tx));
    } else {
        app.later(Box::new(f));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn step_embed(app: &mut App, plugin: &str, id: &str, event: EmbedEvent, remove_after: bool, tx: &mut Tx) {
    let effects = {
        let embeds = app.kernel.slots.get_mut(&EMBEDS);
        let Some(entry) = embeds.get_owned_mut(plugin, id) else {
            return;
        };
        let eff = machine::step(&mut entry.phase, event);
        if matches!(entry.phase, EmbedPhase::Loading { .. }) {
            entry.synced_ready = false;
        }
        eff
    };
    run_effects(app, id, effects, tx);
    if remove_after {
        app.kernel.slots.get_mut(&EMBEDS).entries.remove(id);
    }
}

/// Applies a queued `EmbedAction` from plugin `plugin` onto `app` (strictly plugin-scoped).
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_action(app: &mut App, plugin: &Rc<str>, action: EmbedAction, tx: &mut Tx) {
    match action {
        EmbedAction::InsertCss { id, key, css } => {
            let ready_tab = {
                let embeds = app.kernel.slots.get_mut(&EMBEDS);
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
                bridge::dispatch_insert_css(app, tab_id, &key, &css);
            }
        }
        EmbedAction::RemoveCss { id, key } => {
            let tab_id = {
                let embeds = app.kernel.slots.get_mut(&EMBEDS);
                let Some(entry) = embeds.get_owned_mut(plugin, &id) else { return };
                entry.injected_css.remove(&key);
                entry.phase.tab_id()
            };
            if let Some(tab_id) = tab_id {
                bridge::dispatch_remove_css(app, tab_id, &key);
            }
        }
        EmbedAction::PostMessage { id, payload_json } => {
            let ready_tab = {
                let embeds = app.kernel.slots.get_mut(&EMBEDS);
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
                bridge::dispatch_post_message(app, tab_id, &payload_json);
            }
        }
        EmbedAction::Navigate { id, url } => {
            let event = match validate_embed_url(&url) {
                Ok(target) => EmbedEvent::Navigate(Box::new(target)),
                Err(error) => EmbedEvent::NavigateRefused { url, error },
            };
            step_embed(app, plugin, &id, event, false, tx);
        }
        EmbedAction::Reload { id } => step_embed(app, plugin, &id, EmbedEvent::Reload, false, tx),
        EmbedAction::Back { id } => step_embed(app, plugin, &id, EmbedEvent::Back, false, tx),
        EmbedAction::Forward { id } => step_embed(app, plugin, &id, EmbedEvent::Forward, false, tx),
        EmbedAction::Close { id } => step_embed(app, plugin, &id, EmbedEvent::Close, true, tx),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_tab_nav(app: &mut App, effect: EmbedEffect) {
    match effect {
        EmbedEffect::ReloadTab(id) => app.workspace_panes.browser.host.reload(id),
        EmbedEffect::BackTab(id) => app.workspace_panes.browser.host.back(id),
        EmbedEffect::ForwardTab(id) => app.workspace_panes.browser.host.forward(id),
        _ => {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_effects(app: &mut App, embed_id: &str, effects: Vec<EmbedEffect>, tx: &mut Tx) {
    let mut changed = false;
    for effect in effects {
        match effect {
            EmbedEffect::NavigateTab { tab_id, url } => {
                cancel_html_inject_for_tab(app, tab_id);
                if app.use_mock_browser() {
                    app.workspace_panes.browser.host.set_mock_page(tab_id, &url, "");
                    if let Some(entry) = app.kernel.slots.get_mut(&EMBEDS).entries.get_mut(embed_id)
                        && entry.phase.pending_html().is_some()
                    {
                        let _ = machine::step(&mut entry.phase, EmbedEvent::HtmlInjected);
                        changed = true;
                    }
                } else {
                    app.workspace_panes.browser.host.navigate_with_policy(tab_id, &url, false);
                }
            }
            eff @ (EmbedEffect::ReloadTab(_) | EmbedEffect::BackTab(_) | EmbedEffect::ForwardTab(_)) => {
                apply_tab_nav(app, eff);
            }
            EmbedEffect::CloseTab(tab_id) => {
                cancel_pending_for_tab(app, tab_id, "Embed closed");
                let embeds = app.kernel.slots.get_mut(&EMBEDS);
                embeds.tab_to_embed.remove(&tab_id);
                if embeds.focused_embed_tab == Some(tab_id) {
                    embeds.focused_embed_tab = None;
                }
                embeds.surface_embeds.borrow_mut().retain(|_, ids| {
                    ids.retain(|&x| x != tab_id);
                    !ids.is_empty()
                });
                if app.workspace_panes.browser.host.tab(tab_id).is_some() {
                    app.workspace_panes.browser.host.close_tab(tab_id);
                }
                app.sync_visible_browser_tabs();
            }
            EmbedEffect::EmitChanged => changed = true,
        }
    }
    if changed {
        tx.instant();
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispatch_html_injection(app: &mut App, embed_id: &str, tab_id: u64, html: &str) -> bool {
    if !app.workspace_panes.browser.host.has_live_sidecar() {
        return false;
    }
    let Ok(encoded) = serde_json::to_string(html) else {
        return false;
    };
    let expr = format!("document.open();document.write({encoded});document.close();true");
    let params = serde_json::json!({ "expression": expr, "returnByValue": true });
    match app.workspace_panes.browser.host.send_cdp(tab_id, "Runtime.evaluate".to_owned(), params, None) {
        Ok(req_id) => {
            let embeds = app.kernel.slots.get_mut(&EMBEDS);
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
            let embeds = app.kernel.slots.get_mut(&EMBEDS);
            embeds.entries.get_mut(embed_id).is_some_and(|entry| {
                machine::step(&mut entry.phase, EmbedEvent::HtmlInjectFailed(err))
                    .iter()
                    .any(|e| matches!(e, EmbedEffect::EmitChanged))
            })
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_html_inject_for_tab(app: &mut App, tab_id: u64) {
    app.kernel.slots.get_mut(&EMBEDS).pending_cdp.retain(|_, p| {
        !(p.tab_id == tab_id && matches!(p.kind, PendingEmbedCdpKind::HtmlInject))
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn cancel_pending_for_tab(app: &mut App, tab_id: u64, reason: &str) {
    let embeds = app.kernel.slots.get_mut(&EMBEDS);
    let ids: Vec<u64> = embeds
        .pending_cdp
        .iter()
        .filter(|(_, p)| p.tab_id == tab_id)
        .map(|(k, _)| *k)
        .collect();
    let mut cancelled_capture = false;
    for req_id in ids {
        if let Some(pending) = embeds.pending_cdp.remove(&req_id) {
            match pending.kind {
                PendingEmbedCdpKind::Eval(done) => done.reject(reason),
                PendingEmbedCdpKind::Capture { done, .. } => {
                    cancelled_capture = true;
                    done.complete(Data::Nil);
                }
                PendingEmbedCdpKind::HtmlInject | PendingEmbedCdpKind::DrainMessages => {}
            }
        }
    }
    if cancelled_capture {
        app.sync_visible_browser_tabs();
    }
}
