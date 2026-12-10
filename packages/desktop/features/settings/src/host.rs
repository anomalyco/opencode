//! Object-safe host boundary, process-wide configuration, and lightweight DTOs for
//! `opencode-feature-settings`.
//!
//! Every state machine, search index, key handler, job dispatcher, and poll entrypoint in this
//! crate operates on `&dyn SettingsHost` / `&mut dyn SettingsHost`. Thin generic bounds
//! (`H: SettingsHost + 'static` or `H: SettingsHost + PopupHost + 'static`) appear strictly at
//! `rune::El` view/callback boundaries and delegate in 1 line to non-generic functions.

use std::sync::OnceLock;

use opencode_kit::integration::{Integration, McpServer};
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_servers::ServerConn;
use opencode_servers::health::Health;
use opencode_servers::settings::Availability;
use opencode_kit::wire_error::WireError;
use opencode_ui::keymap::Section as KeymapSection;
use rune::{Chord, El, Tx, el, icon};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;
use opencode_kit::model::Model;

use crate::Settings;
use crate::jobs::SettingsJob;
use crate::pages;
use crate::types::{ReduceMotion, TabLayout, TextRenderer};

/// Process-wide configuration registered once at startup by the host binary.
#[derive(Clone, Copy)]
pub struct SettingsConfig {
    pub build_channel: &'static str,
    pub build_version: &'static str,
}

const DEFAULT_CONFIG: SettingsConfig = SettingsConfig {
    build_channel: "local",
    build_version: "0.0.0",
};

static CONFIG: OnceLock<SettingsConfig> = OnceLock::new();

/// Registers the host's build channel and version fallback.
/// Call once at startup before reading build metadata.
pub fn configure(config: SettingsConfig) {
    CONFIG.set(config).ok();
}

pub fn build_channel() -> &'static str {
    CONFIG.get().map_or(DEFAULT_CONFIG.build_channel, |c| c.build_channel)
}

pub fn build_version() -> &'static str {
    CONFIG.get().map_or(DEFAULT_CONFIG.build_version, |c| c.build_version)
}

/// One connected or available provider row in Settings › Providers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub integration: Option<String>,
}

/// One host command entry listed in Settings › Shortcuts.
#[derive(Clone, Debug)]
pub struct CommandItem {
    pub id: &'static str,
    pub title: String,
    pub section: Option<KeymapSection>,
    pub chord: Option<Chord>,
    pub has_keys: bool,
    /// The command whose keybind it shares (a plugin's `follows`).
    pub follows: Option<&'static str>,
}

/// One plugin-contributed search row indexed by Settings search.
#[derive(Clone, Debug)]
pub struct PluginSearchItem {
    pub owner: String,
    pub page: String,
    pub id: String,
    pub title: String,
    pub description: String,
    pub keywords: String,
}

/// Metadata for a plugin-contributed page shown in the Settings rail.
#[derive(Clone, Debug)]
pub struct PluginPageMeta {
    pub id: String,
    pub title: String,
    pub icon: rune::IconSource,
    /// Placed in the final group before Experimental and About.
    pub in_about_group: bool,
    /// Placed at the end of the server group (e.g. Pairing).
    pub in_server_group: bool,
}

/// An HTTP server added by address (`servers.json` / global `server.list`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpServer {
    pub url: String,
    pub password: Option<String>,
    pub name: Option<String>,
}

impl HttpServer {
    /// `serverName`: its name, else its address without the scheme.
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            self.url
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .trim_end_matches('/')
                .to_owned()
        })
    }
}

/// Descriptor for a plugin-contributed server in Settings › Servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginServerInfo {
    pub key: String,
    pub name: String,
    pub label: String,
    pub listed: bool,
    pub state_name: &'static str,
}

/// Where a server in Settings' inventory comes from.
#[derive(Clone, Debug)]
pub enum ServerKind {
    /// The app's own server (`"sidecar"`).
    Own { address: String },
    /// Added by address.
    Http(HttpServer),
    /// Listed by a plugin's server source (`<plugin>:<id>`).
    Plugin(PluginServerInfo),
}

/// One server as Settings shows it (`SettingsServer`).
#[derive(Clone, Debug)]
pub struct ServerEntry {
    pub key: ServerKey,
    pub name: String,
    pub kind: ServerKind,
    /// Its listed connection; a plugin's has one only while its plugin reports it ready.
    pub connection: Option<ServerConn>,
    pub health: Option<Health>,
    pub availability: Availability,
}

impl ServerEntry {
    /// The address its row shows: the connection's, or what the app's own server answers on.
    pub fn address(&self) -> String {
        match (&self.kind, &self.connection) {
            (ServerKind::Own { address }, _) => address.clone(),
            (_, Some(c)) => c.http().map(|h| h.url.clone()).unwrap_or_default(),
            (ServerKind::Http(s), None) => s.url.clone(),
            (ServerKind::Plugin(_), None) => String::new(),
        }
    }
}

/// Version and contributor count shown on Settings › About.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AboutInfo {
    pub version: String,
    pub other_contributors: u32,
}

impl Default for AboutInfo {
    fn default() -> Self {
        Self {
            version: build_version().to_owned(),
            other_contributors: pages::about::FALLBACK_OTHERS,
        }
    }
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
    /// State of the `env_secrets` server flag for `server`: `None` while loading, `Some(true)`
    /// when enabled, `Some(false)` when disabled/unsupported (`opencode#68325`).
    fn env_secrets_flag(&self, server: &ServerKey) -> Option<bool> {
        let _ = server;
        None
    }
    /// The folder the window's server was started in (`GET /api/location`), once it's known.
    fn server_directory(&self) -> Option<&str> {
        None
    }
    fn set_zoom_level(&mut self, level: f32) {
        let _ = level;
    }
    fn tab_layout(&self) -> TabLayout {
        self.settings().tab_layout
    }
    fn set_tab_layout(&mut self, layout: TabLayout, tx: &mut Tx) {
        let _ = tx;
        let before = self.settings().to_json();
        self.settings_mut().tab_layout = layout;
        crate::persist_settings_diff(self.persists(), &before, self.settings());
    }
    /// Reconciles the shell layout and navigation snapshot after Organize or Navigation changes.
    fn sync_tab_layout(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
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
    fn set_theme(&mut self, id: &str, tx: &mut Tx) {
        tx.instant();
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
    fn play_sound(&mut self, id: &str) {
        let _ = id;
    }
    fn developer_section(&self, p: &Pal) -> Option<El> {
        let _ = p;
        None
    }

    // ── About & copy feedback ─────────────────────────────────────────────────────────────────

    fn about_info(&self) -> AboutInfo {
        AboutInfo::default()
    }
    /// Optional host-provided random value in `[0, 1)` so About's wordmark can share a seeded
    /// proof-run RNG stream; `None` uses the crate's local xorshift64* stream.
    fn about_random_unit(&self, seed: u64) -> Option<f64> {
        let _ = seed;
        None
    }
    fn on_wordmark_tick(&mut self, now: f64, letters: &str) {
        let _ = (now, letters);
    }
    fn is_copied(&self, key: &str) -> bool {
        let _ = key;
        false
    }
    fn mark_copied(&mut self, key: &str, tx: &mut Tx) {
        let _ = (key, tx);
    }

    // ── Providers & Models ────────────────────────────────────────────────────────────────────

    fn sync_catalogs(&mut self, dir: Option<&str>) {
        let _ = dir;
    }
    fn integrations(&self, dir: Option<&str>) -> Option<&[std::sync::Arc<Integration>]> {
        let _ = dir;
        None
    }
    fn provider_rows(&self, dir: Option<&str>) -> Vec<ProviderRow> {
        let _ = dir;
        Vec::new()
    }
    fn open_connect(&mut self, provider: Option<&str>, from_settings: bool, tx: &mut Tx) {
        let _ = (provider, from_settings, tx);
    }
    fn models(&self) -> &[Model] {
        &[]
    }
    fn model_visible(&self, model: &Model) -> bool {
        !model.hidden()
    }
    fn set_model_visibility(&mut self, key: &str, visible: bool) {
        let _ = (key, visible);
    }

    // ── MCP & Extensions ──────────────────────────────────────────────────────────────────────

    fn sync_mcp(&mut self, dir: &str) {
        let _ = dir;
    }
    fn mcp_servers(&self, dir: &str) -> Option<&[McpServer]> {
        let _ = dir;
        None
    }
    fn mcp_row_trailing(&self, p: &Pal, dir: &str, server: &McpServer) -> El {
        let _ = (p, dir, server);
        el()
    }

    // ── Plugins ───────────────────────────────────────────────────────────────────────────────

    fn wake_settings_plugins(&mut self) {}
    fn plugin_pages(&self) -> Vec<PluginPageMeta> {
        Vec::new()
    }
    fn plugin_page_view(&self, p: &Pal, id: &str) -> Option<(String, String, El, Option<El>)> {
        let _ = (p, id);
        None
    }
    fn plugin_sections_for_page(&self, p: &Pal, page_id: &str) -> Vec<El> {
        let _ = (p, page_id);
        Vec::new()
    }
    fn plugin_extensions_section(&self, p: &Pal) -> Option<El> {
        let _ = p;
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
    fn has_command(&self, id: &str) -> bool {
        let _ = id;
        false
    }
    fn run_command(&mut self, id: &str, tx: &mut Tx) {
        let _ = (id, tx);
    }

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
    fn apply_project(&mut self, updated: Project) {
        let _ = updated;
    }
    fn touch_project(&mut self, id: &str) {
        let _ = id;
    }
    fn hide_project(&mut self, id: &str, tx: &mut Tx) {
        let _ = (id, tx);
    }
    fn project_has_unread(&self, project: &Project) -> bool {
        let _ = project;
        false
    }
    fn clear_project_notifications(&mut self, project: &Project, tx: &mut Tx) {
        let _ = (project, tx);
    }
    fn open_project_dialog(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
    fn project_badge(&self, p: &Pal, project: Option<&Project>, label: &str) -> El {
        let _ = (project, label);
        icon(&ic::FOLDER, 16.0).color(p.icon_muted)
    }
    fn project_avatar_image(&self, p: &Pal, project: &Project, size: f32) -> El {
        let _ = project;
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
    fn reveal_path(&self, dir: &str) -> Result<(), String> {
        let _ = dir;
        Err("reveal unavailable".into())
    }
    fn list_worktrees(&mut self, project_id: &str) {
        let _ = project_id;
    }
    fn project_worktrees(&self, project_id: &str, directory: &str) -> Vec<String> {
        let _ = (project_id, directory);
        Vec::new()
    }
    fn sessions(&self) -> &[SessionInfo] {
        &[]
    }
    fn active_session_directory(&self) -> Option<String> {
        None
    }

    // ── Servers ───────────────────────────────────────────────────────────────────────────────

    fn servers_inventory(&self) -> Vec<ServerEntry> {
        vec![pages::servers::inventory::fallback_own()]
    }
    fn server_health(&self, key: &ServerKey) -> Option<Health> {
        let _ = key;
        None
    }
    fn desired_server_key(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    fn active_server_key(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    fn is_server_listed(&self, key: &ServerKey) -> bool {
        key.is_sidecar()
    }
    fn switch_server(&mut self, key: &ServerKey) {
        let _ = key;
    }
    fn retry_server_health(&mut self, tx: &mut Tx) -> Option<u64> {
        let _ = tx;
        None
    }
    fn server_health_retry_resolved(&self, waiter: u64) -> bool {
        let _ = waiter;
        false
    }
    fn open_server_dialog(&mut self, edit_url: Option<&str>, tx: &mut Tx) {
        let _ = (edit_url, tx);
    }
    /// Remove… on a saved server: asks before the server at `url` goes.
    fn ask_remove_http_server(&mut self, url: &str, tx: &mut Tx) {
        let _ = (url, tx);
    }
    fn server_is_hidden(&self, key: &ServerKey) -> bool {
        let _ = key;
        false
    }
    fn server_can_hide(&self, key: &ServerKey) -> bool {
        let _ = key;
        false
    }
    fn set_server_hidden(&mut self, key: &ServerKey, hidden: bool, tx: &mut Tx) {
        let _ = (key, hidden, tx);
    }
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
    fn set_disable_local_server(&mut self, disabled: bool, tx: &mut Tx) {
        let _ = (disabled, tx);
    }
    fn server_add_menu_items(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn run_server_add_menu_item(&mut self, key: &str, tx: &mut Tx) {
        let _ = (key, tx);
    }
    fn plugin_server_row(&self, p: &Pal, key: &str) -> Option<El> {
        let _ = (p, key);
        None
    }
    fn can_page_sign_out(&self) -> bool {
        false
    }
    fn is_page_server(&self, url: &str) -> bool {
        let _ = url;
        false
    }
    fn page_sign_out(&mut self) {}
    /// Invoked after `SetServerShell` saves a server's terminal shell preference so cached shell
    /// detection in other surfaces can invalidate.
    fn on_server_shell_changed(&mut self, key: &ServerKey) {
        let _ = key;
    }

    // ── Shell navigation, focus, toasts, jobs & overlays ──────────────────────────────────────

    /// Prepares the host before Settings opens (closes pickers/switcher, blurs composer).
    fn before_settings_open(&mut self) {}
    /// Handles project-navigation back-stack before closing Settings; returns true if handled.
    fn try_navigate_back_from_settings(&mut self, tx: &mut Tx) -> bool {
        let _ = tx;
        false
    }
    /// Restores focus (e.g. composer or blur) after leaving Settings via Back/Escape.
    fn restore_focus_after_settings_close(&mut self, tx: &mut Tx) {
        tx.blur();
    }
    /// Invoked after `toggle_settings` opens Settings (e.g. focuses `"settings"` over a session).
    fn on_toggle_settings_opened(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
    /// Invoked after persisted settings change so sibling windows can sync live (`opencode#67759`).
    fn on_settings_changed(&mut self) {}
    /// Opens the New navigation Row layout editor dialog (`settings-page.tsx:41-47`, `opencode#67795`).
    fn open_navigation_layout_editor(&mut self, _tx: &mut Tx) {}
    /// Migrates legacy tab groups, pin folders, and Recent pins into `navigation.groups` /
    /// `navigation.pins` on New navigation's first enable (`experimental.tsx:29-65`, `opencode#67795`).
    fn migrate_new_navigation(&mut self) {}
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
    fn spawn_job(&mut self, job: SettingsJob) {
        let _ = job;
    }
}
