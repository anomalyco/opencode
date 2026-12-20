//! Validate an embed request and allocate its plugin-owned entry and browser tab.

use std::collections::VecDeque;
use std::rc::Rc;

use super::host::EmbedsHost;
#[cfg(not(target_arch = "wasm32"))]
use super::machine::{BridgeWait, PendingInbound};
use super::machine::{MAX_EMBEDS_PER_PLUGIN, validate_embed_url, validate_inline_html};
use super::{
    EmbedDocMeta, EmbedEntry, EmbedPhase, EmbedTarget, HtmlInjection, UNAVAILABLE_MSG, bridge,
};

pub(super) struct CreateRequest {
    target: EmbedTarget,
    title: String,
    width: f32,
    height: f32,
    background_color: Option<opencode_plugin_spec::ColorSpec>,
    initial_css: Option<String>,
}

pub(super) fn validate_request(
    opts: opencode_plugin_spec::EmbedCreateOptions,
) -> Result<CreateRequest, String> {
    let target = if let Some(html) = opts.html.as_deref() {
        validate_inline_html(html)?
    } else if let Some(url) = opts.url.as_deref() {
        validate_embed_url(url)?
    } else {
        EmbedTarget::Url("about:blank".to_owned())
    };
    if let Some(css) = opts.css.as_deref()
        && css.len() > bridge::MAX_EMBED_CSS_BYTES
    {
        return Err(format!(
            "Initial CSS exceeds maximum size of {} bytes.",
            bridge::MAX_EMBED_CSS_BYTES
        ));
    }
    Ok(CreateRequest {
        target,
        title: opts.title.unwrap_or_default(),
        width: opts.width.unwrap_or(640.0).clamp(1.0, 8192.0) as f32,
        height: opts.height.unwrap_or(420.0).clamp(1.0, 8192.0) as f32,
        background_color: opts.background_color,
        initial_css: opts.css.filter(|s| !s.is_empty()),
    })
}

fn insert_unavailable(
    host: &mut dyn EmbedsHost,
    plugin_id: Rc<str>,
    vm_id: Option<u64>,
    target: &EmbedTarget,
    title: String,
    background_color: Option<opencode_plugin_spec::ColorSpec>,
    initial_css: Option<String>,
) -> String {
    let embeds = host.embeds_mut();
    let embed_id = embeds.alloc_id();
    let phase = EmbedPhase::Unavailable {
        url: target.display_url().to_owned(),
        title,
        reason: UNAVAILABLE_MSG.to_owned(),
    };
    embeds.entries.insert(embed_id.clone(), new_entry(plugin_id, vm_id, phase, background_color, initial_css));
    embed_id
}

pub(super) fn create_in_host(
    host: &mut dyn EmbedsHost,
    plugin_id: Rc<str>,
    vm_id: Option<u64>,
    req: CreateRequest,
) -> Result<String, String> {
    let CreateRequest { target, title, width, height, background_color, initial_css } = req;
    // Reject if the plugin was stopped or reloaded while CreateAsync was queued.
    if !host.has_vm_live(&plugin_id, vm_id) {
        return Err("Plugin unloaded before embed could be created.".to_owned());
    }
    if host.embeds().count_live_for(&plugin_id) >= MAX_EMBEDS_PER_PLUGIN {
        return Err(format!("Plugin reached the maximum of {MAX_EMBEDS_PER_PLUGIN} active embeds."));
    }
    if host.browser_unsupported() {
        return Ok(insert_unavailable(host, plugin_id, vm_id, &target, title, background_color, initial_css));
    }
    let embed_id = host.embeds_mut().alloc_id();
    let initial_url = match &target {
        EmbedTarget::Url(u) => u.as_str(),
        EmbedTarget::Html { .. } => "about:blank",
    };
    let plugin_name = host.plugin_display_name(&plugin_id);
    let tab_id = host.open_embed_tab(initial_url, &title, &plugin_name, width, height);
    let doc = EmbedDocMeta::new(target.display_url().to_owned(), title);
    let inline = target.inline_html().map(str::to_owned);
    let phase = if host.use_mock_browser() {
        EmbedPhase::Ready { tab_id, doc, inline_html: inline }
    } else {
        EmbedPhase::Loading { tab_id, doc, html: HtmlInjection::from_inline(inline) }
    };
    let embeds = host.embeds_mut();
    embeds.tab_to_embed.insert(tab_id, embed_id.clone());
    embeds.entries.insert(embed_id.clone(), new_entry(plugin_id, vm_id, phase, background_color, initial_css));
    host.sync_visible_browser_tabs();
    Ok(embed_id)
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
        bridge_wait: BridgeWait::AwaitingSync,
        #[cfg(not(target_arch = "wasm32"))]
        pending_inbound: PendingInbound::default(),
    }
}
