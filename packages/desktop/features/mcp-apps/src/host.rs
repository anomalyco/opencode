//! Object-safe host boundary and pure-data DTOs for MCP Apps.
//!
//! All state, polling, lifecycle, panel-state, and RPC bridge helpers operate on
//! `&dyn McpAppsHost` / `&mut dyn McpAppsHost`. Thin generic `H: McpAppsHost + 'static` bounds
//! appear only at `rune::El` and `browser_pane::BrowserHost` view-callback edges.

use browser_pane::{BrowserHost, EngineStatus, Fault};
use opencode_kernel::AppEnv;
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{El, TextStyle, Tx};

use super::chat::McpAppChat;
use super::state::McpApps;

/// Reactive cell `(id, version)` pair read without subscribing.
pub type CellStamp = (u64, u64);

/// Host-owned reactive cell stamps gating the per-entry scan in `pending_work`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuietHostCells {
    pub mcp_apps: CellStamp,
    pub browser: CellStamp,
    pub checkout: CellStamp,
    pub source: CellStamp,
    pub flags: CellStamp,
    pub sessions_lineage: CellStamp,
    pub tabs: CellStamp,
}

/// Element keys for the host's shared engine download/verify/pause progress card.
#[derive(Clone, Copy, Debug)]
pub struct EngineProgressKeys {
    pub card: &'static str,
    pub mb: &'static str,
    pub track: &'static str,
    pub fill: &'static str,
}

/// Object-safe host boundary required by the native MCP Apps surface.
pub trait McpAppsHost: AppEnv {
    // --- Feature state slot ---

    fn mcp_apps_untracked(&self) -> &McpApps;
    fn try_mcp_apps_untracked(&self) -> Option<&McpApps>;
    fn mcp_apps_mut(&mut self) -> &mut McpApps;
    fn mcp_app_chat_untracked(&self) -> &McpAppChat;
    fn try_mcp_app_chat_untracked(&self) -> Option<&McpAppChat>;
    fn mcp_app_chat_mut(&mut self) -> &mut McpAppChat;
    fn quiet_host_cells(&self) -> QuietHostCells;

    // --- Browser engine & view surface ---

    fn browser_host_untracked(&self) -> &BrowserHost;
    fn browser_host_mut(&mut self) -> &mut BrowserHost;
    fn use_mock_browser(&self) -> bool;
    fn start_browser_install(&mut self);
    fn sync_visible_browser_tabs(&mut self);
    fn is_embed_tab(&self, tab_id: u64) -> bool;
    fn engine_progress_card(
        &self,
        p: &Pal,
        status: &EngineStatus,
        keys: EngineProgressKeys,
    ) -> Option<El>;
    fn engine_fault_text(&self, fault: &Fault) -> String;
    fn surface_instance_id(
        &self,
        kind: u8,
        plugin: &str,
        item: &str,
        node_key: Option<&str>,
    ) -> u64;

    // --- Servers, sessions, & feature flags ---

    fn active_server(&self) -> &ServerKey;
    fn live_server_for_key(&self, server: &ServerKey) -> Option<Server>;
    fn session_dir(&self, server: &ServerKey, session: &str) -> Option<String>;
    fn mcp_apps_enabled(&self, session: &str) -> bool;
    fn mcp_apps_disabled(&self, session: &str) -> bool;
    fn app_version(&self) -> String;
    fn open_external_url(&mut self, tx: &mut Tx, url: &str);
    fn can_send_to(&self, server: &ServerKey) -> bool;
    fn is_active_session(&self, server: &ServerKey, session: &str) -> bool;
    fn session_title(&self, server: &ServerKey, session: &str) -> Option<String>;
    fn toast(&mut self, title: String, body: String);
    /// Whether the open session's composer is on screen and free to show a consent card.
    fn consent_dock_available(&self) -> bool;
    /// The consent card took the composer's place (`open`) or gave it back.
    fn consent_dock_changed(&mut self, open: bool, tx: &mut Tx);
    fn image_cache(&self) -> std::sync::Arc<rune::ImageCache>;

    // --- Side-panel integration ---

    fn side_panel_open(&self) -> bool;
    fn side_tab_visible(&self, key: &str) -> bool;
    fn show_side_tab(&mut self, session: &str, key: &str);
    fn close_side_tab(&mut self, session: &str, key: &str, tx: &mut Tx);
    fn toggle_side_panel(&mut self, tx: &mut Tx);
    fn bump_panels_scope(&mut self);

    // --- Appearance, focus, & scale ---

    fn dark_untracked(&self) -> bool;
    fn panel_scale_untracked(&self) -> f32;
    fn view_scale(&self) -> f32;
    fn parent_visible(&self) -> bool;
    fn ime_blocked_by_focus(&self) -> bool;
    fn blur_composer_and_plugin_fields(&mut self);
    fn loading_shimmer(&self, p: &Pal, label: &str, font: TextStyle) -> El;
}
