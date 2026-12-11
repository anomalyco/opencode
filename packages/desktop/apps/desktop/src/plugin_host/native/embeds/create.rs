//! Validate an embed request and allocate its plugin-owned entry and browser tab.

use std::collections::VecDeque;
use std::rc::Rc;

use opencode_plugin_runtime::js::{Completer, Data, DirectArgs, HostCtx, JsResult, arg_opt_decode};
use rune::Tx;

use super::machine::{MAX_EMBEDS_PER_PLUGIN, validate_embed_url, validate_inline_html};
use super::{
    EMBEDS, EmbedEntry, EmbedPhase, EmbedTarget, UNAVAILABLE_MSG, bridge, caller_identity, defer_to_owner,
};
#[cfg(not(target_arch = "wasm32"))]
use super::{EmbedDocMeta, HtmlInjection};
use crate::App;
use crate::plugin_host::services::with_app;

pub(super) fn create_async(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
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
        done.reject(format!("Initial CSS exceeds maximum size of {} bytes.", bridge::MAX_EMBED_CSS_BYTES));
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
                    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                    done.complete(Data::String(embed_id));
                }
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })
}

fn insert_unavailable(
    s: &mut App,
    plugin_id: Rc<str>,
    vm_id: Option<u64>,
    target: &EmbedTarget,
    title: String,
    background_color: Option<opencode_plugin_spec::ColorSpec>,
    initial_css: Option<String>,
) -> String {
    let embeds = s.kernel.slots.get_mut(&EMBEDS);
    let embed_id = embeds.alloc_id();
    let phase = EmbedPhase::Unavailable {
        url: target.display_url().to_owned(),
        title,
        reason: UNAVAILABLE_MSG.to_owned(),
    };
    embeds.entries.insert(embed_id.clone(), new_entry(plugin_id, vm_id, phase, background_color, initial_css));
    embed_id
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
        if s.browser_unsupported() {
            return Ok(insert_unavailable(s, plugin_id, vm_id, &target, title, background_color, initial_css));
        }
        let embed_id = s.kernel.slots.get_mut(&EMBEDS).alloc_id();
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
        s.workspace_panes.browser.host.set_tab_driver(tab_id, browser_pane::TabDriver::plugin(&plugin_name));
        let scale = crate::windows::view_scale(s);
        s.workspace_panes.browser.host.embed_resize(tab_id, width, height, scale);
        let doc = EmbedDocMeta::new(target.display_url().to_owned(), title);
        let inline = target.inline_html().map(str::to_owned);
        let phase = if s.use_mock_browser() {
            EmbedPhase::Ready { tab_id, doc, inline_html: inline }
        } else {
            EmbedPhase::Loading { tab_id, doc, html: HtmlInjection::from_inline(inline) }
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
        Ok(insert_unavailable(s, plugin_id, vm_id, &target, title, background_color, initial_css))
    }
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
        pending_messages: VecDeque::new(),
        #[cfg(not(target_arch = "wasm32"))]
        synced_ready: false,
        #[cfg(not(target_arch = "wasm32"))]
        next_msg_poll: None,
    }
}
