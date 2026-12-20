//! Settings page routing metadata (`settings/route.ts`, `settings/pages.ts`): root tabs,
//! plugin pages, project sub-pages, rail labels, and icons.

use opencode_i18n::t;
use rune::Icon;
use rune_theme_opencode::icons as ic;

use super::project;

/// A page of Settings: Desktop's root tabs (`SettingsRootTab`), a plugin's page, or a project's tab.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Page {
    Providers,
    Models,
    Roles,
    /// While the server lists the `orchestrator` agent.
    Orchestrator,
    Secrets,
    Extensions,
    Projects,
    Worktrees,
    /// Preferences (`general`).
    #[default]
    General,
    Appearance,
    Notifications,
    Shortcuts,
    Servers,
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
            Page::Orchestrator => "orchestrator",
            Page::Secrets => "secrets",
            Page::Extensions => "extensions",
            Page::Projects => "projects",
            Page::Worktrees => "workspaces",
            Page::General => "general",
            Page::Appearance => "appearance",
            Page::Notifications => "notifications",
            Page::Shortcuts => "shortcuts",
            Page::Servers => "servers",
            Page::Experimental => "experimental",
            Page::About => "about",
            Page::Plugin(id) => id,
            Page::Project(_, tab) => tab.id(),
        }
    }

    /// The page tab `id` names; a plugin's page otherwise. `plugins` for the old Plugins page,
    /// which is Extensions' Plugins tab now.
    pub fn parse(id: &str) -> Page {
        match id {
            "providers" => Page::Providers,
            "models" => Page::Models,
            "roles" => Page::Roles,
            "orchestrator" => Page::Orchestrator,
            "secrets" => Page::Secrets,
            "extensions" | "plugins" => Page::Extensions,
            "projects" => Page::Projects,
            "workspaces" | "worktrees" => Page::Worktrees,
            "general" | "preferences" | "" => Page::General,
            "appearance" => Page::Appearance,
            "notifications" => Page::Notifications,
            "shortcuts" | "keybinds" => Page::Shortcuts,
            "servers" | "server" => Page::Servers,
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
            Page::Orchestrator => t!("rune.settings.orchestrator.title"),
            Page::Secrets => t!("settings.tab.secrets"),
            Page::Extensions => t!("settings.tab.extensions"),
            Page::Projects => t!("settings.tab.projects"),
            Page::Worktrees => t!("settings.tab.workspaces"),
            Page::General => t!("settings.tab.preferences"),
            Page::Appearance => t!("settings.general.section.appearance"),
            Page::Notifications => t!("settings.tab.notifications"),
            Page::Shortcuts => t!("settings.shortcuts.title"),
            Page::Servers => t!("settings.section.server"),
            Page::Experimental => t!("settings.tab.experimental"),
            Page::About => t!("settings.tab.about"),
            Page::Plugin(_) => "",
            Page::Project(_, tab) => tab.label(),
        }
    }

    /// Its name in the rail (`rootClientTabs`, `serverTabs`), which calls Shortcuts by its short name.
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
            Page::Providers | Page::Models | Page::Roles | Page::Orchestrator | Page::Secrets | Page::Extensions | Page::Projects | Page::Worktrees | Page::Project(..)
        )
    }

    /// Its rail icon (`pageIcons`).
    pub fn icon(&self) -> &'static Icon {
        match self {
            Page::Providers => &ic::PROVIDERS,
            Page::Models => &ic::MODELS,
            Page::Roles => &ic::OUTLINE_BRAIN,
            Page::Orchestrator => &ic::OUTLINE_STEER,
            Page::Secrets => &ic::LOCK,
            Page::Extensions | Page::Plugin(_) => &ic::EXTENSIONS,
            Page::Projects => &ic::FOLDER,
            Page::Worktrees => &ic::OUTLINE_WORKTREE,
            Page::General => &ic::SLIDERS,
            Page::Appearance => &ic::APPEARANCE,
            Page::Notifications => &ic::NOTIFICATIONS,
            Page::Shortcuts => &ic::KEYBOARD,
            Page::Servers => &ic::SERVER,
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
