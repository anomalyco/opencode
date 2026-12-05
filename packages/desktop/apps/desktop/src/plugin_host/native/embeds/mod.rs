//! `Embeds` service and `ui.embed` host node: isolated per-plugin live web surfaces
//! (parity with Desktop's `ctx.embeds.View`).
//!
//! Every embed runs in an ephemeral `ContextKind::Private` browser context scoped strictly to
//! its creating plugin (`plugin_id`), with zero access to user cookies, history, extensions, or
//! `file://` URLs. All embeds owned by a plugin are closed automatically on plugin dispose,
//! reload, or window close.

mod bridge;
pub mod machine;
mod poll;
mod view;

use std::cell::RefCell;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_opt_decode, arg_str, arg_val,
    async_method, data_to_val, method, val_to_data,
};
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
use rune::Tx;

pub use machine::{EMBEDS, EmbedEffect, EmbedEntry, EmbedEvent, EmbedPhase, EmbedTarget};
use machine::{MAX_EMBEDS_PER_PLUGIN, PendingEmbedCdpKind, validate_embed_url, validate_inline_html};
#[cfg(not(target_arch = "wasm32"))]
use machine::PendingEmbedCdp;
pub use bridge::take_messages;
pub use poll::{active_mounted_tab_ids, changes, close_all, engine_version, has_any, is_embed_tab, on_engine_tab_closed, on_ime, poll, reap_plugin, version};
pub use view::view;
use super::super::cx::{self, Dep, Request};
use super::super::services::{lazy_signals, with_app};
use super::super::vm::Vmx;
use super::{opt_str_val, vmx_of};
use crate::App;

#[cfg(not(target_arch = "wasm32"))]
const EVAL_TIMEOUT: Duration = Duration::from_secs(10);
const UNAVAILABLE_MSG: &str = "Embedded web surfaces are not available on this build.";

thread_local! {
    /// Buffered `ui.embed` `tab_id`s rendered while executing a plugin surface render.
    static RENDERING_EMBEDS: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
}

/// RAII guard recording which embed `tab_id`s a plugin surface rendered (only committed when the
/// render script actually ran, preserving cached surfaces on memo hits).
pub struct EmbedSurfaceGuard {
    prev: Option<Option<Vec<u64>>>,
}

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

impl Drop for EmbedSurfaceGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            RENDERING_EMBEDS.with(|slot| *slot.borrow_mut() = prev);
        }
    }
}

/// Begins buffering `ui.embed` tab IDs drawn during a plugin surface render.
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

/// Builds the `Embeds` JS service object for VM `vmx`.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "Available", |_, _| {
        cx::read(Dep::EmbedEngine);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let avail = with_app("Embeds.Available", |app| Ok(!app.browser_unsupported()))?;
            Ok(Val::bool(avail))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(Val::bool(false))
        }
    });
    let p_nav = plugin.clone();
    method(ctx, obj, "Navigate", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let url = arg_str(ctx, args, 1)?;
        cx::ask(&p_nav, Request::Embed(EmbedAction::Navigate { id, url }));
        Ok(Val::UNDEFINED)
    });
    let p_reload = plugin.clone();
    method(ctx, obj, "Reload", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        cx::ask(&p_reload, Request::Embed(EmbedAction::Reload { id }));
        Ok(Val::UNDEFINED)
    });
    let p_back = plugin.clone();
    method(ctx, obj, "Back", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        cx::ask(&p_back, Request::Embed(EmbedAction::Back { id }));
        Ok(Val::UNDEFINED)
    });
    let p_fwd = plugin.clone();
    method(ctx, obj, "Forward", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        cx::ask(&p_fwd, Request::Embed(EmbedAction::Forward { id }));
        Ok(Val::UNDEFINED)
    });
    let p_close = plugin.clone();
    method(ctx, obj, "Close", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        cx::ask(&p_close, Request::Embed(EmbedAction::Close { id }));
        Ok(Val::UNDEFINED)
    });
    let p_state = plugin.clone();
    method(ctx, obj, "State", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        cx::read(Dep::Embed(p_state.clone(), id.clone()));
        let data = with_app("Embeds.State", |app| {
            let embeds = app.kernel.slots.get(&EMBEDS);
            Ok(embeds
                .get_owned(&p_state, &id)
                .map_or_else(|| EmbedPhase::Closed.to_data(), |e| e.phase.to_data()))
        })?;
        Ok(data_to_val(ctx, &data))
    });
    async_method(ctx, obj, "CreateAsync", create_async)?;
    async_method(ctx, obj, "EvalAsync", eval_async)?;
    let p_css_in = plugin.clone();
    method(ctx, obj, "InsertCss", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let css = arg_str(ctx, args, 1)?;
        if css.len() > bridge::MAX_EMBED_CSS_BYTES {
            return Ok(Val::NULL);
        }
        let key = with_app("Embeds.InsertCss", |app| {
            let embeds = app.kernel.slots.get(&EMBEDS);
            let Some(entry) = embeds.get_owned(&p_css_in, &id) else { return Ok(None) };
            let used: usize = entry.injected_css.values().map(String::len).sum();
            if entry.phase.tab_id().is_none()
                || entry.injected_css.len() >= bridge::MAX_CSS_PER_EMBED
                || used.saturating_add(css.len()) > bridge::MAX_TOTAL_CSS_BYTES_PER_EMBED
            {
                return Ok(None);
            }
            Ok(Some(embeds.alloc_css_key()))
        })?;
        if let Some(ref k) = key {
            cx::ask(&p_css_in, Request::Embed(EmbedAction::InsertCss { id, key: k.clone(), css }));
        }
        Ok(opt_str_val(ctx, key.as_deref()))
    });
    let p_css_rm = plugin.clone();
    method(ctx, obj, "RemoveCss", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let key = arg_str(ctx, args, 1)?;
        cx::ask(&p_css_rm, Request::Embed(EmbedAction::RemoveCss { id, key }));
        Ok(Val::UNDEFINED)
    });
    let p_msg = plugin;
    method(ctx, obj, "PostMessage", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let data = val_to_data(ctx, arg_val(args, 1))?;
        let Ok(payload_json) = serde_json::to_string(&data.to_json()) else {
            return Ok(Val::bool(false));
        };
        if payload_json.len() > bridge::MAX_EMBED_MSG_BYTES {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Embeds.PostMessage", |app| {
            Ok(app
                .kernel
                .slots
                .get(&EMBEDS)
                .get_owned(&p_msg, &id)
                .and_then(|e| e.phase.tab_id())
                .is_some())
        })?;
        if ok {
            cx::ask(&p_msg, Request::Embed(EmbedAction::PostMessage { id, payload_json }));
        }
        Ok(Val::bool(ok))
    });
    async_method(ctx, obj, "CaptureAsync", bridge::capture_async)?;
    let msg_sig = bridge::build_message_signal(ctx, vmx)?;
    let k_msg = ctx.key("Message");
    ctx.obj_set(obj, k_msg, msg_sig);
    lazy_signals(ctx, vmx, obj, "Embeds", &["Changed"])
}

fn caller_identity(ctx: &HostCtx<'_>) -> JsResult<(String, Option<u64>)> {
    let vmx = vmx_of(ctx).ok_or_else(|| JsError::runtime("the plugin host isn't set up"))?;
    let vm = vmx.vm.get();
    Ok((vmx.half.id.to_string(), (vm != 0).then_some(vm)))
}

fn defer_to_owner(app: &App, f: impl FnOnce(&mut App, &mut Tx) + Send + 'static) {
    if let Some(parent) = crate::plugin_host::aux_windows::parent_app(app) {
        parent.update(move |s: &mut App, tx: &mut Tx| f(s, tx));
    } else {
        app.later(Box::new(f));
    }
}

fn create_async(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let opts: opencode_plugin_spec::EmbedCreateOptions =
        arg_opt_decode(ctx, args, 0, "Embeds.CreateAsync")?;
    let (plugin_id, vm_id) = caller_identity(ctx)?;
    let target = if let Some(html) = opts.html.as_deref() {
        validate_inline_html(html)
    } else if let Some(url) = opts.url.as_deref() {
        validate_embed_url(url)
    } else {
        Ok(EmbedTarget::Url("about:blank".to_owned()))
    };
    let target = match target {
        Ok(t) => t,
        Err(err) => {
            done.reject(err);
            return Ok(());
        }
    };
    if let Some(css) = opts.css.as_deref()
        && css.len() > bridge::MAX_EMBED_CSS_BYTES
    {
        done.reject(format!(
            "Initial CSS exceeds maximum size of {} bytes.",
            bridge::MAX_EMBED_CSS_BYTES
        ));
        return Ok(());
    }
    let title = opts.title.unwrap_or_default();
    let width = opts.width.unwrap_or(640.0).clamp(1.0, 8192.0) as f32;
    let height = opts.height.unwrap_or(420.0).clamp(1.0, 8192.0) as f32;
    let background_color = opts.background_color;
    let initial_css = opts.css.filter(|s| !s.is_empty());
    with_app("Embeds.CreateAsync", |app| {
        defer_to_owner(app, move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            match create_in_app(s, Rc::from(plugin_id), vm_id, target, title, width, height, background_color, initial_css) {
                Ok(embed_id) => {
                    crate::plugin_host::bump();
                    done.complete(Data::String(embed_id));
                }
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn create_in_app(
    s: &mut App,
    plugin_id: Rc<str>,
    vm_id: Option<u64>,
    target: EmbedTarget,
    title: String,
    width: f32,
    height: f32,
    background_color: Option<opencode_plugin_spec::ColorSpec>,
    initial_css: Option<String>,
) -> Result<String, String> {
    // Reject if the plugin was stopped or reloaded while CreateAsync was queued.
    let still_live = s.plugins.list.iter().any(|pl| {
        pl.half.id == plugin_id && pl.running() && pl.script().and_then(|sc| sc.vm_id()) == vm_id
    });
    if !still_live {
        return Err("Plugin unloaded before embed could be created.".to_owned());
    }
    if s.kernel.slots.get(&EMBEDS).count_live_for(&plugin_id) >= MAX_EMBEDS_PER_PLUGIN {
        return Err(format!("Plugin reached the maximum of {MAX_EMBEDS_PER_PLUGIN} active embeds."));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let embed_id = s.kernel.slots.get_mut(&EMBEDS).alloc_id();
        if s.browser_unsupported() {
            let phase = EmbedPhase::Unavailable {
                url: target.display_url().to_owned(),
                title,
                reason: UNAVAILABLE_MSG.to_owned(),
            };
            s.kernel
                .slots
                .get_mut(&EMBEDS)
                .entries
                .insert(embed_id.clone(), new_entry(plugin_id, vm_id, phase, background_color, initial_css));
            return Ok(embed_id);
        }
        let initial_url = match &target {
            EmbedTarget::Url(u) => u.as_str(),
            EmbedTarget::Html { .. } => "about:blank",
        };
        let plugin_name = s
            .plugins
            .list
            .iter()
            .find(|pl| pl.half.id == plugin_id)
            .map(|pl| pl.manifest.name.as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&plugin_id)
            .to_owned();
        let tab_id = if s.use_mock_browser() {
            let id = s.workspace_panes.browser.host.insert_mock_tab(
                initial_url,
                &title,
                browser_pane::EngineStatus::Ready,
            );
            s.workspace_panes.browser.host.set_mock_history(id, false, false);
            id
        } else {
            s.workspace_panes.browser.host.open_tab_with_context(
                initial_url,
                Vec::new(),
                browser_pane::ContextKind::Private,
                false,
                true,
            )
        };
        s.workspace_panes
            .browser
            .host
            .set_tab_driver(tab_id, browser_pane::TabDriver::plugin(&plugin_name));
        let scale = crate::windows::view_scale(s);
        s.workspace_panes.browser.host.embed_resize(tab_id, width, height, scale);
        let phase = if s.use_mock_browser() {
            EmbedPhase::Ready {
                tab_id,
                url: target.display_url().to_owned(),
                title,
                inline_html: target.inline_html().map(str::to_owned),
                can_go_back: false,
                can_go_forward: false,
            }
        } else {
            EmbedPhase::Loading {
                tab_id,
                url: target.display_url().to_owned(),
                title,
                pending_html: target.inline_html().map(str::to_owned),
                html_injected: false,
                can_go_back: false,
                can_go_forward: false,
            }
        };
        let embeds = s.kernel.slots.get_mut(&EMBEDS);
        embeds.tab_to_embed.insert(tab_id, embed_id.clone());
        embeds.entries.insert(embed_id.clone(), new_entry(plugin_id, vm_id, phase, background_color, initial_css));
        s.sync_visible_browser_tabs();
        Ok(embed_id)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (width, height);
        let embeds = s.kernel.slots.get_mut(&EMBEDS);
        let embed_id = embeds.alloc_id();
        let phase = EmbedPhase::Unavailable {
            url: target.display_url().to_owned(),
            title,
            reason: UNAVAILABLE_MSG.to_owned(),
        };
        embeds.entries.insert(embed_id.clone(), new_entry(plugin_id, vm_id, phase, background_color, initial_css));
        Ok(embed_id)
    }
}

fn eval_async(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let embed_id = arg_str(ctx, args, 0)?;
    let js = arg_str(ctx, args, 1)?;
    let (plugin_id, _) = caller_identity(ctx)?;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (embed_id, js, plugin_id);
        done.reject(UNAVAILABLE_MSG);
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    with_app("Embeds.EvalAsync", |app| {
        defer_to_owner(app, move |s: &mut App, _: &mut Tx| {
            let tab_id = {
                let embeds = s.kernel.slots.get(&EMBEDS);
                match embeds.get_owned(&plugin_id, &embed_id) {
                    Some(entry) => match entry.phase.tab_id() {
                        Some(tid) => tid,
                        None => {
                            return done.reject(format!(
                                "Embed {embed_id} is not backed by an active web surface ({}).",
                                entry.phase.status()
                            ));
                        }
                    },
                    None => {
                        return done.reject(format!(
                            "Embed {embed_id} was not found or belongs to another plugin."
                        ));
                    }
                }
            };
            if !s.workspace_panes.browser.host.has_live_sidecar() {
                return done.reject("Embedded web engine is not running yet.");
            }
            s.workspace_panes.browser.host.freeze_tab(tab_id, false);
            let params = serde_json::json!({
                "expression": js,
                "returnByValue": true,
                "awaitPromise": true,
            });
            match s
                .workspace_panes
                .browser
                .host
                .send_cdp(tab_id, "Runtime.evaluate".to_owned(), params, None)
            {
                Ok(req_id) => {
                    s.kernel.slots.get_mut(&EMBEDS).pending_cdp.insert(
                        req_id,
                        PendingEmbedCdp {
                            embed_id,
                            tab_id,
                            deadline: Instant::now() + EVAL_TIMEOUT,
                            kind: PendingEmbedCdpKind::Eval(done),
                        },
                    );
                }
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })
}

fn new_entry(
    plugin_id: Rc<str>,
    vm_id: Option<u64>,
    phase: EmbedPhase,
    background_color: Option<opencode_plugin_spec::ColorSpec>,
    initial_css: Option<String>,
) -> EmbedEntry {
    let mut injected_css = std::collections::BTreeMap::new();
    if let Some(css) = initial_css {
        injected_css.insert("css-0".to_owned(), css);
    }
    EmbedEntry {
        plugin_id,
        vm_id,
        phase,
        background_color,
        injected_css,
        pending_messages: Vec::new(),
        #[cfg(not(target_arch = "wasm32"))]
        synced_ready: false,
        #[cfg(not(target_arch = "wasm32"))]
        next_msg_poll: None,
    }
}

/// Applies a queued `EmbedAction` from plugin `plugin` onto `app` (strictly plugin-scoped).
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
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(tab_id) = ready_tab {
                bridge::dispatch_insert_css(app, tab_id, &key, &css);
            }
            #[cfg(target_arch = "wasm32")]
            let _ = ready_tab;
            return;
        }
        EmbedAction::RemoveCss { id, key } => {
            let tab_id = {
                let embeds = app.kernel.slots.get_mut(&EMBEDS);
                let Some(entry) = embeds.get_owned_mut(plugin, &id) else { return };
                entry.injected_css.remove(&key);
                entry.phase.tab_id()
            };
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(tab_id) = tab_id {
                bridge::dispatch_remove_css(app, tab_id, &key);
            }
            #[cfg(target_arch = "wasm32")]
            let _ = tab_id;
            return;
        }
        EmbedAction::PostMessage { id, payload_json } => {
            let ready_tab = {
                let embeds = app.kernel.slots.get_mut(&EMBEDS);
                let Some(entry) = embeds.get_owned_mut(plugin, &id) else { return };
                if matches!(entry.phase, EmbedPhase::Ready { .. }) {
                    entry.phase.tab_id()
                } else {
                    if entry.pending_messages.len() >= bridge::MAX_PENDING_OUTBOUND_MSGS {
                        entry.pending_messages.remove(0);
                    }
                    entry.pending_messages.push(payload_json.clone());
                    None
                }
            };
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(tab_id) = ready_tab {
                bridge::dispatch_post_message(app, tab_id, &payload_json);
            }
            #[cfg(target_arch = "wasm32")]
            let _ = ready_tab;
            return;
        }
        _ => {}
    }
    let (id, event, remove_after) = match action {
        EmbedAction::Navigate { id, url } => match validate_embed_url(&url) {
            Ok(target) => (id, EmbedEvent::Navigate(target), false),
            Err(error) => (id, EmbedEvent::NavigateRefused { url, error }, false),
        },
        EmbedAction::Reload { id } => (id, EmbedEvent::Reload, false),
        EmbedAction::Back { id } => (id, EmbedEvent::Back, false),
        EmbedAction::Forward { id } => (id, EmbedEvent::Forward, false),
        EmbedAction::Close { id } => (id, EmbedEvent::Close, true),
        EmbedAction::InsertCss { .. } | EmbedAction::RemoveCss { .. } | EmbedAction::PostMessage { .. } => unreachable!(),
    };
    let effects = {
        let embeds = app.kernel.slots.get_mut(&EMBEDS);
        let Some(entry) = embeds.get_owned_mut(plugin, &id) else {
            return;
        };
        let eff = machine::step(&mut entry.phase, event);
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(entry.phase, EmbedPhase::Loading { .. }) {
            entry.synced_ready = false;
        }
        eff
    };
    run_effects(app, &id, effects, tx);
    if remove_after {
        app.kernel.slots.get_mut(&EMBEDS).entries.remove(&id);
    }
}

pub(super) fn run_effects(app: &mut App, embed_id: &str, effects: Vec<EmbedEffect>, tx: &mut Tx) {
    let mut changed = false;
    for effect in effects {
        match effect {
            EmbedEffect::NavigateTab { tab_id, url } => {
                cancel_html_inject_for_tab(app, tab_id);
                #[cfg(not(target_arch = "wasm32"))]
                {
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
                #[cfg(target_arch = "wasm32")]
                let _ = (embed_id, tab_id, url);
            }
            EmbedEffect::ReloadTab(tab_id) => {
                #[cfg(not(target_arch = "wasm32"))]
                app.workspace_panes.browser.host.reload(tab_id);
                #[cfg(target_arch = "wasm32")]
                let _ = tab_id;
            }
            EmbedEffect::BackTab(tab_id) => {
                #[cfg(not(target_arch = "wasm32"))]
                app.workspace_panes.browser.host.back(tab_id);
                #[cfg(target_arch = "wasm32")]
                let _ = tab_id;
            }
            EmbedEffect::ForwardTab(tab_id) => {
                #[cfg(not(target_arch = "wasm32"))]
                app.workspace_panes.browser.host.forward(tab_id);
                #[cfg(target_arch = "wasm32")]
                let _ = tab_id;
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
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if app.workspace_panes.browser.host.tab(tab_id).is_some() {
                        app.workspace_panes.browser.host.close_tab(tab_id);
                    }
                    app.sync_visible_browser_tabs();
                }
            }
            EmbedEffect::EmitChanged => {
                changed = true;
            }
        }
    }
    if changed {
        tx.instant();
        crate::plugin_host::bump();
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
    match app
        .workspace_panes
        .browser
        .host
        .send_cdp(tab_id, "Runtime.evaluate".to_owned(), params, None)
    {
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
            let mut changed = false;
            if let Some(entry) = embeds.entries.get_mut(embed_id) {
                let eff = machine::step(&mut entry.phase, EmbedEvent::HtmlInjectFailed(err));
                changed = eff.iter().any(|e| matches!(e, EmbedEffect::EmitChanged));
            }
            changed
        }
    }
}

fn cancel_html_inject_for_tab(app: &mut App, tab_id: u64) {
    app.kernel.slots.get_mut(&EMBEDS).pending_cdp.retain(|_, p| {
        !(p.tab_id == tab_id && matches!(p.kind, PendingEmbedCdpKind::HtmlInject))
    });
}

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
                PendingEmbedCdpKind::Eval(done) => {
                    done.reject(reason);
                }
                PendingEmbedCdpKind::Capture { done, .. } => {
                    cancelled_capture = true;
                    done.complete(Data::Nil);
                }
                PendingEmbedCdpKind::HtmlInject | PendingEmbedCdpKind::DrainMessages => {}
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if cancelled_capture {
        app.sync_visible_browser_tabs();
    }
    #[cfg(target_arch = "wasm32")]
    let _ = cancelled_capture;
}

