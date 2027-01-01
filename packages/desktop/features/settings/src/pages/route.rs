//! Settings page routing metadata (`settings/route.ts`, `settings/pages.ts`): root tabs,
//! inline sub-tab routes, plugin pages, project sub-pages, rail labels, and icons.

use opencode_i18n::t;
use rune::Icon;
use rune_theme_opencode::icons as ic;

use super::project;

/// A page of Settings: Desktop's root tabs, inline sub-tab routes, a plugin's page, or a project's tab.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Page {
    Providers,
    Models,
    Roles,
    Extensions,
    Projects,
    Worktrees,
    /// General app settings (`general`).
    #[default]
    General,
    Appearance,
    /// Session defaults, composer behavior, and timeline display (`chat`).
    Chat,
    Notifications,
    Shortcuts,
    Terminal,
    Servers,
    Devices,
    Experimental,
    About,
    /// A plugin's own page (`SettingsPage` without a host page), by its contribution key.
    Plugin(String),
    /// A project's own pages (`SettingsProjectView`), by its folder.
    Project(String, project::Tab),
}

impl Page {
    /// The tab id Desktop's route names it by (`?tab=`), for settings search and plugins.
    pub fn id(&self) -> &str {
        match self {
            Page::Providers => "providers",
            Page::Models => "models",
            Page::Roles => "roles",
            Page::Extensions => "extensions",
            Page::Projects => "projects",
            Page::Worktrees => "workspaces",
            Page::General => "general",
            Page::Appearance => "appearance",
            Page::Chat => "chat",
            Page::Notifications => "notifications",
            Page::Shortcuts => "shortcuts",
            Page::Terminal => "terminal",
            Page::Servers => "servers",
            Page::Devices => "devices",
            Page::Experimental => "experimental",
            Page::About => "about",
            Page::Plugin(id) => id,
            Page::Project(_, tab) => tab.id(),
        }
    }

    /// The top-level rail item that stays highlighted while this page (or inline sub-tab) is open.
    pub fn rail_page(&self) -> &Page {
        match self {
            Page::Roles => &Page::Models,
            Page::Worktrees => &Page::Projects,
            other => other,
        }
    }

    /// The page tab `id` names; a plugin's page otherwise.
    pub fn parse(id: &str) -> Page {
        match id {
            "providers" => Page::Providers,
            "models" => Page::Models,
            "roles" => Page::Roles,
            "extensions" | "plugins" => Page::Extensions,
            "projects" => Page::Projects,
            "workspaces" | "worktrees" => Page::Worktrees,
            "general" | "preferences" | "system" | "updates" | "" => Page::General,
            "appearance" => Page::Appearance,
            "chat" | "sessions" | "timeline" => Page::Chat,
            "notifications" => Page::Notifications,
            "shortcuts" | "keybinds" => Page::Shortcuts,
            "terminal" => Page::Terminal,
            "servers" | "server" => Page::Servers,
            "devices" => Page::Devices,
            "experimental" => Page::Experimental,
            "about" => Page::About,
            // A project's page names no project; its list stands in.
            "project-general" | "project-workspaces" | "project-extensions" => Page::Projects,
            other => Page::Plugin(other.to_owned()),
        }
    }

    /// Its name (`pageLabels`), as settings search places a result.
    pub fn label(&self) -> &'static str {
        match self {
            Page::Providers => t!("settings.providers.title"),
            Page::Models => t!("settings.models.title"),
            Page::Roles => t!("settings.roles.title"),
            Page::Extensions => t!("settings.tab.extensions"),
            Page::Projects => t!("settings.tab.projects"),
            Page::Worktrees => t!("settings.tab.workspaces"),
            Page::General => t!("settings.general.section.general"),
            Page::Appearance => t!("settings.general.section.appearance"),
            Page::Chat => t!("rune.settings.tab.chat"),
            Page::Notifications => t!("settings.tab.notifications"),
            Page::Shortcuts => t!("settings.shortcuts.title"),
            Page::Terminal => t!("rune.settings.tab.terminal"),
            Page::Servers => t!("settings.section.server"),
            Page::Devices => t!("rune.settings.tab.devices"),
            Page::Experimental => t!("settings.tab.experimental"),
            Page::About => t!("settings.tab.about"),
            Page::Plugin(_) => "",
            Page::Project(_, tab) => tab.label(),
        }
    }

    /// Its name in the rail, which calls Shortcuts by its short name.
    pub fn tab_label(&self) -> &'static str {
        match self {
            Page::Shortcuts => t!("settings.tab.shortcuts"),
            other => other.label(),
        }
    }

    /// It shows one server's settings (`serverTabs` and a project's pages): Settings' own server
    /// ([`super::servers::Scope`]), with the switcher, or the unavailable page while it can't load.
    pub fn per_server(&self) -> bool {
        matches!(
            self,
            Page::Providers | Page::Models | Page::Roles | Page::Extensions | Page::Projects | Page::Worktrees | Page::Devices | Page::Project(..)
        )
    }

    /// Its rail icon (`pageIcons`).
    pub fn icon(&self) -> &'static Icon {
        match self {
            Page::Providers => &ic::PROVIDERS,
            Page::Models => &ic::MODELS,
            Page::Roles => &ic::OUTLINE_BRAIN,
            Page::Extensions | Page::Plugin(_) => &ic::EXTENSIONS,
            Page::Projects => &ic::FOLDER,
            Page::Worktrees => &ic::OUTLINE_WORKTREE,
            Page::General => &ic::SLIDERS,
            Page::Appearance => &ic::APPEARANCE,
            Page::Chat => &ic::COMMENT,
            Page::Notifications => &ic::NOTIFICATIONS,
            Page::Shortcuts => &ic::KEYBOARD,
            Page::Terminal => &ic::TERMINAL,
            Page::Servers => &ic::SERVER,
            Page::Devices => &ic::MONITOR,
            Page::Experimental => &ic::FLASK,
            Page::About => &ic::INFO,
            Page::Project(_, tab) => tab.icon(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtensionsTab {
    #[default]
    Mcps,
    Plugins,
    Skills,
}