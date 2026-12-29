//! Desktop-only host adapter implementing [`EmbedsHost`] for [`App`], JS caller/deferral glue,
//! and concrete `App` entrypoints matching the `wasm32` stub signatures for `embeds/`.

#![forbid(unsafe_code)]

use std::rc::Rc;

use browser_pane::{ContextKind, EngineStatus, TabDriver};
use opencode_plugin_runtime::js::{Data, HostCtx, JsError, JsResult};
use rune::{Tracked, Tx};

use super::host::{EmbedsHost, HostAction, HostDeliverer, TabNav};
use super::machine::{EMBEDS, PluginEmbeds};
use super::{EmbedAction, EmbedSurfaceGuard};
use crate::App;

impl EmbedsHost for App {
    fn embeds(&self) -> &PluginEmbeds {
        self.kernel.slots.get(&EMBEDS)
    }

    fn embeds_untracked(&self) -> &PluginEmbeds {
        self.kernel.slots.untracked(&EMBEDS)
    }

    fn embeds_mut(&mut self) -> &mut PluginEmbeds {
        self.kernel.slots.get_mut(&EMBEDS)
    }

    fn active_mounted_tab_ids(&self) -> Vec<u64> {
        super::poll::active_mounted_tab_ids(self)
    }

    fn has_live_sidecar(&self) -> bool {
        self.workspace_panes.browser.host.has_live_sidecar()
    }

    fn engine_status(&self) -> EngineStatus {
        self.workspace_panes.browser.host.status()
    }

    fn has_tab(&self, tab_id: u64) -> bool {
        self.workspace_panes.browser.host.tab(tab_id).is_some()
    }

    fn use_mock_browser(&self) -> bool {
        App::use_mock_browser(self)
    }

    fn browser_unsupported(&self) -> bool {
        App::browser_unsupported(self)
    }

    fn open_embed_tab(
        &mut self,
        initial_url: &str,
        title: &str,
        plugin_name: &str,
        width: f32,
        height: f32,
    ) -> u64 {
        let tab_id = if App::use_mock_browser(self) {
            let id = self.workspace_panes.browser.host.insert_mock_tab(
                initial_url,
                title,
                EngineStatus::Ready,
            );
            self.workspace_panes
                .browser
                .host
                .set_mock_history(id, false, false);
            id
        } else {
            self.workspace_panes.browser.host.open_tab_with_context(
                initial_url,
                Vec::new(),
                ContextKind::Private,
                false,
                true,
            )
        };
        self.workspace_panes
            .browser
            .host
            .set_tab_driver(tab_id, TabDriver::plugin(plugin_name));
        let scale = crate::windows::view_scale(self);
        self.workspace_panes
            .browser
            .host
            .embed_resize(tab_id, width, height, scale);
        tab_id
    }

    fn navigate_tab(&mut self, tab_id: u64, url: &str) -> bool {
        if App::use_mock_browser(self) {
            self.workspace_panes
                .browser
                .host
                .set_mock_page(tab_id, url, "");
            true
        } else {
            self.workspace_panes
                .browser
                .host
                .navigate_with_policy(tab_id, url, false);
            false
        }
    }

    fn navigate_history(&mut self, tab_id: u64, nav: TabNav) {
        match nav {
            TabNav::Reload => self.workspace_panes.browser.host.reload(tab_id),
            TabNav::Back => self.workspace_panes.browser.host.back(tab_id),
            TabNav::Forward => self.workspace_panes.browser.host.forward(tab_id),
        }
    }

    fn close_tab(&mut self, tab_id: u64) {
        if self.workspace_panes.browser.host.tab(tab_id).is_some() {
            self.workspace_panes.browser.host.close_tab(tab_id);
        }
    }

    fn freeze_tab(&mut self, tab_id: u64, frozen: bool) {
        self.workspace_panes.browser.host.freeze_tab(tab_id, frozen);
    }

    fn sync_visible_browser_tabs(&mut self) {
        App::sync_visible_browser_tabs(self);
    }

    fn send_cdp(
        &mut self,
        tab_id: u64,
        method: &str,
        params: serde_json::Value,
    ) -> Result<u64, String> {
        self.workspace_panes
            .browser
            .host
            .send_cdp(tab_id, method, params, None)
    }

    fn cancel_cdp(&mut self, request_id: u64) {
        self.workspace_panes.browser.host.cancel_cdp(request_id);
    }

    fn has_vm_live(&self, plugin_id: &str, vm_id: Option<u64>) -> bool {
        self.plugins.list.iter().any(|pl| {
            &*pl.half.id == plugin_id
                && pl.running()
                && pl.script().and_then(|sc| sc.vm_id()) == vm_id
        })
    }

    fn plugin_display_name(&self, plugin_id: &str) -> String {
        self.plugins
            .list
            .iter()
            .find(|pl| &*pl.half.id == plugin_id)
            .map(|pl| pl.manifest.name.as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(plugin_id)
            .to_owned()
    }

    fn dark_palette(&self) -> bool {
        self.plugins.dark.get()
    }

    fn add_plugin_image(&self, plugin_id: &str, vm_id: Option<u64>, png_bytes: &[u8]) -> u32 {
        self.plugins
            .shared
            .images
            .borrow_mut()
            .add_with_vm(plugin_id, vm_id, png_bytes, 0, 0)
    }

    fn wake_untracked(&self) {
        if let Some(w) = Tracked::untracked(&self.waker).as_ref() {
            w();
        }
    }

    fn bump_panels_scope(&self) {
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }

    fn deliverer(&self) -> HostDeliverer {
        let deliver = App::deliverer(self);
        Box::new(move |action: HostAction| {
            deliver(Box::new(move |s: &mut App, tx: &mut Tx| action(s, tx)));
        })
    }
}

impl EmbedSurfaceGuard {
    pub fn finish(self, app: &App, plugin_id: Rc<str>, surface: &str, executed: bool) {
        self.finish_host(app, plugin_id, surface, executed);
    }
}

/// Applies a queued `EmbedAction` from plugin `plugin` onto `app` (strictly plugin-scoped).
pub fn apply_action(app: &mut App, plugin: &Rc<str>, action: EmbedAction, tx: &mut Tx) {
    super::apply_action_on(app, plugin, action, tx);
}

/// Drains all inbound `Embeds.Message` payloads queued for delivery to plugin VMs.
pub fn take_messages(app: &mut App) -> Vec<(Rc<str>, Option<u64>, String, Data)> {
    super::bridge::take_messages(app)
}

pub(super) fn caller_identity(ctx: &HostCtx<'_>) -> JsResult<(String, Option<u64>)> {
    let vmx = super::super::vmx_of(ctx)
        .ok_or_else(|| JsError::runtime("the plugin host isn't set up"))?;
    let vm = vmx.vm.get();
    Ok((vmx.half.id.to_string(), (vm != 0).then_some(vm)))
}

pub(super) fn with_host<R>(
    what: &str,
    f: impl FnOnce(&dyn EmbedsHost) -> JsResult<R>,
) -> JsResult<R> {
    crate::plugin_host::services::with_app(what, |app| f(app))
}

pub(super) fn with_host_opt<R>(f: impl FnOnce(&dyn EmbedsHost) -> R) -> Option<R> {
    crate::plugin_host::cx::with_app(|app| f(app))
}

pub(super) fn defer_on_owner(
    what: &str,
    f: impl FnOnce(&mut dyn EmbedsHost, &mut Tx) + Send + 'static,
) -> JsResult<()> {
    crate::plugin_host::services::with_app(what, |app| {
        if let Some(parent) = crate::plugin_host::aux_windows::parent_app(app) {
            parent.update(move |s: &mut App, tx: &mut Tx| f(s, tx));
        } else {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| f(s, tx)));
        }
        Ok(())
    })
}
