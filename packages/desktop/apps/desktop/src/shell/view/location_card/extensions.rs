//! The location card's Extensions submenus (MCP, Plugins and Skills): the active server's
//! extension lists, read when the card opens, plus their toggles, setup drafts, configuration
//! file actions and a skill's `SKILL.md` opened in a side tab.

#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;

use opencode_i18n::t;
use opencode_kit::client::PluginEndpoint;
use opencode_kit::integration::{McpServer, McpStatus};
use opencode_kit::model::{PluginInfo, PluginState, SkillInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use crate::App;
use crate::jobs::Apply;
use crate::popup::{Item, Menu};

use super::reshow;

/// One active server/location's extension lists, each read when the card opens.
#[derive(Default)]
pub(super) struct Cache {
    entry: Option<Entry>,
}

struct Entry {
    server: ServerKey,
    dir: String,
    mcp: Load<Vec<McpServer>>,
    plugins: Load<Vec<PluginInfo>>,
    skills: Load<Vec<SkillInfo>>,
}

enum Load<T> {
    Loading,
    Ready(T),
    Failed,
}

impl<T> Load<T> {
    fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(list) => Some(list),
            Self::Loading | Self::Failed => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Service {
    Mcp,
    Plugins,
    Skills,
}

impl Service {
    fn key(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Plugins => "plugins",
            Self::Skills => "skills",
        }
    }
}

enum ConfigResult {
    Setup(String),
    Path(Option<String>),
}

impl Cache {
    fn set_empty(&mut self, server: &ServerKey, dir: &str) {
        self.entry = Some(Entry {
            server: server.clone(),
            dir: dir.to_owned(),
            mcp: Load::Ready(Vec::new()),
            plugins: Load::Ready(Vec::new()),
            skills: Load::Ready(Vec::new()),
        });
    }

    fn begin(&mut self, server: &ServerKey, dir: &str) {
        if self.entry.as_ref().is_some_and(|e| e.server == *server && e.dir == dir) {
            return;
        }
        self.entry = Some(Entry {
            server: server.clone(),
            dir: dir.to_owned(),
            mcp: Load::Loading,
            plugins: Load::Loading,
            skills: Load::Loading,
        });
    }

    fn apply(
        &mut self,
        server: &ServerKey,
        dir: &str,
        mcp: Result<Vec<McpServer>, ()>,
        plugins: Result<Vec<PluginInfo>, ()>,
        skills: Result<Vec<SkillInfo>, ()>,
    ) -> bool {
        let Some(entry) = self.entry.as_mut().filter(|e| e.server == *server && e.dir == dir) else {
            return false;
        };
        entry.mcp = match mcp {
            Ok(mut list) => {
                list.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
                Load::Ready(list)
            }
            Err(()) => Load::Failed,
        };
        entry.plugins = match plugins {
            Ok(mut list) => {
                list.retain(|plugin| !plugin.is_builtin());
                Load::Ready(list)
            }
            Err(()) => Load::Failed,
        };
        entry.skills = match skills {
            Ok(mut list) => {
                list.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
                Load::Ready(list)
            }
            Err(()) => Load::Failed,
        };
        true
    }

    fn mcp_status(&self, name: &str) -> Option<McpStatus> {
        let entry = self.entry.as_ref()?;
        entry.mcp.ready()?.iter().find(|server| server.name == name).map(|server| server.status.clone())
    }

    fn skill_path(&self, index: usize) -> Option<&str> {
        let entry = self.entry.as_ref()?;
        let path = &entry.skills.ready()?.get(index)?.path;
        (!path.is_empty()).then_some(path.as_str())
    }

    pub(super) fn forget_server(&mut self, server: &ServerKey) {
        if self.entry.as_ref().is_some_and(|e| e.server == *server) {
            self.entry = None;
        }
    }

    pub(super) fn has_prunable(
        &self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) -> bool {
        self.entry.as_ref().is_some_and(|e| {
            !keep_server(&e.server) || !keep_dir(&e.server, &opencode_servers::home::same_directory_key(&e.dir))
        })
    }

    pub(super) fn prune_maintenance(
        &mut self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) {
        if self.has_prunable(keep_server, keep_dir) {
            self.entry = None;
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let Some(entry) = &self.entry else { return 0 };
        let mut total = entry.dir.capacity();
        if !entry.server.0.is_empty() && seen_bytes.insert(std::sync::Arc::as_ptr(&entry.server.0).cast::<()>().addr()) {
            total = total.saturating_add(entry.server.0.len());
        }
        if let Some(list) = entry.mcp.ready() {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<McpServer>()));
            for server in list {
                total = total.saturating_add(server.name.capacity());
                if let McpStatus::Failed(error) | McpStatus::NeedsAuth(error) = &server.status {
                    total = total.saturating_add(error.capacity());
                }
            }
        }
        if let Some(list) = entry.plugins.ready() {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<PluginInfo>()));
            for plugin in list {
                total = total.saturating_add(plugin.id.as_ref().map_or(0, String::capacity));
                match &plugin.source {
                    opencode_kit::model::PluginSource::Package { target, version, .. } => {
                        total = total
                            .saturating_add(target.capacity())
                            .saturating_add(version.as_ref().map_or(0, String::capacity));
                    }
                    opencode_kit::model::PluginSource::Local { path } => total = total.saturating_add(path.capacity()),
                    opencode_kit::model::PluginSource::Unknown(kind) => total = total.saturating_add(kind.capacity()),
                    other => {
                        let _ = other;
                    }
                }
                if let PluginState::Failed { error, r#ref } = &plugin.state {
                    total = total
                        .saturating_add(error.capacity())
                        .saturating_add(r#ref.as_ref().map_or(0, |s| s.len()));
                }
                if let PluginState::Unknown(kind) = &plugin.state {
                    total = total.saturating_add(kind.capacity());
                }
            }
        }
        if let Some(list) = entry.skills.ready() {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<SkillInfo>()));
            for skill in list {
                total = total
                    .saturating_add(skill.id.capacity())
                    .saturating_add(skill.name.capacity())
                    .saturating_add(skill.path.capacity());
            }
        }
        total
    }
}

/// Reads the active server's MCP servers, plugins and skills for the session folder.
pub(super) fn open(s: &mut App, server: &ServerKey, dir: &str) {
    if !s.live() {
        s.location.extensions.set_empty(server, dir);
        return;
    }
    s.location.extensions.begin(server, dir);
    let srv_key = server.clone();
    let dir_key = dir.to_owned();
    s.job_async(move |srv| async move {
        let at = (!dir_key.is_empty()).then_some(dir_key.as_str());
        let mcp = srv.mcp_servers(at).await.map_err(|_| ());
        let plugins = srv.list_plugins(at).await.ok().and_then(PluginEndpoint::into_option).ok_or(());
        let skills = srv.list_skills(at).await.ok().and_then(PluginEndpoint::into_option).ok_or(());
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if s.location.extensions.apply(&srv_key, &dir_key, mcp, plugins, skills) {
                reshow(s, &srv_key, tx);
            }
        }) as Apply
    });
}

fn title_with_count(label: &str, count: usize) -> String {
    if count == 0 { label.to_owned() } else { format!("{label} ({count})") }
}

fn local_server(s: &App) -> bool {
    match &*s.source {
        crate::Source::Live { server, .. } => server.is_local(),
        crate::Source::Fixture => true,
    }
}

fn config_item(s: &App, menu: Menu, id: &str) -> Menu {
    if local_server(s) {
        menu.item(Item::new(id, t!("plugin.details.configure")).icon(&ic::SETTINGS_GEAR))
    } else {
        menu.item(Item::new(id, t!("plugin.details.copyConfigPath")).icon(&ic::OUTLINE_COPY))
    }
}

fn message_menu(label: &str, id: &str, message: &str) -> Menu {
    Menu::new(label).min_width(200.0).width(220.0).item(Item::new(id, message).detail())
}

pub(super) fn mcp_submenu(s: &App, dir: &str) -> (String, Menu) {
    let load = s.location.extensions.entry.as_ref().map(|entry| &entry.mcp);
    let count = load.and_then(Load::ready).map_or(0, Vec::len);
    let label = t!("plugin.details.mcp");
    let mut menu = Menu::new(label).min_width(200.0).width(220.0);
    match load {
        Some(Load::Ready(list)) if !list.is_empty() => {
            for server in list {
                let (checked, note, enabled) = match &server.status {
                    McpStatus::Connected => (true, None, true),
                    McpStatus::Disabled => (false, Some(t!("plugin.details.mcp.disabled").to_owned()), true),
                    McpStatus::NeedsAuth(_) => (false, Some(t!("plugin.details.needsAuth").to_owned()), true),
                    McpStatus::Failed(_) => (false, Some(t!("plugin.details.failed").to_owned()), true),
                    McpStatus::Pending => (false, Some(t!("plugin.details.connecting").to_owned()), false),
                };
                let busy = crate::mcp::busy(s, dir, &server.name);
                let mut item = Item::new(format!("ext-mcp:{}", server.name), server.name.clone())
                    .checked(checked)
                    .enabled(enabled && !busy);
                if let Some(note) = note {
                    item = item.note(note);
                }
                menu = menu.item(item);
            }
            menu = menu
                .separator()
                .item(Item::new("ext-mcp-manage", t!("plugin.details.mcp.manage")).icon(&ic::MCP));
            menu = config_item(s, menu, "ext-mcp-config");
        }
        Some(Load::Ready(_)) => {
            menu = menu
                .item(Item::new("ext-mcp-empty", t!("plugin.details.mcp.empty")).detail())
                .item(Item::new("ext-mcp-setup", t!("plugin.details.setup.mcp")).icon(&ic::PLUS))
                .separator();
            menu = config_item(s, menu, "ext-mcp-config");
        }
        Some(Load::Failed) => {
            menu = menu
                .item(Item::new("ext-mcp-failed", t!("common.requestFailed")).detail())
                .separator()
                .item(Item::new("ext-mcp-manage", t!("plugin.details.mcp.manage")).icon(&ic::MCP));
            menu = config_item(s, menu, "ext-mcp-config");
        }
        _ => {
            menu = menu.item(Item::new("ext-mcp-loading", t!("common.loading")).detail());
        }
    }
    (title_with_count(label, count), menu)
}

pub(super) fn plugins_submenu(s: &App) -> (String, Menu) {
    let load = s.location.extensions.entry.as_ref().map(|entry| &entry.plugins);
    let count = load.and_then(Load::ready).map_or(0, Vec::len);
    let label = t!("plugin.details.plugins");
    let mut menu = Menu::new(label).min_width(200.0).width(220.0);
    match load {
        Some(Load::Ready(list)) if !list.is_empty() => {
            for (i, plugin) in list.iter().enumerate() {
                let mut item = Item::new(format!("ext-plugin:{i}"), plugin.label()).enabled(false);
                if let Some(note) = plugin_status(plugin) {
                    item = item.note(note);
                }
                menu = menu.item(item);
            }
            menu = menu.separator();
            menu = config_item(s, menu, "ext-plugins-config");
        }
        Some(Load::Ready(_)) => {
            menu = message_menu(label, "ext-plugins-empty", t!("plugin.details.plugins.empty")).separator();
            menu = config_item(s, menu, "ext-plugins-config");
        }
        Some(Load::Failed) => {
            menu = message_menu(label, "ext-plugins-failed", t!("common.requestFailed")).separator();
            menu = config_item(s, menu, "ext-plugins-config");
        }
        _ => {
            menu = message_menu(label, "ext-plugins-loading", t!("common.loading"));
        }
    }
    (title_with_count(label, count), menu)
}

fn plugin_status(plugin: &PluginInfo) -> Option<String> {
    match &plugin.state {
        PluginState::Active => None,
        PluginState::Failed { .. } => Some(t!("plugin.details.failed").to_owned()),
        PluginState::Unknown(kind) if kind.as_str() != "active" && !kind.is_empty() => Some(kind.clone()),
        PluginState::Unknown(_) => None,
    }
}

pub(super) fn skills_submenu(s: &App) -> (String, Menu) {
    let load = s.location.extensions.entry.as_ref().map(|entry| &entry.skills);
    let count = load.and_then(Load::ready).map_or(0, Vec::len);
    let label = t!("plugin.details.skills");
    let mut menu = Menu::new(label).min_width(200.0).width(220.0);
    match load {
        Some(Load::Ready(list)) if !list.is_empty() => {
            for (i, skill) in list.iter().enumerate() {
                menu = menu.item(
                    Item::new(format!("ext-skill:{i}"), skill.name.clone())
                        .icon(&ic::FILE_DOCUMENT)
                        .enabled(!skill.path.is_empty()),
                );
            }
            menu = menu
                .separator()
                .item(Item::new("ext-skills-new", t!("plugin.details.setup.skills")).icon(&ic::PLUS));
            menu = config_item(s, menu, "ext-skills-config");
        }
        Some(Load::Ready(_)) => {
            menu = menu.item(Item::new("ext-skills-empty", t!("plugin.details.skills.empty")).detail()).separator();
            menu = menu
                .item(Item::new("ext-skills-new", t!("plugin.details.setup.skills")).icon(&ic::PLUS));
            menu = config_item(s, menu, "ext-skills-config");
        }
        Some(Load::Failed) => {
            menu = message_menu(label, "ext-skills-failed", t!("common.requestFailed")).separator();
            menu = menu
                .item(Item::new("ext-skills-new", t!("plugin.details.setup.skills")).icon(&ic::PLUS));
            menu = config_item(s, menu, "ext-skills-config");
        }
        _ => {
            menu = message_menu(label, "ext-skills-loading", t!("common.loading"));
        }
    }
    (title_with_count(label, count), menu)
}

fn new_draft_with_prompt(s: &mut App, directory: String, prompt: &str, tx: &mut Tx) {
    tx.instant();
    s.close_settings();
    if !directory.is_empty() {
        *s.default_dir = directory;
    }
    s.new_draft_tab(tx);
    s.composer.replace_text(prompt.to_owned());
    tx.settle();
}

fn global_directory(entries: &[Value], dir: &str) -> String {
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) != Some("directory") {
            continue;
        }
        if let Some(path) = entry.get("path").and_then(Value::as_str) {
            let root = path.trim_end_matches(['/', '\\']);
            if root.ends_with(".opencode") {
                return dir.to_owned();
            }
            return root.to_owned();
        }
    }
    dir.to_owned()
}

fn config_file(entries: &[Value], service: &str) -> Option<String> {
    let docs: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry.get("type").and_then(Value::as_str) == Some("document")
                && entry
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|path| path.ends_with(".json") || path.ends_with(".jsonc"))
        })
        .collect();
    for doc in docs.iter().rev() {
        if names_service(doc, service) {
            return path_of(doc);
        }
    }
    for doc in docs.iter().rev() {
        if sets_service(doc, service) {
            return path_of(doc);
        }
    }
    docs.first().and_then(|doc| path_of(doc))
}

fn path_of(entry: &Value) -> Option<String> {
    entry.get("path").and_then(Value::as_str).map(str::to_owned)
}

fn names_service(doc: &Value, service: &str) -> bool {
    let Some(info) = doc.get("info") else { return false };
    if service == "mcp" {
        return info
            .get("mcp")
            .and_then(|mcp| mcp.get("servers"))
            .and_then(Value::as_object)
            .is_some_and(|servers| !servers.is_empty());
    }
    info.get(service).and_then(Value::as_array).is_some_and(|list| !list.is_empty())
}

fn sets_service(doc: &Value, service: &str) -> bool {
    doc.get("info").and_then(|info| info.get(service)).is_some_and(|value| !value.is_null())
}

fn config_action(s: &mut App, sid: &str, server: &ServerKey, dir: &str, service: Service, setup: bool) {
    let sid = sid.to_owned();
    let server = server.clone();
    let dir = dir.to_owned();
    let prompt = setup.then(|| match service {
        Service::Mcp => t!("plugin.details.setup.mcp.prompt").to_owned(),
        Service::Plugins => t!("plugin.details.setup.plugins.prompt").to_owned(),
        Service::Skills => t!("plugin.details.setup.skills.prompt").to_owned(),
    });
    s.job_async(move |srv| async move {
        let entries = srv
            .config_entries((!dir.is_empty()).then_some(dir.as_str()))
            .await
            .ok()
            .and_then(PluginEndpoint::into_option);
        let result = entries.map(|list| {
            if setup {
                ConfigResult::Setup(global_directory(&list, &dir))
            } else {
                ConfigResult::Path(config_file(&list, service.key()))
            }
        });
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if *crate::servers::runtime::active(s) != server {
                return;
            }
            if !matches!(&*s.route, crate::Route::Session { id, .. } if id == &sid) {
                return;
            }
            match result {
                None => crate::status_toast::fail(s, t!("common.requestFailed"), String::new()),
                Some(ConfigResult::Setup(directory)) => {
                    let prompt = prompt.as_deref().unwrap_or_default();
                    new_draft_with_prompt(s, directory, prompt, tx);
                }
                Some(ConfigResult::Path(None)) => {
                    crate::status_toast::fail(s, t!("plugin.details.configFileMissing"), String::new());
                }
                Some(ConfigResult::Path(Some(path))) => {
                    if local_server(s) {
                        s.open_link(&sid, None, &path, tx);
                    } else {
                        tx.copy(path.clone());
                        crate::status_toast::succeed(s, t!("common.copied"), path);
                    }
                }
            }
        }) as Apply
    });
}

/// Runs the pick of an Extensions submenu row. Returns `true` when `id` belonged to one.
pub(super) fn pick(s: &mut App, id: &str, sid: &str, dir: &str, tx: &mut Tx) -> bool {
    if let Some(rest) = id.strip_prefix("ext-mcp:") {
        let status = s.location.extensions.mcp_status(rest);
        match status {
            Some(McpStatus::Failed(_)) => {
                crate::mcp::open_dialog(s, dir.to_owned(), Some(rest), tx);
            }
            Some(McpStatus::Pending) | None => {}
            Some(status) => {
                tx.instant();
                crate::mcp::toggle_server(s, dir, rest, status != McpStatus::Connected);
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("ext-skill:") {
        let index = rest.parse::<usize>().ok();
        let path = index
            .and_then(|index| s.location.extensions.skill_path(index))
            .map(str::to_owned);
        if let Some(path) = path {
            s.open_link(sid, None, &path, tx);
        }
        return true;
    }
    if id == "ext-mcp-manage" {
        s.run_command("mcp.toggle", tx);
        return true;
    }
    let action = match id {
        "ext-mcp-config" => Some((Service::Mcp, false)),
        "ext-mcp-setup" => Some((Service::Mcp, true)),
        "ext-plugins-config" => Some((Service::Plugins, false)),
        "ext-skills-new" => Some((Service::Skills, true)),
        "ext-skills-config" => Some((Service::Skills, false)),
        _ => None,
    };
    if let Some((service, setup)) = action {
        let server = crate::servers::runtime::active(s).clone();
        config_action(s, sid, &server, dir, service, setup);
        return true;
    }
    false
}
