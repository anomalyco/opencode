//! Desktop host adapter for `opencode-feature-settings` (`features/settings`).

pub use opencode_feature_settings::*;

mod feature;
pub(crate) mod split;
mod updater_fallback;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;

pub use feature::SettingsFeature;
pub(crate) use split::{
    SETTINGS_SPLIT, SettingsInvalidation, on_invalidate, open_settings_on_server,
    render_page_lazy, reveal_of_app, reveal_setting, reveal_stamp_app, revealed_target_app,
    split_needs_poll, sync_appearance_fields,
};

use std::sync::atomic::{AtomicU32, Ordering};

use opencode_kit::integration::{Integration, McpServer};
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_servers::ServerConn;
use opencode_servers::plugin_server::{PluginStage, PluginStatus};
use opencode_kit::wire_error::WireError;
use opencode_pickers::Model;
use rune::{El, Tx};
use session_view::palette::Pal;

use crate::App;
use crate::pickers::PickerHost as _;

/// Configures the extracted settings crate with desktop's build metadata.
pub fn init() {
    opencode_feature_settings::configure(SettingsConfig {
        build_channel: crate::updater::build_channel(),
        build_version: crate::updater::build_version(),
    });
}

fn plugin_state_name(state: opencode_plugin_spec::ServerState) -> &'static str {
    ["stopped", "starting", "auth", "ready", "failed", "incompatible"]
        .get(state as usize)
        .copied()
        .unwrap_or("stopped")
}

fn make_server_entry(
    key: ServerKey,
    name: String,
    kind: ServerKind,
    connection: Option<ServerConn>,
    source: Option<Option<PluginStage>>,
) -> ServerEntry {
    let health = crate::servers::health::get(&key);
    let availability = opencode_servers::settings::availability(opencode_servers::settings::Input {
        connection: connection.as_ref(),
        source,
        health: health.as_ref(),
        signed_out: crate::servers::runtime::signed_out(&key),
    });
    // A plugin's server has its connection only while it's ready.
    let connection = connection.filter(|c| !matches!(c, ServerConn::Plugin { status: PluginStatus::Stage(_), .. }));
    let name = if name.is_empty() { key.as_str().to_owned() } else { name };
    ServerEntry { key, name, kind, connection, health, availability }
}

static ABOUT_OTHERS: AtomicU32 = AtomicU32::new(0);
static ABOUT_ASKED: std::sync::Once = std::sync::Once::new();

/// Current asynchronously fetched About contributor count (0 before the fetch finishes).
pub(crate) fn about_others() -> u32 {
    ABOUT_OTHERS.load(Ordering::Relaxed)
}

/// The contributors past the 16 credited, as GitHub's contributor list's last page says.
pub(super) fn about_other_contributors(s: &App) -> u32 {
    if !crate::headless() {
        ABOUT_ASKED.call_once(|| {
            let waker = (*s.waker).clone();
            opencode_kit::async_task::spawn_async("about-contributors", async move {
                let agent = net_trust::build_agent(net_trust::agent_config().build());
                let req = agent
                    .get("https://api.github.com/repos/anomalyco/opencode/contributors?anon=1&per_page=1")
                    .header("Accept", "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28");
                #[cfg(target_arch = "wasm32")]
                let resp = req.call_async().await;
                #[cfg(not(target_arch = "wasm32"))]
                let resp = req.call();
                let link = resp
                    .ok()
                    .and_then(|r| r.headers().get("link").and_then(|v| v.to_str().ok()).map(str::to_owned));
                let writers = pages::about::WRITERS_COUNT;
                let total = link.as_deref().and_then(last_page).filter(|n| *n > writers);
                ABOUT_OTHERS.store(total.map_or(pages::about::FALLBACK_OTHERS, |n| n - writers), Ordering::Relaxed);
                if let Some(w) = waker {
                    w();
                }
            })
            .ok();
        });
    }
    match ABOUT_OTHERS.load(Ordering::Relaxed) {
        0 => pages::about::FALLBACK_OTHERS,
        n => n,
    }
}

fn last_page(link: &str) -> Option<u32> {
    let last = link.split(',').find(|l| l.contains("rel=\"last\""))?;
    let at = last.find("page=")? + 5;
    last[at..].chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// `--about-trace <file>` (proof runs): records wordmark letters on each tick while moving.
pub(super) fn trace_about_wordmark(now: f64, letters: &str) {
    use std::io::Write;
    thread_local! {
        static ON: bool = crate::arg("--about-trace").is_some();
        static OUT: std::cell::RefCell<Option<std::fs::File>> =
            std::cell::RefCell::new(crate::arg("--about-trace").and_then(|p| std::fs::File::create(p).ok()));
    }
    if !ON.with(|o| *o) {
        return;
    }
    OUT.with_borrow_mut(|f| {
        if let Some(f) = f {
            writeln!(f, "{{\"t\":{now:.6},\"letters\":\"{letters}\"}}").ok();
        }
    });
}

pub(crate) static SETTINGS_SCREEN: opencode_kernel::Slot<SettingsScreen> = opencode_kernel::Slot::new();
pub(crate) static SETTINGS_PAGES: opencode_kernel::Slot<pages::State> = opencode_kernel::Slot::new();

impl SettingsHost for App {
    crate::kernel::impl_app_field_methods!(settings => get: settings, mut: settings_mut -> Settings);
    crate::kernel::impl_app_slot_methods!(SETTINGS_PAGES => get: settings_pages, mut: settings_pages_mut -> pages::State);
    crate::kernel::delegate_app_host_methods!(
        settings_open, can_write, narrow, models, projects,
        project_badge, list_worktrees, sessions, server_health, switch_server,
    );
    crate::kernel::forward_app_methods! {
        fn set_settings_open(&mut self, open: bool);
        fn set_zoom_level(&mut self, level: f32);
        fn sync_tab_layout(&mut self, tx: &mut Tx);
        fn sync_draft_worktree(&mut self);
        fn set_auto_accept(&mut self, on: bool);
        fn set_project_auto_accept(&mut self, project_id: &str, value: Option<bool>);
        fn set_pinch_zoom(&mut self, on: bool, tx: &mut Tx);
        fn set_keep_service_running(&mut self, enabled: bool);
        fn set_scheme(&mut self, scheme: Scheme, tx: &mut Tx);
        fn set_theme(&mut self, id: &str, tx: &mut Tx);
        fn apply_terminal_font(&mut self, index: usize, custom_name: &str);
        fn set_terminal_font(&mut self, index: usize, custom_name: &str, tx: &mut Tx);
        fn set_reduce_motion(&mut self, mode: ReduceMotion);
        fn set_text_renderer(&mut self, renderer: TextRenderer);
        fn set_renderer(&mut self, renderer: Renderer);
        fn active_renderer(&self) -> rune::RendererKind;
        fn render_tier(&self) -> Option<rune::RenderTier>;
        fn hardware_gpu(&self) -> HardwareGpu;
        fn integrations(&self, dir: Option<&str>) -> Option<&[std::sync::Arc<Integration>]>;
        fn open_connect(&mut self, provider: Option<&str>, from_settings: bool, tx: &mut Tx);
        fn sync_mcp(&mut self, dir: &str);
        fn mcp_servers(&self, dir: &str) -> Option<&[McpServer]>;
        fn run_command(&mut self, id: &str, tx: &mut Tx);
        fn used_projects(&self) -> Vec<&Project>;
        fn other_projects(&self) -> Vec<&Project>;
        fn project_at(&self, dir: &str) -> Option<&Project>;
        fn apply_project(&mut self, updated: Project);
        fn touch_project(&mut self, id: &str);
        fn project_has_unread(&self, project: &Project) -> bool;
        fn clear_project_notifications(&mut self, project: &Project, tx: &mut Tx);
    }
    fn is_copied(&self, key: &str) -> bool { App::copied(self, key) }
    fn mark_copied(&mut self, key: &str, tx: &mut Tx) { App::mark_copied(self, key, tx); }
    crate::kernel::forward_self_to!(crate::servers::registry =>
        fn server_is_hidden(&self, key: &ServerKey) -> bool = is_hidden;
        fn server_can_hide(&self, key: &ServerKey) -> bool = can_hide;
    );
    crate::kernel::forward_stateless_to!(crate::page_sign_in =>
        fn can_page_sign_out(&self) -> bool = can_sign_out;
        fn is_page_server(&self, url: &str) -> bool = is_page_server;
        fn page_sign_out(&mut self) = sign_out;
    );

    fn open_project_dialog(&mut self, tx: &mut Tx) {
        crate::projects::open_project_dialog_in_settings(self, tx);
    }

    fn server_directory(&self) -> Option<&str> {
        crate::start_location::server_directory(self)
    }

    fn mcp_apps_flag(&self, server: &ServerKey) -> Option<bool> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::session::meta::flags::server_flag_state(self, server, "mcp_apps")
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = server;
            None
        }
    }

    fn on_mcp_apps_changed(&mut self, server: &ServerKey, enabled: Option<bool>, tx: &mut Tx) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(on) = enabled {
                crate::session::meta::flags::set_cached_server_flag(self, server, "mcp_apps", on);
                if !on {
                    crate::surfaces::mcp_apps::on_flag_disabled(self, server, tx);
                }
            }
            crate::session::meta::flags::connection_replaced(self, server);
            tx.instant();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (server, enabled, tx);
    }

    fn server_uses_remote_gui_plugins(&self, server: &ServerKey) -> bool {
        cfg!(target_arch = "wasm32") || !crate::servers::runtime::is_local_sidecar(server)
    }

    fn remote_gui_plugins_flag(&self, server: &ServerKey) -> Option<bool> {
        crate::session::meta::flags::server_flag_present(self, server, "remote_gui_plugins")
    }

    fn on_remote_gui_plugins_changed(&mut self, server: &ServerKey, enabled: Option<bool>, tx: &mut Tx) {
        if let Some(on) = enabled {
            crate::session::meta::flags::set_cached_server_flag(self, server, "remote_gui_plugins", on);
        }
        crate::session::meta::flags::connection_replaced(self, server);
        crate::plugin_host::runtime::poll_state::mark_dirty(self);
        tx.instant();
    }

    fn devices_enabled(&self) -> bool {
        crate::session::meta::flags::any_server_flag(self, "devices")
    }

    fn devices_flag(&self, server: &ServerKey) -> Option<bool> {
        crate::session::meta::flags::server_flag_state(self, server, "devices")
    }

    fn narrow_sm(&self) -> bool {
        self.layout.narrow.sm()
    }

    fn zoom_level(&self) -> f32 {
        *self.zoom
    }

    fn live_server_base(&self) -> Option<String> {
        self.live_server_ref().map(|s| s.base.clone())
    }

    fn refresh_custom_themes(&mut self) {
        crate::appearance::custom_themes::request_rescan(self);
    }

    fn set_language(&mut self, id: &str) {
        crate::language::set(self, id);
    }

    fn project_auto_accept(&self, project_id: &str) -> Option<bool> {
        let scope = crate::servers::runtime::active(self).scope().to_string();
        self.settings.project_auto_accept_for(&scope, project_id)
    }

    fn set_ui_font(&mut self, index: usize, custom_name: &str, tx: &mut Tx) {
        self.set_ui_font_named(index, custom_name, tx);
    }

    fn set_code_font(&mut self, index: usize, custom_name: &str, tx: &mut Tx) {
        self.set_code_font_named(index, custom_name, tx);
    }

    fn text_rendering_fallback_reason(&self) -> Option<&'static str> {
        match *self.appearance_state.text_rendering {
            crate::text_rendering::Rendering::FellBack { reason, .. } if !reason.is_empty() => Some(reason),
            _ => None,
        }
    }

    fn launch_renderer(&self) -> Renderer {
        crate::appearance::launch_renderer()
    }

    fn renderer_override(&self) -> Option<RendererOverride> {
        crate::appearance::renderer_override()
    }

    fn relaunch(&mut self, tx: &mut Tx) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.persists() {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.renderer.restartUnavailable.title"),
                    opencode_i18n::t!("rune.renderer.restartUnavailable.description"),
                );
                return;
            }
            crate::storage::flush(opencode_storage::FlushReason::Close, true);
            crate::appearance::sync_renderer_boot_marker_on_save(self.settings.renderer, self.persists());
            crate::background_notice::relaunch(tx);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = tx;
    }

    fn play_sound(&mut self, id: &str) {
        crate::sounds::play(id);
    }

    fn request_notification_permission(&mut self) {
        crate::notifications::request_permission();
    }

    fn developer_section(&self, p: &Pal) -> Option<El> {
        split::developer_section(self, p)
    }

    fn about_info(&self) -> AboutInfo {
        split::about_info(self)
    }

    fn on_wordmark_tick(&mut self, now: f64, letters: &str) {
        split::on_wordmark_tick(self, now, letters);
    }

    fn sync_catalogs(&mut self, dir: Option<&str>) {
        App::sync_catalogs(self, dir.map(str::to_owned));
    }

    fn provider_rows(&self, dir: Option<&str>) -> Vec<ProviderRow> {
        self.provider_infos(dir)
            .unwrap_or_default()
            .iter()
            .map(|pi| ProviderRow { id: pi.id.clone(), name: pi.name.clone(), integration: pi.integration.clone() })
            .collect()
    }

    fn model_visible(&self, model: &Model) -> bool {
        self.composer_ext.pickers.visible(model)
    }

    fn set_model_visibility(&mut self, key: &str, visible: bool) {
        crate::model_prefs::ensure_loaded(self);
        self.composer_ext.pickers.prefs.set_visibility([key], visible);
        crate::model_prefs::notify_changed(self);
    }

    fn mcp_row_trailing(&self, p: &Pal, dir: &str, server: &McpServer) -> El {
        split::mcp_row_trailing(self, p, dir, server)
    }

    fn wake_settings_plugins(&mut self) {
        crate::plugin_host::dormant::wake_settings(self);
    }

    fn plugin_pages(&self) -> Vec<PluginPageMeta> {
        let pairing = crate::plugin_host::settings_page_key(self, "pairing");
        crate::plugin_host::settings_page_ids(self)
            .into_iter()
            .map(|(id, in_about_group)| {
                let title = crate::plugin_host::settings_page_title(self, &id).unwrap_or_else(|| id.clone());
                let icon = crate::plugin_host::settings_page_icon(self, &id).unwrap_or_else(|| (&rune_theme_opencode::icons::EXTENSIONS).into());
                let in_server_group = !in_about_group && id == pairing;
                PluginPageMeta { id, title, icon, in_about_group, in_server_group }
            })
            .collect()
    }

    fn plugin_page_view(&self, p: &Pal, id: &str) -> Option<(String, String, El, Option<El>)> {
        split::plugin_page_view(self, p, id)
    }

    fn plugin_sections_for_page(&self, p: &Pal, page_id: &str) -> Vec<El> {
        split::plugin_sections_for_page(self, p, page_id)
    }

    fn gui_plugin_rows(&self, p: &Pal) -> Vec<GuiPluginRow> {
        split::gui_plugin_rows(self, p)
    }

    fn plugin_extensions_section(&self, p: &Pal) -> Option<El> {
        split::plugin_extensions_section(self, p)
    }

    fn plugin_search_entries(&self) -> Vec<PluginSearchItem> {
        crate::plugin_host::settings_search(self)
            .into_iter()
            .map(|e| PluginSearchItem {
                owner: e.owner,
                page: e.page,
                id: e.id,
                title: e.title,
                description: e.description,
                keywords: e.keywords,
            })
            .collect()
    }

    fn resolve_plugin_page(&self, page_id: &str) -> (String, Option<String>) {
        (
            crate::plugin_host::settings_page_key(self, page_id),
            crate::plugin_host::settings_page_title(self, page_id),
        )
    }

    fn commands_catalog(&self) -> Vec<CommandItem> {
        self.catalog()
            .into_iter()
            .map(|c| CommandItem {
                id: c.id,
                title: c.title.to_owned(),
                section: c.section,
                chord: c.chord,
                keybind: c.keybind,
                has_keys: c.keys.is_some(),
                follows: c.follows,
                slash_only: c.slash_only,
            })
            .collect()
    }

    fn commands_catalog_version(&self) -> u64 {
        crate::plugin_host::contrib::epoch()
    }

    fn has_command(&self, id: &str) -> bool {
        self.commands().iter().any(|c| c.id == id)
    }

    fn hide_project(&mut self, id: &str, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        App::close_project(self, &server, id, tx);
    }

    fn project_avatar_image(&self, p: &Pal, project: &Project, size: f32) -> El {
        self.appearance_state.icons.view(&crate::icons::palette(p), project, size)
    }

    fn reveal_label(&self) -> &'static str {
        crate::view::location_card::reveal_label()
    }

    fn reveal_path(&self, dir: &str) -> Result<(), String> {
        crate::view::location_card::reveal_target(self, dir).and_then(|t| crate::view::location_card::reveal(&t))
    }

    /// Settings > Worktrees lists the worktrees OpenCode made, not every checkout Git knows
    /// (`managedWorkspaceDirectories`, `app/src/workspaces/paths.ts:26-31`).
    fn project_worktrees(&self, project_id: &str, _directory: &str) -> Vec<String> {
        App::managed_worktrees(self, project_id)
    }

    fn active_session_directory(&self) -> Option<String> {
        self.active_session_id().and_then(|id| self.session(id).map(|i| i.directory.clone()))
    }

    fn servers_inventory_stamp(&self) -> [u64; 7] {
        [
            crate::servers::version(),
            crate::servers::health::version(),
            crate::servers::runtime::version(),
            crate::servers::local_server_version(),
            crate::plugin_host::server_sources::version(),
            self.checkout.version(),
            self.kernel.slots.version(&crate::session::meta::flags::FLAGS),
        ]
    }

    fn servers_inventory(&self) -> Vec<ServerEntry> {
        let contributed = crate::plugin_host::contributed_servers(self);
        let saved = crate::servers::list();
        let own_address = crate::servers::runtime::own_server().map(|s| s.base).unwrap_or_default();
        let mut out: Vec<ServerEntry> = crate::servers::registry::list(self)
            .into_iter()
            .filter_map(|e| {
                let key = e.key();
                let name = crate::servers::registry::label(&e.conn);
                let kind = match &e.conn {
                    ServerConn::Sidecar { .. } => ServerKind::Own { address: own_address.clone() },
                    ServerConn::Http { .. } => {
                        let x = saved
                            .iter()
                            .find(|x| ServerConn::http_server(&x.url).map(|c| c.key()) == Some(key.clone()))?;
                        ServerKind::Http(HttpServer { url: x.url.clone(), password: x.password.clone(), name: x.name.clone() })
                    }
                    ServerConn::Plugin { .. } => {
                        let c = contributed.iter().find(|c| c.key == key.as_str())?;
                        ServerKind::Plugin(PluginServerInfo {
                            key: c.key.clone(),
                            name: c.rec.name.clone(),
                            label: c.rec.label.clone(),
                            listed: c.rec.listed,
                            state_name: plugin_state_name(c.rec.state),
                        })
                    }
                };
                // A sign-in on its way shows as starting (`selectPluginStatus`).
                let conn = match e.conn {
                    ServerConn::Plugin { key: k, plugin, managed, display_name, label, .. }
                        if crate::plugin_host::server_authenticating(k.as_str()) =>
                    {
                        ServerConn::Plugin { key: k, plugin, status: PluginStatus::Stage(PluginStage::Starting), managed, display_name, label }
                    }
                    conn => conn,
                };
                Some(make_server_entry(key, name, kind, Some(conn), None))
            })
            .collect();
        if self.live() && crate::servers::local_server_disabled() {
            out.insert(
                0,
                ServerEntry {
                    key: ServerKey::sidecar(),
                    name: opencode_i18n::t!("server.thisComputer").to_owned(),
                    kind: ServerKind::Own { address: String::new() },
                    connection: None,
                    health: None,
                    availability: opencode_servers::settings::Availability::Unreachable {
                        reason: opencode_servers::settings::Reason::Stopped,
                        connection: None,
                    },
                },
            );
        }
        for c in contributed.iter().filter(|c| !c.by_address() && !c.rec.listed) {
            let key = ServerKey::new(&c.key);
            let stage = (c.rec.state != opencode_plugin_spec::ServerState::Ready).then(|| crate::plugin_host::servers_stage(c.rec.state));
            let info = PluginServerInfo {
                key: c.key.clone(),
                name: c.rec.name.clone(),
                label: c.rec.label.clone(),
                listed: c.rec.listed,
                state_name: plugin_state_name(c.rec.state),
            };
            out.push(make_server_entry(key, c.rec.name.clone(), ServerKind::Plugin(info), None, Some(stage)));
        }
        out
    }

    fn desired_server_key(&self) -> ServerKey {
        crate::servers::runtime::desired(self)
    }

    fn active_server_key(&self) -> ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn is_server_attached(&self, key: &ServerKey) -> bool {
        // Match with_server's exact lookup. Refit touches the checkout when it adds a server.
        // Fixture windows seed device lists without live connections.
        !self.live() || self.checkout.keys_untracked_ref().any(|attached| attached == key)
    }

    fn is_server_listed(&self, key: &ServerKey) -> bool {
        crate::servers::runtime::with_runtime_listed(|l, _| l.iter().any(|e| e.key == *key))
    }

    fn retry_server_health(&mut self, tx: &mut Tx) -> Option<u64> {
        crate::servers::health::retry(self, tx)
    }

    fn server_health_retry_resolved(&self, waiter: u64) -> bool {
        crate::servers::health::resolved(waiter)
    }

    fn open_server_dialog(&mut self, edit_url: Option<&str>, tx: &mut Tx) {
        crate::servers::dialog::open(self, edit_url, tx);
    }

    fn recover_signed_out_server(&mut self, key: &ServerKey, tx: &mut Tx) -> bool {
        crate::view::server_unavailable::recover_signed_out(self, key, tx);
        true
    }

    fn ask_remove_http_server(&mut self, url: &str, tx: &mut Tx) {
        crate::servers::remove::ask(self, url, tx);
    }

    fn set_server_hidden(&mut self, key: &ServerKey, hidden: bool, tx: &mut Tx) {
        self.set_server_hidden_tx(key, hidden, tx);
    }

    fn can_toggle_local_server(&self) -> bool {
        self.live() && crate::servers::has_local_server_slot()
    }

    fn local_server_disabled(&self) -> bool {
        self.live() && crate::servers::local_server_disabled()
    }

    fn local_server_forced_disabled(&self) -> bool {
        self.live() && crate::servers::local_server_forced_disabled()
    }

    fn set_disable_local_server(&mut self, disabled: bool, tx: &mut Tx) {
        App::set_disable_local_server(self, disabled, tx);
    }

    fn server_row_menu_items(&self, server_key: &str) -> Vec<(String, String, bool)> {
        crate::plugin_host::commands::server_row_menu_items(self, server_key)
    }

    fn run_server_row_menu_item(&mut self, item_key: &str, server_key: &str, tx: &mut Tx) {
        crate::plugin_host::run_menu_item(self, item_key, server_key, tx);
    }

    fn plugin_server_row(&self, p: &Pal, key: &str) -> Option<El> {
        split::plugin_server_row(self, p, key)
    }

    fn on_server_shell_changed(&mut self, key: &ServerKey) {
        let base = if *key == *crate::servers::runtime::active(self) {
            self.live_server_ref().map(|s| s.base.as_str())
        } else {
            None
        };
        crate::terminal::invalidate_terminal_shell(self, base);
    }

    fn before_settings_open(&mut self) {
        before_settings_open_app(self);
    }

    fn restore_focus_after_settings_close(&mut self, tx: &mut Tx) {
        restore_focus_after_settings_close_app(self, tx);
    }

    fn on_toggle_settings_opened(&mut self, tx: &mut Tx) {
        on_toggle_settings_opened_app(self, tx);
    }

    fn open_navigation_layout_editor(&mut self, tx: &mut Tx) {
        crate::shell::navigation::layout_editor::open(self, tx);
    }

    fn on_settings_changed(&mut self) {
        crate::background_notice::sync_keep_running(self.settings.keep_service_running);
        crate::servers::sync_local_server_disabled(self.settings.disable_local_server, self.persists());
        crate::appearance::sync_renderer_boot_marker_on_save(self.settings.renderer, self.persists());
        if !self.window.id.is_empty() {
            crate::windows::sync_settings(&self.window.id, &self.settings);
        }
    }

    fn is_settings_window(&self) -> bool {
        self.window.is_settings()
    }

    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        let trimmed = url.trim();
        let is_http = trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
            || trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
        if !browser_policy::is_safe_os_external_url(trimmed) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if is_http && !self.external_url_allowed_for_session(self.active_session_id(), trimmed) {
            return;
        }
        let _ = is_http;
        crate::open_in::open_external(tx, trimmed);
    }

    fn toast_failed_wire(&mut self, title: String, err: &WireError) {
        crate::status_toast::failed_wire(self, &title, err);
    }

    fn spawn_job(&mut self, job: SettingsJob) {
        split::spawn_job(self, job);
    }
}

pub(super) fn before_settings_open_app(s: &mut App) {
    crate::model_prefs::ensure_loaded(s);
    s.clear_header_launch();
    s.close_picker(false);
    s.close_switcher(false);
    s.composer.focused = false;
}

pub(super) fn restore_focus_after_settings_close_app(s: &mut App, tx: &mut Tx) {
    if s.window.focused {
        crate::notifications::seen_routed(s);
    }
    if let Some(focus) = s.kernel.overlays.take_dismissed_focus(crate::settings::OVERLAY_ID)
        && focus != "prompt"
    {
        tx.return_focus(focus, tx.focus_visible());
    } else {
        focus_session_heading_or_composer(s, true, tx);
    }
}

/// Focuses the open session's heading instead of the composer under a screen reader so closing
/// a dialog or Settings does not yank browse mode into focus mode.
pub(crate) fn focus_session_heading_or_composer(s: &mut App, blur_fallback: bool, tx: &mut Tx) {
    if let crate::Route::Session { id, .. } = &*rune::Tracked::untracked(&s.route)
        && crate::speech::system_screen_reader_active(s, tx)
    {
        let heading = if s.session_untracked(id).is_some_and(|info| info.parent.is_some()) { "title" } else { "title-heading" };
        s.composer.focused = false;
        tx.focus_when_shown(heading, false);
    } else if s.has_composer() && !s.settings_open() && crate::auto_focus_composer(tx) {
        s.composer.focused = true;
    } else if blur_fallback {
        tx.blur();
    }
}

pub(super) fn on_toggle_settings_opened_app(s: &mut App, tx: &mut Tx) {
    // Under assistive tech, focusing the full `settings` scroller triggers NVDA to read the entire
    // Preferences page in one blocking utterance; land on `settings-back` instead.
    let target = if !s.window.is_settings() && tx.assistive_technology() { "settings-back" } else { "settings" };
    tx.focus_when_shown(target, tx.focus_visible());
}
