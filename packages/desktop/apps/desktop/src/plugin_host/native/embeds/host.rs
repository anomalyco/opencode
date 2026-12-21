//! Non-generic, object-safe host boundary for plugin-owned isolated web embeds (`embeds/`).
//!
//! Embed slot reads/writes, browser tab commands, CDP dispatch, and off-thread capture delivery
//! pass through `&dyn EmbedsHost` / `&mut dyn EmbedsHost` so `machine/*`, `bridge`, `create`, and
//! `mod` remain free of desktop-only `App` and `kernel.slots` coupling.

#![forbid(unsafe_code)]

use browser_pane::EngineStatus;
use rune::Tx;

use super::machine::PluginEmbeds;

/// Deferred UI-thread mutation delivered from a background worker onto the owning host.
pub(super) type HostAction = Box<dyn FnOnce(&mut dyn EmbedsHost, &mut Tx) + Send>;

/// Thread-safe handle for scheduling a [`HostAction`] back onto the UI thread.
pub(super) type HostDeliverer = Box<dyn Fn(HostAction) + Send + 'static>;

/// Session-history navigation command forwarded to an embed's browser tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabNav {
    Reload,
    Back,
    Forward,
}

/// Non-generic, object-safe per-window host boundary for plugin-owned web embeds.
pub(super) trait EmbedsHost {
    // --- Feature state slot (preserves tracked vs untracked `StateSlots` reads) ---

    fn embeds(&self) -> &PluginEmbeds;
    fn embeds_untracked(&self) -> &PluginEmbeds;
    fn embeds_mut(&mut self) -> &mut PluginEmbeds;

    // --- Browser engine & tab queries ---

    fn active_mounted_tab_ids(&self) -> Vec<u64>;
    fn has_live_sidecar(&self) -> bool;
    fn engine_status(&self) -> EngineStatus;
    fn has_tab(&self, tab_id: u64) -> bool;
    fn use_mock_browser(&self) -> bool;
    fn browser_unsupported(&self) -> bool;

    // --- Browser tab & CDP commands ---

    fn open_embed_tab(
        &mut self,
        initial_url: &str,
        title: &str,
        plugin_name: &str,
        width: f32,
        height: f32,
    ) -> u64;
    /// Navigates `tab_id` to `url` (or updates the mock page when using the mock browser).
    /// Returns `true` when executed against the mock browser.
    fn navigate_tab(&mut self, tab_id: u64, url: &str) -> bool;
    fn navigate_history(&mut self, tab_id: u64, nav: TabNav);
    fn close_tab(&mut self, tab_id: u64);
    fn freeze_tab(&mut self, tab_id: u64, frozen: bool);
    fn sync_visible_browser_tabs(&mut self);
    fn send_cdp(
        &mut self,
        tab_id: u64,
        method: &str,
        params: serde_json::Value,
    ) -> Result<u64, String>;
    fn cancel_cdp(&mut self, request_id: u64);

    // --- Plugins, theme, media, & scheduling ---

    fn has_vm_live(&self, plugin_id: &str, vm_id: Option<u64>) -> bool;
    fn plugin_display_name(&self, plugin_id: &str) -> String;
    fn dark_palette(&self) -> bool;
    fn add_plugin_image(&self, plugin_id: &str, vm_id: Option<u64>, png_bytes: &[u8]) -> u32;
    fn wake_untracked(&self);
    fn bump_panels_scope(&self);
    fn deliverer(&self) -> HostDeliverer;
}

const _: Option<&dyn EmbedsHost> = None;
