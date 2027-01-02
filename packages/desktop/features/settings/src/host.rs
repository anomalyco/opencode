//! Object-safe host boundary, process-wide configuration, and lightweight DTOs for
//! `opencode-feature-settings`.
//!
//! Every state machine, search index, key handler, job dispatcher, and poll entrypoint in this
//! crate operates on `&dyn SettingsHost` / `&mut dyn SettingsHost`. Thin generic bounds
//! (`H: SettingsHost + 'static` or `H: SettingsHost + PopupHost + 'static`) appear strictly at
//! `rune::El` view/callback boundaries and delegate in 1 line to non-generic functions.

mod config;
mod dto;

pub use config::{SettingsConfig, build_channel, build_version, configure};
pub use dto::{
    AboutInfo, CommandItem, HttpServer, PluginPageMeta, PluginSearchItem, PluginServerInfo,
    ProviderRow, ServerEntry, ServerKind,
};

use opencode_kit::integration::{Integration, McpServer};
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_servers::health::Health;
use opencode_kit::wire_error::WireError;
use rune::{El, Tx, el, icon};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;
use opencode_kit::model::Model;

use crate::Settings;
use crate::jobs::SettingsJob;
use crate::pages;
use crate::types::{HardwareGpu, ReduceMotion, Renderer, RendererOverride, TextRenderer};

/// One non-bundled GUI plugin row rendered inside the unified `Settings › Extensions › Plugins` card.
pub struct GuiPluginRow {
    pub id: String,
    pub server_id: Option<String>,
    pub local_dir: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub error: Option<String>,
    pub reveal: Option<bool>,
    pub controls: El,
}

/// Object-safe host boundary for the Settings screen, preferences, search, and all built-in pages.
pub trait SettingsHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback + opencode_kernel::AppOverlays {
    fn settings(&self) -> &Settings;
    fn settings_mut(&mut self) -> &mut Settings;
    fn settings_open(&self) -> bool;
    fn set_settings_open(&mut self, open: bool);
    fn settings_pages(&self) -> &pages::State;
    fn settings_pages_mut(&mut self) -> &mut pages::State;

    /// Whether this window may issue mutating requests to the server.
    fn can_write(&self) -> bool {
        false
    }
    /// State of the `mcp_apps` server flag for `server`: `None` while loading or unavailable,
    /// `Some(true)` when enabled, `Some(false)` when disabled.
    fn mcp_apps_flag(&self, _server: &ServerKey) -> Option<bool> {
        None
    }
    /// Invoked after updating the global `experimental.mcp_apps` flag and reloading locations.
    fn on_mcp_apps_changed(&mut self, _server: &ServerKey, _enabled: Option<bool>, _tx: &mut Tx) {}
    /// Whether `server` loads GUI plugins over `/gui/bundle` (remote servers and `wasm32` web).
    fn server_uses_remote_gui_plugins(&self, _server: &ServerKey) -> bool {
        false
    }
    /// State of `remote_gui_plugins` on `server`, or `None` while loading or omitted by older servers.
    fn remote_gui_plugins_flag(&self, _server: &ServerKey) -> Option<bool> {
        None
    }
    /// Invoked after updating the global `experimental.remote_gui_plugins` flag on `server`.
    fn on_remote_gui_plugins_changed(&mut self, _server: &ServerKey, _enabled: Option<bool>, _tx: &mut Tx) {}
    /// Whether any listed server (or the active server) enables the `devices` UI flag.
    fn devices_enabled(&self) -> bool {
        false
    }
    /// State of the `devices` UI flag for `server`: `None` while loading or not yet fetched,
    /// `Some(true)` when enabled, `Some(false)` when disabled.
    fn devices_flag(&self, _server: &ServerKey) -> Option<bool> {
        None
    }
    /// The folder the window's server was started in (`GET /api/location`), once it's known.
    fn server_directory(&self) -> Option<&str> {
        None
    }
    /// Raw user zoom level (without `appearance.fontSize` scale), for Settings › Appearance › Zoom.
    fn zoom_level(&self) -> f32 {
        self.zoom()
    }
    fn set_zoom_level(&mut self, _level: f32) {}
    /// Reconciles the shell layout after Layout or Tab position changes.
    fn sync_tab_layout(&mut self, _tx: &mut Tx) {}
    /// Applies a changed Worktree setting to the open new-session tab.
    fn sync_draft_worktree(&mut self) {}
    fn narrow(&self) -> bool {
        false
    }
    /// Whether the viewport is at least 640 pt wide (`layout.narrow.sm()`).
    fn narrow_sm(&self) -> bool {
        true
    }
    /// Live server base URL when persisting per-server model provider folds.
    fn live_server_base(&self) -> Option<String> {
        None
    }

    // ── Appearance, language, sounds & preferences hooks ──────────────────────────────────────

    fn set_language(&mut self, id: &str) {
        let before = self.settings().to_json();
        self.settings_mut().language = Some(id.to_owned());
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_auto_accept(&mut self, on: bool) {
        let before = self.settings().to_json();
        self.settings_mut().auto_accept = on;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn project_auto_accept(&self, project_id: &str) -> Option<bool> {
        self.settings().project_auto_accept_for("local", project_id)
    }
    fn set_project_auto_accept(&mut self, project_id: &str, value: Option<bool>) {
        let before = self.settings().to_json();
        self.settings_mut().set_project_auto_accept_for("local", project_id, value);
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_pinch_zoom(&mut self, on: bool, tx: &mut Tx) {
        tx.instant();
        let before = self.settings().to_json();
        self.settings_mut().pinch_zoom = on;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_keep_service_running(&mut self, enabled: bool) {
        let before = self.settings().to_json();
        self.settings_mut().keep_service_running = enabled;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_scheme(&mut self, scheme: crate::types::Scheme, tx: &mut Tx) {
        tx.instant();
        let before = self.settings().to_json();
        self.settings_mut().scheme = scheme;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
        tx.set_color_scheme(scheme.color_scheme());
    }
    /// Refreshes disk-backed custom themes (no-op on `wasm32` / hosts without local files).
    fn refresh_custom_themes(&mut self) {}
    fn set_theme(&mut self, id: &str, tx: &mut Tx) {
        tx.instant();
        #[cfg(target_arch = "wasm32")]
        if id != opencode_ui::themes::DEFAULT {
            opencode_ui::themes::retry_load();
        }
        let all = opencode_ui::themes::all();
        let resolved = all.get(opencode_ui::themes::index(id)).map_or_else(|| opencode_ui::themes::DEFAULT.to_owned(), |t| t.id.clone());
        opencode_ui::themes::set_active(&resolved);
        let before = self.settings().to_json();
        self.settings_mut().theme = resolved;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_ui_font(&mut self, index: usize, custom_name: &str, tx: &mut Tx) {
        tx.instant();
        let before = self.settings().to_json();
        let s = self.settings_mut();
        s.ui_font = index.min(crate::types::UI_FONTS.len() - 1);
        s.ui_font_name = custom_name.to_owned();
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_code_font(&mut self, index: usize, custom_name: &str, tx: &mut Tx) {
        tx.instant();
        let before = self.settings().to_json();
        let s = self.settings_mut();
        s.code_font = index.min(crate::types::CODE_FONTS.len() - 1);
        s.code_font_name = custom_name.to_owned();
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn apply_terminal_font(&mut self, index: usize, custom_name: &str) {
        let before = self.settings().to_json();
        let s = self.settings_mut();
        s.terminal_font = index.min(crate::types::TERMINAL_FONTS.len() - 1);
        s.terminal_font_name = custom_name.to_owned();
        crate::persist_settings_diff(self.persists(), &before, self.settings());
        self.on_settings_changed();
    }
    fn set_terminal_font(&mut self, index: usize, custom_name: &str, tx: &mut Tx) {
        tx.instant();
        self.apply_terminal_font(index, custom_name);
    }
    fn set_reduce_motion(&mut self, mode: ReduceMotion) {
        let before = self.settings().to_json();
        self.settings_mut().reduce_motion = mode;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn set_text_renderer(&mut self, renderer: TextRenderer) {
        let before = self.settings().to_json();
        self.settings_mut().text_renderer = renderer;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    fn text_rendering_fallback_reason(&self) -> Option<&'static str> {
        None
    }
    /// Persists Appearance › Renderer. Writes inline rather than delegating to `change_settings`
    /// because `self` inside a default trait method is `&mut Self` where `Self: ?Sized`.
    fn set_renderer(&mut self, renderer: Renderer) {
        let before = self.settings().to_json();
        self.settings_mut().renderer = renderer;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
        self.on_settings_changed();
    }
    /// Active rendering backend backing this window (`Cx::renderer_kind`).
    fn active_renderer(&self) -> rune::RendererKind {
        rune::RendererKind::Gpu
    }
    /// Window-scoped settled rendering tier (`Cx::render_tier`), or `None` while probing /
    /// pending CPU-first handover or in an unclassified runtime.
    fn render_tier(&self) -> Option<rune::RenderTier> {
        opencode_ui::style::render_tier()
    }
    /// Whether this window is settled on a software rendering tier (`SoftwareCpu`, `SoftwareGpu`,
    /// or permanent web `CpuCanvas`). Always `false` on hardware GPUs and pending handover frames.
    fn is_settled_software(&self) -> bool {
        opencode_ui::style::permanent_cpu_canvas()
            || self.render_tier().is_some_and(rune::RenderTier::is_software)
    }
    /// Whether this window has settled on a hardware GPU for GPU-only text renderers (`Slug`).
    fn hardware_gpu(&self) -> HardwareGpu;
    /// Renderer preference captured when this session launched, for restart detection.
    fn launch_renderer(&self) -> Renderer {
        Renderer::default()
    }
    /// Active session override from `RUNE_CPU_FIRST` or `--renderer`, if any.
    fn renderer_override(&self) -> Option<RendererOverride> {
        None
    }
    /// Saves pending state and relaunches the app (`Tx::relaunch`).
    fn relaunch(&mut self, tx: &mut Tx) {
        tx.relaunch();
    }
    fn play_sound(&mut self, _id: &str) {}
    /// Requests browser notification permission from an explicit user gesture when a notification
    /// switch is enabled while permission is undecided (no-op on native platforms).
    fn request_notification_permission(&mut self) {}
    fn developer_section(&self, _p: &Pal) -> Option<El> {
        None
    }

    // ── About & copy feedback ─────────────────────────────────────────────────────────────────

    fn about_info(&self) -> AboutInfo {
        AboutInfo::default()
    }
    /// Optional host-provided random value in `[0, 1)` so About's wordmark can share a seeded
    /// proof-run RNG stream; `None` uses the crate's local xorshift64* stream.
    fn about_random_unit(&self, _seed: u64) -> Option<f64> {
        None
    }
    fn on_wordmark_tick(&mut self, _now: f64, _letters: &str) {}
    fn is_copied(&self, _key: &str) -> bool {
        false
    }
    fn mark_copied(&mut self, _key: &str, _tx: &mut Tx) {}

    // ── Providers & Models ────────────────────────────────────────────────────────────────────

    fn sync_catalogs(&mut self, _dir: Option<&str>) {}
    fn integrations(&self, _dir: Option<&str>) -> Option<&[std::sync::Arc<Integration>]> {
        None
    }
    fn provider_rows(&self, _dir: Option<&str>) -> Vec<ProviderRow> {
        Vec::new()
    }
    fn open_connect(&mut self, _provider: Option<&str>, _from_settings: bool, _tx: &mut Tx) {}
    fn models(&self) -> &[Model] {
        &[]
    }
    fn model_visible(&self, model: &Model) -> bool {
        !model.hidden()
    }
    fn set_model_visibility(&mut self, _key: &str, _visible: bool) {}

    // ── MCP & Extensions ──────────────────────────────────────────────────────────────────────

    fn sync_mcp(&mut self, _dir: &str) {}
    fn mcp_servers(&self, _dir: &str) -> Option<&[McpServer]> {
        None
    }
    fn mcp_row_trailing(&self, _p: &Pal, _dir: &str, _server: &McpServer) -> El {
        el()
    }

    // ── Plugins ───────────────────────────────────────────────────────────────────────────────

    fn wake_settings_plugins(&mut self) {}
    fn plugin_pages(&self) -> Vec<PluginPageMeta> {
        Vec::new()
    }
    fn plugin_page_view(&self, _p: &Pal, _id: &str) -> Option<(String, String, El, Option<El>)> {
        None
    }
    fn plugin_sections_for_page(&self, _p: &Pal, _page_id: &str) -> Vec<El> {
        Vec::new()
    }
    fn gui_plugin_rows(&self, _p: &Pal) -> Vec<GuiPluginRow> {
        Vec::new()
    }
    fn plugin_extensions_section(&self, _p: &Pal) -> Option<El> {
        None
    }
    fn plugin_search_entries(&self) -> Vec<PluginSearchItem> {
        Vec::new()
    }
    fn resolve_plugin_page(&self, page_id: &str) -> (String, Option<String>) {
        (page_id.to_owned(), None)
    }

    // ── Shortcuts / commands ──────────────────────────────────────────────────────────────────

    fn commands_catalog(&self) -> Vec<CommandItem> {
        Vec::new()
    }
    /// Monotonic counter bumped whenever plugin-contributed commands change.
    fn commands_catalog_version(&self) -> u64 {
        0
    }
    fn has_command(&self, _id: &str) -> bool {
        false
    }
    fn run_command(&mut self, _id: &str, _tx: &mut Tx) {}

    // ── Projects & Worktrees ──────────────────────────────────────────────────────────────────

    fn projects(&self) -> &[Project] {
        &[]
    }
    fn used_projects(&self) -> Vec<&Project> {
        self.projects().iter().collect()
    }
    fn other_projects(&self) -> Vec<&Project> {
        Vec::new()
    }
    fn project_at(&self, dir: &str) -> Option<&Project> {
        self.projects().iter().find(|p| p.directory == dir)
    }
    fn apply_project(&mut self, _updated: Project) {}
    fn touch_project(&mut self, _id: &str) {}
    fn hide_project(&mut self, _id: &str, _tx: &mut Tx) {}
    fn project_has_unread(&self, _project: &Project) -> bool {
        false
    }
    fn clear_project_notifications(&mut self, _project: &Project, _tx: &mut Tx) {}
    fn open_project_dialog(&mut self, _tx: &mut Tx) {}
    fn project_badge(&self, p: &Pal, _project: Option<&Project>, _label: &str) -> El {
        icon(&ic::FOLDER, 16.0).color(p.icon_muted)
    }
    fn project_avatar_image(&self, p: &Pal, _project: &Project, size: f32) -> El {
        el().size(size, size).center().child(icon(&ic::FOLDER, 16.0).color(p.icon_muted))
    }
    fn reveal_label(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            opencode_i18n::t!("session.header.reveal.finder")
        } else if cfg!(windows) {
            opencode_i18n::t!("session.header.reveal.fileExplorer")
        } else {
            opencode_i18n::t!("session.header.reveal.containingFolder")
        }
    }
    fn reveal_path(&self, _dir: &str) -> Result<(), String> {
        Err("reveal unavailable".into())
    }
    fn list_worktrees(&mut self, _project_id: &str) {}
    fn project_worktrees(&self, _project_id: &str, _directory: &str) -> Vec<String> {
        Vec::new()
    }
    fn sessions(&self) -> &[SessionInfo] {
        &[]
    }
    fn active_session_directory(&self) -> Option<String> {
        None
    }

    // ── Servers ───────────────────────────────────────────────────────────────────────────────

    fn servers_inventory_stamp(&self) -> [u64; 7] {
        [0; 7]
    }
    fn servers_inventory(&self) -> Vec<ServerEntry> {
        vec![pages::servers::inventory::fallback_own()]
    }
    fn server_health(&self, _key: &ServerKey) -> Option<Health> {
        None
    }
    fn desired_server_key(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    fn active_server_key(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    /// Whether this window can dispatch a ForServer job. Changes must invalidate servers_inventory_stamp.
    fn is_server_attached(&self, key: &ServerKey) -> bool {
        self.is_server_listed(key)
    }
    fn is_server_listed(&self, key: &ServerKey) -> bool {
        key.is_sidecar()
    }
    fn switch_server(&mut self, _key: &ServerKey) {}
    fn retry_server_health(&mut self, _tx: &mut Tx) -> Option<u64> {
        None
    }
    fn server_health_retry_resolved(&self, _waiter: u64) -> bool {
        false
    }
    fn open_server_dialog(&mut self, _edit_url: Option<&str>, _tx: &mut Tx) {}
    /// Runs the sign-in or reconnect recovery action for a signed-out server.
    /// Returns `true` when handled; `false` falls back to Edit server / Servers page.
    fn recover_signed_out_server(&mut self, _key: &ServerKey, _tx: &mut Tx) -> bool {
        false
    }
    /// Remove… on a saved server: asks before the server at `url` goes.
    fn ask_remove_http_server(&mut self, _url: &str, _tx: &mut Tx) {}
    fn server_is_hidden(&self, _key: &ServerKey) -> bool {
        false
    }
    fn server_can_hide(&self, _key: &ServerKey) -> bool {
        false
    }
    fn set_server_hidden(&mut self, _key: &ServerKey, _hidden: bool, _tx: &mut Tx) {}
    /// Whether this run has a controllable local "This computer" server slot.
    fn can_toggle_local_server(&self) -> bool {
        false
    }
    /// Whether the local "This computer" server is currently disabled.
    fn local_server_disabled(&self) -> bool {
        false
    }
    /// Whether the local server is forced disabled for this session via CLI/env override.
    fn local_server_forced_disabled(&self) -> bool {
        false
    }
    /// Disables or re-enables the local "This computer" server at runtime.
    fn set_disable_local_server(&mut self, _disabled: bool, _tx: &mut Tx) {}
    fn server_row_menu_items(&self, _server_key: &str) -> Vec<(String, String, bool)> {
        Vec::new()
    }
    fn run_server_row_menu_item(&mut self, _item_key: &str, _server_key: &str, _tx: &mut Tx) {}
    fn plugin_server_row(&self, _p: &Pal, _key: &str) -> Option<El> {
        None
    }
    fn can_page_sign_out(&self) -> bool {
        false
    }
    fn is_page_server(&self, _url: &str) -> bool {
        false
    }
    fn page_sign_out(&mut self) {}
    /// Invoked after `SetServerShell` saves a server's terminal shell preference so cached shell
    /// detection in other surfaces can invalidate.
    fn on_server_shell_changed(&mut self, _key: &ServerKey) {}

    // ── Shell navigation, focus, toasts, jobs & overlays ──────────────────────────────────────

    /// Prepares the host before Settings opens (closes pickers/switcher, blurs composer).
    fn before_settings_open(&mut self) {}
    /// Restores focus (e.g. composer or blur) after leaving Settings via Back/Escape.
    fn restore_focus_after_settings_close(&mut self, tx: &mut Tx) {
        tx.blur();
    }
    /// Invoked after `toggle_settings` opens Settings (e.g. focuses `"settings"` over a session).
    fn on_toggle_settings_opened(&mut self, _tx: &mut Tx) {}
    /// Invoked after persisted settings change so sibling windows can sync live (`opencode#67759`).
    fn on_settings_changed(&mut self) {}
    /// Opens the New navigation Row layout editor dialog (`settings-page.tsx:41-47`, `opencode#67795`).
    fn open_navigation_layout_editor(&mut self, _tx: &mut Tx) {}
    /// Whether this window is a dedicated popped-out Settings window (`platform.settingsWindow`).
    fn is_settings_window(&self) -> bool {
        false
    }
    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        harness_log::open_url(tx, url);
    }
    fn toast_failed_wire(&mut self, title: String, err: &WireError) {
        self.toast_fail(title, err.to_string());
    }
    /// Schedules an off-thread server request whose [`crate::jobs::SettingsReply`] comes back
    /// through [`crate::jobs::apply_reply`].
    fn spawn_job(&mut self, _job: SettingsJob) {}
}
