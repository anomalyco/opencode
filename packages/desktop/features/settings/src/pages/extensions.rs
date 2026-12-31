//! Settings › Extensions (`packages/app/src/settings/providers/extensions.tsx`): the server's
//! MCPs (with OpenCode Console manage/connect links, override badges, status dots, and switches),
//! package/local plugins (with explicit Check for updates / per-plugin Update controls that hide
//! quietly on older servers), and skills (with Console links for virtual `skill://` skills),
//! under pill tabs (`anomalyco/opencode#63125`, `#64511`, `#64525`, `#64527`).

#[cfg(target_arch = "wasm32")]
pub mod split_bridge;

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::collections::HashSet;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;

use opencode_i18n::t;
use opencode_kit::integration::McpServer;
use opencode_kit::model::{PluginInfo, PluginSource, SkillInfo};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::style::UI_SMALL;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets;
use rune::{El, TextStyle, Tx, col, icon, row, rule, text};
use rune_kit::{Button, ButtonVariant, ControlSize};
use rune_theme_opencode::icons as ic;

use super::console_link::{ConsoleHost, ConsoleSources, console_signed_in, load_failed_with, mcp_row_parts, skill_name, skills_link};
use super::plugin_update::{self, Effect as UpdateEffect, Event as UpdateEvent, State as UpdateState};
use super::{BODY, ExtensionsTab, LINE, NAME, Page};
#[cfg(not(target_arch = "wasm32"))]
use super::{catalog_with, header_with, page};
use crate::host::{GuiPluginRow, SettingsHost};
use crate::jobs::{SettingsJob, SettingsRequest};

/// A tab's label: 13 on 16 at 440.
const TAB: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

/// Ephemeral state held by Settings › Extensions for the selected server.
pub struct State {
    pub server: ServerKey,
    pub active_dir: Option<String>,
    pub plugins: Option<Result<Vec<PluginInfo>, ()>>,
    pub skills: Option<Vec<SkillInfo>>,
    pub sources: ConsoleSources,
    pub remote_gui_flag: Option<bool>,
    pub updates: UpdateState,
    /// Servers whose `/api/plugin/{check,update}` answered 404/405/501; cleared on reconnect.
    pub unsupported_update_servers: HashSet<ServerKey>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            server: ServerKey::sidecar(),
            active_dir: None,
            plugins: None,
            skills: None,
            sources: ConsoleSources::default(),
            remote_gui_flag: None,
            updates: UpdateState::default(),
            unsupported_update_servers: HashSet::new(),
        }
    }
}

pub(crate) const REMOTE_GUI_TARGET: &str = "settings-remote-gui-plugins";

fn remote_gui_plugins_value(s: &dyn SettingsHost, server: &ServerKey) -> Option<bool> {
    s.remote_gui_plugins_flag(server).or_else(|| {
        let st = &s.settings_pages().extensions;
        (st.server == *server).then_some(st.remote_gui_flag).flatten()
    })
}

/// Shown only on remote servers and the web app, where GUI plugins load over `/gui/bundle`.
pub fn remote_gui_plugins_visible(s: &dyn SettingsHost) -> bool {
    let server = &s.settings_pages().server.key;
    s.can_write() && s.server_uses_remote_gui_plugins(server) && remote_gui_plugins_value(s, server).is_some()
}

fn remote_gui_plugins_checked(s: &dyn SettingsHost, server: &ServerKey) -> bool {
    if let super::experimental::ServerFlagState::Saving { server: saving, optimistic } = &s.settings_pages().remote_gui_plugins
        && *saving == *server
    {
        return *optimistic;
    }
    remote_gui_plugins_value(s, server) == Some(true)
}

fn toggle_remote_gui_plugins(host: &mut dyn SettingsHost) {
    if !host.can_write() { return; }
    let server = host.settings_pages().server.key.clone();
    let next = !remote_gui_plugins_checked(host, &server);
    super::experimental::step_server_flag(
        &mut host.settings_pages_mut().remote_gui_plugins,
        super::experimental::ServerFlagEvent::Toggle { server: server.clone(), value: next },
    );
    host.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::SetRemoteGuiPlugins { key: server, value: next },
    });
}

/// Single-row toggle card shown above the plugin list on remote servers and the web app.
/// Uses `catalog_with` (`px(16)`) so its switch aligns with the plugin row switches below it.
pub(crate) fn remote_gui_plugins_card<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    if !remote_gui_plugins_visible(s) { return None; }
    let checked = remote_gui_plugins_checked(s, &s.settings_pages().server.key);
    let control = crate::switch(p, "remote-gui-plugins-switch", checked)
        .on_press(|host: &mut H| toggle_remote_gui_plugins(host));
    let copy = col().grow(1.0).shrink().min_w(0.0).gap(2.0)
        .child(text(t!("rune.settings.extensions.remoteGuiPlugins.title")).key("title").font(NAME).color(p.text))
        .child(text(t!("rune.settings.extensions.remoteGuiPlugins.description")).key("about").font(UI_SMALL).color(p.muted).wrap());
    let r = row().key("setting-settings-remote-gui-plugins").w_full().min_h(56.0).py(14.0).gap(16.0).center_y()
        .child(copy).child(control);
    Some(super::catalog_with(p, "settings-remote-gui-plugins-card", vec![super::revealable(s, p, REMOTE_GUI_TARGET, 16.0, r)], false))
}

pub(super) fn default_dir_for(s: &dyn SettingsHost, server: &ServerKey) -> Option<String> {
    if *server != s.active_server_key() {
        return None;
    }
    s.server_directory().filter(|d| !d.is_empty()).map(str::to_owned)
}

/// Reads the server's plugins, skills, MCPs, integrations, and Console extension sources.
pub fn load(s: &mut dyn SettingsHost) {
    let key = s.settings_pages().server.key.clone();
    let active_dir = s.active_session_directory();
    let st = &mut s.settings_pages_mut().extensions;
    if st.server != key {
        st.server = key.clone();
        st.plugins = None;
        st.skills = None;
        st.sources = ConsoleSources::default();
        st.remote_gui_flag = None;
        let unsupported = st.unsupported_update_servers.contains(&key);
        plugin_update::reset_for_server(&mut st.updates, unsupported);
    }
    st.active_dir = active_dir.clone();
    s.sync_mcp("");
    if let Some(dir) = active_dir.as_deref().filter(|d| !d.is_empty()) {
        s.sync_mcp(dir);
    }
    s.sync_catalogs(active_dir.as_deref());
    let default_dir = default_dir_for(s, &key);
    s.spawn_job(SettingsJob::ForServer {
        server: key.clone(),
        request: SettingsRequest::LoadExtensions { server: key, active_dir, default_dir },
    });
}

/// Steps the plugin-update state machine and executes its returned side effects
/// (delegates through `split_bridge` on `wasm32`).
pub fn dispatch_update(s: &mut dyn SettingsHost, event: UpdateEvent, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::dispatch_update(s, event, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        dispatch_update_impl(s, event, tx);
    }
}

pub(crate) fn dispatch_update_impl(s: &mut dyn SettingsHost, event: UpdateEvent, _tx: &mut Tx) {
    let server = s.settings_pages().extensions.server.clone();
    let effects = plugin_update::step_impl(&mut s.settings_pages_mut().extensions.updates, event);
    for effect in effects {
        match effect {
            UpdateEffect::Check { attempt } => {
                s.spawn_job(SettingsJob::ForServer {
                    server: server.clone(),
                    request: SettingsRequest::CheckPluginUpdates {
                        server: server.clone(),
                        attempt,
                    },
                });
            }
            UpdateEffect::Update { id, target } => {
                s.spawn_job(SettingsJob::ForServer {
                    server: server.clone(),
                    request: SettingsRequest::UpdatePlugin {
                        server: server.clone(),
                        id,
                        target,
                    },
                });
            }
            UpdateEffect::Refresh => {
                s.spawn_job(SettingsJob::ForServer {
                    server: server.clone(),
                    request: SettingsRequest::ReloadPlugins {
                        server: server.clone(),
                    },
                });
            }
            UpdateEffect::Failed { message } => {
                s.toast_fail(t!("common.requestFailed").into(), message);
            }
            UpdateEffect::MarkServerUnsupported => {
                s.settings_pages_mut().extensions.unsupported_update_servers.insert(server.clone());
            }
        }
    }
}

fn on_extensions_page(s: &dyn SettingsHost) -> bool {
    s.settings_open() && s.settings_pages().page == Page::Extensions
}

/// Called on `plugin.updated` SSE: refreshes the plugin list when Settings › Extensions is open.
pub fn on_plugin_updated(s: &mut dyn SettingsHost) {
    if !on_extensions_page(s) || s.settings_pages().extensions.server != s.active_server_key() {
        return;
    }
    let server = s.settings_pages().extensions.server.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::ReloadPlugins { server },
    });
}

/// Called on `skill.updated` SSE: refreshes the skill list when Settings › Extensions is open
/// (`packages/client/src/solid/data.ts:1522-1540`, `opencode#66813`).
pub fn on_skill_updated(s: &mut dyn SettingsHost) {
    if !on_extensions_page(s) || s.settings_pages().extensions.server != s.active_server_key() {
        return;
    }
    let server = s.settings_pages().extensions.server.clone();
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::ReloadSkills { server },
    });
}

/// Called on `config.updated` SSE: refreshes Console extension sources when Extensions is open.
pub fn on_config_updated(s: &mut dyn SettingsHost) {
    if !on_extensions_page(s) || s.settings_pages().extensions.server != s.active_server_key() {
        return;
    }
    let st = &s.settings_pages().extensions;
    let (server, active_dir) = (st.server.clone(), st.active_dir.clone());
    let default_dir = default_dir_for(s, &server);
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::ReloadConsoleSources { server, active_dir, default_dir },
    });
}

/// Clears cached `Unsupported` update state for `server` on reconnect so an upgraded server can
/// advertise plugin updates again without restarting the app.
pub fn on_server_reconnected(s: &mut dyn SettingsHost, server: &ServerKey) {
    let st = &mut s.settings_pages_mut().extensions;
    let removed = st.unsupported_update_servers.remove(server);
    if removed && st.server == *server {
        plugin_update::reset_for_server(&mut st.updates, false);
    }
    if s.settings_open() && s.settings_pages().page == Page::Extensions && s.settings_pages().extensions.server == *server {
        load(s);
    }
}

fn select_tab(s: &mut dyn SettingsHost, tab: ExtensionsTab, tx: &mut Tx) {
    tx.instant();
    s.settings_pages_mut().tab = tab;
}

fn retry_sources(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    let st = &s.settings_pages().extensions;
    let (server, active_dir) = (st.server.clone(), st.active_dir.clone());
    let default_dir = resolve_default_dir_for(s, &server);
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::ReloadConsoleSources { server, active_dir, default_dir },
    });
}

fn retry_plugins(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    let server = s.settings_pages().extensions.server.clone();
    s.settings_pages_mut().extensions.plugins = None;
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::ReloadPlugins { server },
    });
}

#[inline(never)]
fn extensions_page_frame(
    p: &Pal,
    switcher: Option<El>,
    tabs_el: El,
    tab_id: &'static str,
    link: El,
    content: Vec<El>,
    (lead, extra): (Option<El>, Option<El>),
) -> El {
    let heading = row()
        .w_full()
        .min_h(24.0)
        .gap(8.0)
        .center_y()
        .wrap()
        .child(
            text(t!("settings.extensions.availableAll"))
                .font(LINE)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(link);
    let panel = col()
        .key("settings-extensions-panel")
        .role("tabpanel")
        .labelled_by(format!("settings-extensions-tab-{tab_id}"))
        .w_full()
        .children(lead.map(|e| e.mt(24.0)))
        .child(col().w_full().pt(24.0).gap(16.0).child(heading).children(content))
        .children(extra.map(|e| e.mt(32.0)));
    let body = col()
        .key("settings-extensions")
        .w_full()
        .child(tabs_el)
        .child(panel);
    page_shell(p, "settings-extensions-page", header_with_actions(p, t!("settings.tab.extensions"), t!("settings.extensions.description"), switcher), body)
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_default_dir_for(s: &dyn SettingsHost, server: &ServerKey) -> Option<String> { default_dir_for(s, server) }
#[cfg(target_arch = "wasm32")]
fn resolve_default_dir_for(s: &dyn SettingsHost, server: &ServerKey) -> Option<String> { split_bridge::default_dir_for(s, server) }

#[cfg(not(target_arch = "wasm32"))]
fn header_with_actions(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { header_with(p, title, description, actions) }
#[cfg(target_arch = "wasm32")]
fn header_with_actions(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { split_bridge::header_with_ops(p, title, description, actions) }

#[cfg(not(target_arch = "wasm32"))]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { page(p, key, head, body) }
#[cfg(target_arch = "wasm32")]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { split_bridge::page_ops(p, key, head, body) }

#[cfg(not(target_arch = "wasm32"))]
fn catalog_card(p: &Pal, key: &str, rows: Vec<El>, rules: bool) -> El { catalog_with(p, key, rows, rules) }
#[cfg(target_arch = "wasm32")]
fn catalog_card(p: &Pal, key: &str, rows: Vec<El>, rules: bool) -> El { split_bridge::catalog_with(p, key, rows, rules) }

trait ExtensionsOps {
    fn switcher(&self, p: &Pal) -> Option<El>;
    fn remote_gui_card(&self, p: &Pal) -> Option<El>;
    fn wire_tab(&self, pill: El, tab: ExtensionsTab) -> El;
    fn wire_check_updates(&self, btn: Button) -> Button;
    fn wire_update_plugin(&self, btn: Button, target: String) -> Button;
    fn mcp_row_parts(&self, s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, server: &McpServer) -> (El, El, Option<El>, El);
    fn skill_name(&self, p: &Pal, sources: &ConsoleSources, signed_in: bool, key: String, skill: &SkillInfo) -> El;
    fn skills_link(&self, p: &Pal) -> El;
    fn load_failed(&self, p: &Pal, key: &str, message: &str, on_retry: fn(&mut dyn SettingsHost, &mut Tx)) -> El;
}

const _: Option<&dyn ExtensionsOps> = None;

fn wire_tab_for<H: ConsoleHost>(pill: El, tab: ExtensionsTab) -> El {
    pill.on_press(move |s: &mut H, tx: &mut Tx| <H as ConsoleHost>::with_host_mut(s, |h| select_tab(h, tab, tx)))
}
fn wire_check_updates_for<H: ConsoleHost>(btn: Button) -> Button {
    btn.on_press(|s: &mut H, tx: &mut Tx| <H as ConsoleHost>::with_host_mut(s, |h| dispatch_update_impl(h, UpdateEvent::CheckRequested, tx)))
}
fn wire_update_plugin_for<H: ConsoleHost>(btn: Button, target: String) -> Button {
    btn.on_press(move |s: &mut H, tx: &mut Tx| {
        let target = target.clone();
        <H as ConsoleHost>::with_host_mut(s, |h| dispatch_update_impl(h, UpdateEvent::UpdateRequested { target }, tx));
    })
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + PopupHost + 'static> ExtensionsOps for H {
    fn switcher(&self, p: &Pal) -> Option<El> { super::servers::switcher(self, p) }
    fn remote_gui_card(&self, p: &Pal) -> Option<El> { remote_gui_plugins_card(self, p) }
    fn wire_tab(&self, pill: El, tab: ExtensionsTab) -> El { wire_tab_for::<H>(pill, tab) }
    fn wire_check_updates(&self, btn: Button) -> Button { wire_check_updates_for::<H>(btn) }
    fn wire_update_plugin(&self, btn: Button, target: String) -> Button { wire_update_plugin_for::<H>(btn, target) }
    fn mcp_row_parts(&self, s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, server: &McpServer) -> (El, El, Option<El>, El) {
        mcp_row_parts::<H>(s, p, dir, sources, "settings-mcp", server, NAME, true)
    }
    fn skill_name(&self, p: &Pal, sources: &ConsoleSources, signed_in: bool, key: String, skill: &SkillInfo) -> El {
        skill_name::<H>(p, sources, signed_in, key, skill, NAME)
    }
    fn skills_link(&self, p: &Pal) -> El { skills_link::<H>(p, LINE) }
    fn load_failed(&self, p: &Pal, key: &str, message: &str, on_retry: fn(&mut dyn SettingsHost, &mut Tx)) -> El {
        load_failed_with::<H>(p, key, message, t!("common.retry"), on_retry)
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmExtensionsOps<'a, H> {
    host: &'a dyn Any,
    _marker: PhantomData<fn() -> H>,
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ExtensionsOps for WasmExtensionsOps<'_, H> {
    fn switcher(&self, p: &Pal) -> Option<El> { split_bridge::servers_switcher(self.host, p) }
    fn remote_gui_card(&self, p: &Pal) -> Option<El> { split_bridge::remote_gui_card(self.host, p) }
    fn wire_tab(&self, pill: El, tab: ExtensionsTab) -> El { wire_tab_for::<H>(pill, tab) }
    fn wire_check_updates(&self, btn: Button) -> Button { wire_check_updates_for::<H>(btn) }
    fn wire_update_plugin(&self, btn: Button, target: String) -> Button { wire_update_plugin_for::<H>(btn, target) }
    fn mcp_row_parts(&self, s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, server: &McpServer) -> (El, El, Option<El>, El) {
        mcp_row_parts::<H>(s, p, dir, sources, "settings-mcp", server, NAME, true)
    }
    fn skill_name(&self, p: &Pal, sources: &ConsoleSources, signed_in: bool, key: String, skill: &SkillInfo) -> El {
        skill_name::<H>(p, sources, signed_in, key, skill, NAME)
    }
    fn skills_link(&self, p: &Pal) -> El { skills_link::<H>(p, LINE) }
    fn load_failed(&self, p: &Pal, key: &str, message: &str, on_retry: fn(&mut dyn SettingsHost, &mut Tx)) -> El {
        load_failed_with::<H>(p, key, message, t!("common.retry"), on_retry)
    }
}

/// Settings › Extensions page (delegates through `split_bridge` on `wasm32`).
#[inline]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::extensions_view(s, p)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view_impl(s, p)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn view_impl<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    view_inner(s, s, p)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn view_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return rune::el() };
    view_inner(s, &WasmExtensionsOps::<H> { host, _marker: PhantomData }, p)
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn ExtensionsOps, p: &Pal) -> El {
    let tab = s.settings_pages().tab;
    let lead = (tab == ExtensionsTab::Plugins).then(|| ops.remote_gui_card(p)).flatten();
    let extra = (tab == ExtensionsTab::Plugins).then(|| s.plugin_extensions_section(p)).flatten();
    let (link, content) = match tab {
        ExtensionsTab::Mcps => (manage(p), mcps(s, ops, p)),
        ExtensionsTab::Plugins => (plugins_header_actions(s, ops, p), plugins_body(s, ops, p, extra.is_some())),
        ExtensionsTab::Skills => (ops.skills_link(p), skills_body(s, ops, p)),
    };
    let tab_id = match tab {
        ExtensionsTab::Mcps => "mcps",
        ExtensionsTab::Plugins => "plugins",
        ExtensionsTab::Skills => "skills",
    };
    extensions_page_frame(
        p,
        ops.switcher(p),
        tabs(p, ops, tab),
        tab_id,
        link,
        content,
        (lead, extra),
    )
}

#[inline(never)]
fn tab_pill_face(p: &Pal, id: &'static str, label: &'static str, picked: bool) -> El {
    let edge = if picked {
        p.border_muted
    } else {
        rune::Color::TRANSPARENT
    };
    let label_el = text(label)
        .font(TAB)
        .color(if picked { p.text } else { p.muted });
    let label_el = if picked {
        label_el
    } else {
        label_el.group_color(p.text)
    };
    let pill = with_prefixed_key("settings-extensions-tab-", id, |k| row().key(k))
        .role("tab")
        .label(label)
        .focusable(true)
        .focus_selected(picked)
        .controls(if picked {
            "settings-extensions-panel"
        } else {
            ""
        })
        .focus_default(p)
        .hover_group_focus()
        .h(24.0)
        .center()
        .radius(6.0)
        .border(0.5, edge)
        .border_layout()
        .child(
            row()
                .px(8.0)
                .border(0.5, rune::Color::TRANSPARENT)
                .border_layout()
                .center()
                .child(label_el),
        );
    if picked {
        pill.fill(p.layer3)
    } else {
        pill.hover(p.layer3)
    }
}

#[inline(never)]
fn tabs_bar(pills: Vec<El>) -> El {
    row().key("settings-extensions-tabs").role("tablist").label_static(t!("settings.tab.extensions")).focus_group().w_full().max_w(280.0).gap(6.0).pb(8.0).children(pills)
}

/// Pill tabs (`tabs-v2` pill in `.settings-subtabs`).
fn tabs(p: &Pal, ops: &dyn ExtensionsOps, on: ExtensionsTab) -> El {
    let pills = [
        (ExtensionsTab::Mcps, "mcps", t!("settings.extensions.tab.mcps")),
        (ExtensionsTab::Plugins, "plugins", t!("settings.extensions.tab.plugins")),
        (ExtensionsTab::Skills, "skills", t!("settings.extensions.tab.skills")),
    ]
    .into_iter()
    .map(|(tab, id, label)| ops.wire_tab(tab_pill_face(p, id, label, tab == on), tab))
    .collect();
    tabs_bar(pills)
}

fn manage(p: &Pal) -> El {
    text(t!("settings.extensions.manageConfig")).font(LINE).color(p.muted)
}

#[inline(never)]
fn plugins_has_packages(st: &State) -> bool {
    st.plugins.as_ref().and_then(|r| r.as_ref().ok()).is_some_and(|list| list.iter().any(|pl| pl.package_source().is_some()))
}

#[inline(never)]
fn plugins_header_actions(s: &dyn SettingsHost, ops: &dyn ExtensionsOps, p: &Pal) -> El {
    let st = &s.settings_pages().extensions;
    let check_btn = (plugins_has_packages(st) && plugin_update::supported(&st.updates)).then(|| {
        let checking = plugin_update::checking(&st.updates);
        let label = if checking { t!("settings.plugins.checking") } else { t!("settings.plugins.check") };
        ops.wire_check_updates(widgets::button(label, ButtonVariant::GhostMuted).control_size(ControlSize::Regular).disabled(checking))
            .build(&kit(p))
            .key("settings-plugins-check")
            .busy(checking)
    });
    row().gap(12.0).center_y().child(manage(p)).children(check_btn)
}

/// `.settings-extension-row`: 56 pt tall with its rule. The last row has no rule.
fn extension_row(p: &Pal, key: String, lead: El, name: El, badge: Option<El>, trailing: Option<El>, last: bool) -> El {
    let r = row()
        .key(key)
        .w_full()
        .min_h(56.0)
        .py(16.0)
        .gap(16.0)
        .center_y()
        .child(row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(lead).child(name).children(badge))
        .children(trailing);
    if last { r } else { r.child(rule(0.5, p.border).pin(Some(0.0), None, Some(0.0), Some(0.0))) }
}

#[inline(never)]
fn finish_with_sources(p: &Pal, ops: &dyn ExtensionsOps, key: &str, rows: Vec<El>, sources_failed: bool) -> Vec<El> {
    let mut out = Vec::new();
    if !rows.is_empty() {
        out.push(catalog_card(p, key, rows, false));
    }
    if sources_failed {
        out.push(ops.load_failed(
            p,
            "settings-extensions-sources-failed",
            t!("settings.extensions.sources.loadFailed"),
            retry_sources,
        ));
    }
    out
}

#[inline(never)]
fn sorted_mcps(s: &dyn SettingsHost, dir: &str) -> Vec<McpServer> {
    let active = (!dir.is_empty()).then(|| s.mcp_servers(dir)).flatten();
    let mut list: Vec<McpServer> = s.mcp_servers("").unwrap_or_default().iter()
        .map(|srv| active.and_then(|a| a.iter().find(|item| item.name == srv.name)).cloned().unwrap_or_else(|| srv.clone()))
        .collect();
    list.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
    list
}

#[inline(never)]
fn mcps(s: &dyn SettingsHost, ops: &dyn ExtensionsOps, p: &Pal) -> Vec<El> {
    let st = &s.settings_pages().extensions;
    let dir = st.active_dir.as_deref().unwrap_or("");
    let list = sorted_mcps(s, dir);
    let n = list.len();
    let rows: Vec<El> = list.iter().enumerate().map(|(k, m)| {
        let (dot, name_el, badge, trailing) = ops.mcp_row_parts(s, p, dir, &st.sources, m);
        extension_row(p, format!("settings-mcp-{}", m.name), dot, name_el, badge, Some(trailing), k + 1 == n)
    }).collect();
    finish_with_sources(p, ops, "settings-mcps", rows, st.sources.failed())
}

#[inline(never)]
fn plugin_row(p: &Pal, label: String, trailing: Option<El>, last: bool) -> El {
    extension_row(p, format!("settings-plugins-{label}"), icon(&ic::CUBE, 16.0).color(p.icon_muted), text(label).font(NAME).color(p.text).shrink().truncate(), None, trailing, last)
}

/// Inline copy of `pages::revealed` so `settings_extensions` adds no cross-split edge on `wasm32`.
fn reveal_wrap(p: &Pal, lit: Option<bool>, inset: f32, row: El) -> El {
    let fade = rune::Curve::tween(1.8, rune::Easing::cubic(0.0, 0.0, 0.58, 1.0));
    let mark = rune::el()
        .key("search-reveal")
        .pin(Some(-inset), Some(0.0), Some(-inset), Some(0.0))
        .radius(6.0)
        .fill(p.layer3)
        .opacity(if lit == Some(true) { 1.0 } else { 0.0 })
        .opacity_motion(if lit == Some(true) { rune::Anim::INSTANT } else { fade.into() });
    col().w_full().child(mark).child(row)
}

#[inline(never)]
fn gui_plugin_row(p: &Pal, g: GuiPluginRow, update: Option<El>, last: bool) -> El {
    let lead = if g.error.is_some() {
        widgets::status_dot(p, "failed").shrink_by(0.0)
    } else {
        icon(&ic::CUBE, 16.0).color(p.icon_muted).shrink_by(0.0)
    };
    let subtitle = if let Some(full_err) = g.error {
        let first = full_err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        let summary = first.strip_prefix("Error: ").map(str::trim).filter(|s| !s.is_empty()).unwrap_or(first).to_owned();
        (!summary.is_empty()).then(|| text(summary).key("about").font(UI_SMALL).color(p.danger).truncate().help(full_err).help_above())
    } else {
        g.description.map(|desc| text(desc.clone()).key("about").font(UI_SMALL).color(p.muted).truncate().help_when_truncated(desc).help_above())
    };
    let left = row().grow(1.0).shrink().min_w(0.0).gap(8.0);
    let left = if subtitle.is_some() { left.items_start() } else { left.center_y() };
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(text(g.name.clone()).key("title").font(NAME).color(p.text).truncate().help_when_truncated(g.name).help_above())
        .children(subtitle);
    let trailing = row().gap(8.0).center_y().shrink_by(0.0).children(update).child(g.controls);
    let r = row()
        .key(format!("setting-plugin-{}", g.id))
        .w_full()
        .min_h(56.0)
        .py(14.0)
        .gap(16.0)
        .center_y()
        .child(left.child(lead).child(copy))
        .child(trailing);
    let r = if last { r } else { r.child(rule(0.5, p.border).pin(Some(0.0), None, Some(0.0), Some(0.0))) };
    reveal_wrap(p, g.reveal, 16.0, r)
}

enum PluginEntry {
    Server { label: String, trailing: Option<El> },
    Gui { row: Box<GuiPluginRow>, update: Option<El> },
}

impl PluginEntry {
    fn sort_name(&self) -> &str {
        match self {
            Self::Server { label, .. } => label,
            Self::Gui { row, .. } => &row.name,
        }
    }
    fn sort_id(&self) -> &str {
        match self {
            Self::Server { label, .. } => label,
            Self::Gui { row, .. } => &row.id,
        }
    }
}

fn plugin_update_button(st: &State, ops: &dyn ExtensionsOps, p: &Pal, pl: &PluginInfo, name: &str) -> Option<El> {
    let (target, outdated, updating) = pl.package_source()?;
    let v = plugin_update::view(&st.updates, target, outdated, updating);
    (v.outdated || v.updating).then(|| {
        let btn_text = if v.updating { t!("settings.plugins.updating") } else { t!("settings.plugins.update") };
        let btn = ops
            .wire_update_plugin(
                widgets::button(btn_text, ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Regular)
                    .disabled(v.updating),
                target.to_owned(),
            )
            .build(&kit(p));
        with_prefixed_key("settings-plugin-update-", target, |k| btn.key(k))
            .label(t!("settings.plugins.update.label", name = name))
            .busy(v.updating)
    })
}

#[inline(never)]
fn plugins_body(s: &dyn SettingsHost, ops: &dyn ExtensionsOps, p: &Pal, has_extra: bool) -> Vec<El> {
    let st = &s.settings_pages().extensions;
    let mut gui_rows = s.gui_plugin_rows(p);
    let mut entries: Vec<PluginEntry> = Vec::new();
    let mut out = Vec::new();
    match &st.plugins {
        None => {
            if gui_rows.is_empty() && !has_extra {
                out.push(text(t!("common.loading")).font(BODY).color(p.muted));
            }
        }
        Some(Err(())) => {
            out.push(ops.load_failed(p, "settings-extensions-plugins-failed", t!("settings.extensions.plugins.loadFailed"), retry_plugins));
        }
        Some(Ok(list)) => {
            let can_update = plugin_update::supported(&st.updates);
            for pl in list.iter().filter(|pl| !pl.is_builtin()) {
                let local_path = match &pl.source {
                    PluginSource::Local { path } if !path.is_empty() => Some(opencode_kit::path::trim(path)),
                    _ => None,
                };
                let matched = pl.id.as_deref().filter(|id| !id.is_empty())
                    .and_then(|pid| gui_rows.iter().position(|g| g.server_id.as_deref() == Some(pid)))
                    .or_else(|| local_path.and_then(|lp| gui_rows.iter().position(|g| g.local_dir.as_deref().is_some_and(|d| opencode_kit::path::same(opencode_kit::path::trim(d), lp)))))
                    .map(|pos| gui_rows.swap_remove(pos));
                if let Some(g) = matched {
                    let update = can_update.then(|| plugin_update_button(st, ops, p, pl, &g.name)).flatten();
                    entries.push(PluginEntry::Gui { row: Box::new(g), update });
                } else {
                    let label = pl.label();
                    let trailing = can_update.then(|| plugin_update_button(st, ops, p, pl, &label)).flatten();
                    entries.push(PluginEntry::Server { label, trailing });
                }
            }
        }
    }
    entries.extend(gui_rows.into_iter().map(|g| PluginEntry::Gui { row: Box::new(g), update: None }));
    if !entries.is_empty() {
        entries.sort_by(|a, b| rune::text::compare_names(a.sort_name(), b.sort_name()).then_with(|| a.sort_id().cmp(b.sort_id())));
        let total = entries.len();
        let rows: Vec<El> = entries
            .into_iter()
            .enumerate()
            .map(|(k, entry)| match entry {
                PluginEntry::Server { label, trailing } => plugin_row(p, label, trailing, k + 1 == total),
                PluginEntry::Gui { row, update } => gui_plugin_row(p, *row, update, k + 1 == total),
            })
            .collect();
        out.push(catalog_card(p, "settings-plugins", rows, false));
    }
    out
}

#[inline(never)]
fn sorted_skills(st: &State) -> Vec<&SkillInfo> {
    let mut skills: Vec<&SkillInfo> = st.skills.as_deref().unwrap_or_default().iter().collect();
    skills.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
    skills
}

#[inline(never)]
fn skill_row(p: &Pal, name: &str, name_el: El, last: bool) -> El {
    extension_row(p, format!("settings-skills-{name}"), icon(&ic::POST_SKILL, 16.0).color(p.icon_muted), name_el, None, None, last)
}

#[inline(never)]
fn skills_body(s: &dyn SettingsHost, ops: &dyn ExtensionsOps, p: &Pal) -> Vec<El> {
    let st = &s.settings_pages().extensions;
    let signed_in = console_signed_in(s, st.active_dir.as_deref());
    let skills = sorted_skills(st);
    let total = skills.len();
    let rows: Vec<El> = skills.iter().enumerate().map(|(k, sk)| {
        let name_el = ops.skill_name(p, &st.sources, signed_in, format!("settings-skill-console-{}", sk.name), sk);
        skill_row(p, &sk.name, name_el, k + 1 == total)
    }).collect();
    finish_with_sources(p, ops, "settings-skills", rows, st.sources.failed())
}
