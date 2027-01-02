//! Settings search (`settings/search.tsx`, `search-index.ts`, `search-results.ts`,
//! `search-machine.ts`): the rail's field finds pages, every row of every page, the servers and
//! their projects, and what plugins' manifests and pages declare. Its results take the page
//! list's place in the rail, grouped under sticky headers; opening one shows its page, scrolls
//! its row to the middle and lights it for 1.8 s, while the results stay beside it. ⌘F
//! (`settings.search.focus`) focuses the field; Escape clears it, then leaves Settings. The same
//! index answers the command palette's Settings results ([`palette`], [`reveal`]).

use std::borrow::Cow;
use std::rc::Rc;

use opencode_i18n::{key, t};
use opencode_kit::servers::ServerKey;
use opencode_ui::keymap::{self, Bind};
use rune::{Icon, Key, KeyEvent, TextEdit, Tx};

use crate::host::{PluginSearchItem, SettingsHost};
use crate::pages::{self, ExtensionsTab, Page};

mod cache;
mod view;

pub(crate) use cache::Snapshot;
pub use view::{field, results};
pub(crate) use view::results_with;

/// How many results show before "Narrow your search" (`shown`'s 60).
const SHOWN: usize = 60;
/// How long a revealed row stays lit before starting its fade.
const REVEAL_LIT_S: f64 = 0.05;
/// How long a revealed row stays lit (`settings-search-reveal`).
const REVEAL_S: f64 = 1.8;

/// One thing settings search finds.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub description: String,
    pub keywords: String,
    /// What it belongs to: a server's name, a plugin's, or nothing for the app's own.
    pub owner: String,
    /// Where it is, as the result names it: "Preferences / General", "Appearance".
    pub where_: String,
    pub page: Page,
    /// The row it reveals (`data-action`), none for a page.
    pub target: Option<String>,
    pub subtab: Option<ExtensionsTab>,
    /// A page of its own ("Pages").
    pub top: bool,
    /// A server or a project rather than a setting.
    pub entity: bool,
    pub project: Option<String>,
    pub icon: &'static Icon,
    /// The server whose page it's on, when Settings lists more than one: opening it shows that
    /// server's pages.
    pub server: Option<ServerKey>,
}

/// The rail's search: its field, the lit and opened results, and the row being revealed.
#[derive(Default)]
pub struct Find {
    pub query: TextEdit,
    /// The result the arrows light, by id.
    pub highlighted: Option<String>,
    /// The result opened last (`aria-current`), by id.
    pub selected: Option<String>,
    /// The target id opened from search or palette, kept for the visit so collapsible sections
    /// (such as Settings > Browser > Advanced) can auto-reveal the target row.
    pub revealed_target: Option<String>,
    /// The row a result or the palette opened, lit then faded on the app's clock.
    reveal: Reveal,
    /// In narrow layouts, selecting a result collapses the results overlay until the query is edited or refocused.
    pub collapsed_narrow: bool,
}

/// Three-phase highlight-then-fade timer for the row opened from search or the command palette.
#[derive(Clone, Debug, Default, PartialEq)]
enum Reveal {
    #[default]
    Idle,
    /// First frame draws it lit until `fade_at`; `end_at` carries when the subsequent fade ends.
    Lit { target: String, fade_at: f64, end_at: f64 },
    /// Fading out until `end_at`.
    Fading { target: String, end_at: f64 },
}

enum RevealEvent {
    Start { target: String, now: f64 },
    Tick { now: f64 },
    Clear,
}

enum RevealEffect {
    None,
    Changed { wake_after: Option<std::time::Duration> },
}

impl Reveal {
    fn step(&mut self, event: RevealEvent) -> RevealEffect {
        match (std::mem::take(self), event) {
            (_, RevealEvent::Start { target, now }) => {
                *self = Self::Lit { target, fade_at: now + REVEAL_LIT_S, end_at: now + REVEAL_S + 0.1 };
                RevealEffect::Changed { wake_after: Some(std::time::Duration::from_millis(50)) }
            }
            (Self::Idle, RevealEvent::Clear | RevealEvent::Tick { .. }) => RevealEffect::None,
            (Self::Lit { .. } | Self::Fading { .. }, RevealEvent::Clear) => {
                RevealEffect::Changed { wake_after: None }
            }
            (Self::Lit { target, fade_at, end_at }, RevealEvent::Tick { now }) => {
                if now > fade_at {
                    *self = Self::Fading { target, end_at };
                    RevealEffect::Changed { wake_after: Some(std::time::Duration::from_secs_f64(REVEAL_S + 0.1)) }
                } else {
                    *self = Self::Lit { target, fade_at, end_at };
                    RevealEffect::None
                }
            }
            (Self::Fading { target, end_at }, RevealEvent::Tick { now }) => {
                if now > end_at {
                    RevealEffect::Changed { wake_after: None }
                } else {
                    *self = Self::Fading { target, end_at };
                    RevealEffect::None
                }
            }
        }
    }
}

/// Whether the rail shows results instead of its pages.
pub fn active(s: &dyn SettingsHost) -> bool {
    !s.settings_pages().find.query.text.trim().is_empty()
}

/// Target entry id opened from settings search or palette for the current visit.
pub fn revealed_target(s: &dyn SettingsHost) -> Option<&str> {
    s.settings_pages().find.revealed_target.as_deref()
}

/// Whether row `target` is being revealed: `Some(true)` while lit, `Some(false)` while it fades.
pub fn reveal_of(s: &dyn SettingsHost, target: &str) -> Option<bool> {
    match &s.settings_pages().find.reveal {
        Reveal::Lit { target: t, .. } if t == target => Some(true),
        Reveal::Fading { target: t, .. } if t == target => Some(false),
        _ => None,
    }
}

/// Active search-reveal target and phase (`Some((target, lit))`, or `None` when idle) for
/// invalidating memoized plugin Settings sections across `Idle -> Lit -> Fading -> Idle`.
pub fn reveal_stamp(s: &dyn SettingsHost) -> Option<(&str, bool)> {
    match &s.settings_pages().find.reveal {
        Reveal::Lit { target, .. } => Some((target.as_str(), true)),
        Reveal::Fading { target, .. } => Some((target.as_str(), false)),
        Reveal::Idle => None,
    }
}

/// Clears the search, as Escape or closing Settings does.
pub fn clear(s: &mut dyn SettingsHost) {
    let find = &mut s.settings_pages_mut().find;
    let focused = find.query.focused;
    *find = Find::default();
    find.query.focused = focused;
}

/// A page opened from the rail ends the reveal, as another view does.
pub fn leave(s: &mut dyn SettingsHost) {
    s.settings_pages_mut().find.revealed_target = None;
    s.settings_pages_mut().find.reveal.step(RevealEvent::Clear);
}

/// Starts the lit row's fade after its first frame, and drops it once faded.
pub fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let now = s.clock();
    let open = s.settings_open();
    match &s.settings_pages().find.reveal {
        Reveal::Idle => return false,
        Reveal::Lit { fade_at, .. } if open && now <= *fade_at => {
            tx.wake_after(std::time::Duration::from_millis(50));
            return false;
        }
        Reveal::Fading { end_at, .. } if open && now <= *end_at => return false,
        _ => {}
    }
    let event = if !open { RevealEvent::Clear } else { RevealEvent::Tick { now } };
    match s.settings_pages_mut().find.reveal.step(event) {
        RevealEffect::Changed { wake_after } => {
            if let Some(d) = wake_after {
                tx.wake_after(d);
            }
            true
        }
        RevealEffect::None => false,
    }
}

/// Every entry: the pages, then each page's rows, the plugins', the server and its projects.
pub fn index(s: &dyn SettingsHost) -> Vec<Entry> {
    cache::cached_index(s).entries.iter().map(|p| p.entry.clone()).collect()
}

/// Looks up one indexed entry by id from the cached Settings search index.
pub fn find_by_id(s: &dyn SettingsHost, id: &str) -> Option<Entry> {
    cache::find_by_id(s, id)
}

fn build_index(s: &dyn SettingsHost, inputs: &cache::IndexInputs<'_>) -> Vec<Entry> {
    let mut out = Vec::new();
    let servers = inputs.servers;
    let selected = inputs.selected;
    let multiple = servers.len() > 1;
    let link_enabled = pages::devices::link_enabled(s);
    for page in crate::shell::groups_with(s, inputs.plugin_pages).into_iter().flatten() {
        let label = match &page {
            Page::Plugin(id) => inputs
                .plugin_pages
                .iter()
                .find(|p| p.id == *id)
                .map_or_else(|| id.clone(), |p| p.title.clone()),
            Page::Link => pages::devices::page_label(link_enabled, multiple).to_owned(),
            other => other.tab_label().to_owned(),
        };
        let keywords = match page {
            Page::Shortcuts => "keybind keyboard hotkey",
            Page::About => "version license credits",
            Page::Experimental => "experiments preview beta",
            Page::Worktrees => "workspaces disk usage cleanup delete",
            Page::Providers => "connect api key credentials",
            Page::Models => "model picker visibility",
            Page::Roles => "subagents agents general explore title model",
            Page::General => "preferences language spellcheck updates background tray",
            Page::Chat => "sessions timeline messages composer defaults transcript detail code wrap",
            Page::Terminal => "shell console font leader marks integration",
            Page::Link if link_enabled => "link opencode link devices workers clients paired pair pairing phone mobile remote server servers add server join connection remove unlink",
            Page::Link => "server servers add server join connection remote",
            _ => "",
        };
        let id = format!("{}::{label}", page.id());
        out.push(entry(id, &page, &label, &label, None, keywords, "", true));
    }
    let mut add = |page: Page, target: &str, title: opencode_i18n::Key, section: Option<opencode_i18n::Key>, description: Option<opencode_i18n::Key>, keywords: &str| {
        let text = |key: opencode_i18n::Key| opencode_i18n::I18N.text(key);
        let where_ = match section {
            Some(s) => format!("{} / {}", page.label(), text(s)),
            None => page.label().to_owned(),
        };
        let id = format!("{}:{target}", page.id());
        out.push(entry(id, &page, text(title), &where_, Some(target), keywords, description.map_or("", text), false));
    };
    // A server's own rows are indexed only for the server its pages show, while they can load
    // (`canIndexServerSettings`).
    // Single-source switch and choice rows share titles, descriptions, keywords, and visibility
    // predicates with their page renderers (`crate::preferences`).
    for row in crate::preferences::all() {
        let Some(meta) = row.search else { continue };
        if !row.is_visible(s) {
            continue;
        }
        add(row.page.to_page(), row.key.target, row.title, row.section, row.search_description_key(), meta.keywords);
    }
    for (page, target, title, section, description, keywords) in CUSTOM_ROWS {
        if *target == "settings-shell" && !selected.availability.can_index() {
            continue;
        }
        add(page.clone(), target, *title, *section, *description, keywords);
    }
    if selected.availability.can_index() {
        if s.settings().model_roles() {
            add(
                Page::Roles,
                "settings-subagent-model-general",
                key!("settings.roles.subagent.general.title"),
                Some(key!("settings.roles.section.subagents")),
                Some(key!("settings.roles.subagent.general.description")),
                "subagent general agent model override default session",
            );
            add(
                Page::Roles,
                "settings-subagent-model-explore",
                key!("settings.roles.subagent.explore.title"),
                Some(key!("settings.roles.section.subagents")),
                Some(key!("settings.roles.subagent.explore.description")),
                "subagent explore search agent model override default session",
            );
        }
        let (title_page, title_section) = if s.settings().model_roles() {
            (Page::Roles, Some(key!("settings.roles.section.background")))
        } else {
            (Page::Models, None)
        };
        add(
            title_page,
            "settings-title-model",
            key!("settings.models.titleModel.title"),
            title_section,
            Some(key!("settings.models.titleModel.description")),
            "title name thread regenerate ai model automatic small",
        );
    }
    add(Page::Appearance, "settings-navigation-mode", key!("navigation.setting.mode.title"), Some(key!("rune.settings.appearance.section.window")), Some(key!("navigation.setting.mode.description")), "tabs sessions navigation sidebar layout top side vertical horizontal window");
    if cfg!(windows) {
        add(Page::Terminal, "terminal-marks", key!("rune.settings.terminal.shellIntegration.title"), None, Some(key!("rune.settings.terminal.shellIntegration.description")), "terminal shell integration prompt marks osc 133 powershell pwsh cmd git bash wsl");
    }
    add(Page::Terminal, "terminal-placement", key!("rune.settings.general.row.terminalPlacement.title"), None, Some(key!("rune.settings.general.row.terminalPlacement.description")), "terminal dock side bottom");
    if pages::experimental::mcp_apps_visible(s) {
        add(
            Page::Experimental,
            "settings-mcp-apps",
            key!("rune.settings.experimental.row.mcpApps.title"),
            None,
            Some(key!("rune.settings.experimental.row.mcpApps.description")),
            "mcp apps interactive views ui tools widgets",
        );
    }
    add(Page::Experimental, "record-glitches", key!("rune.settings.developer.rewind.title"), Some(key!("rune.settings.developer.title")), None, "glitch record frames developer");
    if selected.availability.can_index() && pages::extensions::remote_gui_plugins_visible(s) {
        add(
            Page::Extensions,
            pages::extensions::REMOTE_GUI_TARGET,
            key!("rune.settings.extensions.remoteGuiPlugins.title"),
            Some(key!("settings.extensions.tab.plugins")),
            Some(key!("rune.settings.extensions.remoteGuiPlugins.description")),
            "allow load remote gui plugins web bundle server ui",
        );
        if let Some(e) = out.last_mut() { e.subtab = Some(ExtensionsTab::Plugins); }
    }
    if s.settings().model_roles() {
        out.push(entry("models:roles".into(), &Page::Roles, t!("settings.roles.title"), Page::Models.label(), None, "subagents agents general explore title model", "", false));
    }
    out.push(entry("projects:worktrees".into(), &Page::Worktrees, t!("settings.tab.workspaces"), Page::Projects.label(), None, "workspaces disk usage cleanup delete", "", false));
    for (tab, id, title, keywords) in [
        (ExtensionsTab::Mcps, "mcps", t!("settings.extensions.tab.mcps"), "model context protocol tools"),
        (ExtensionsTab::Plugins, "plugins", t!("settings.extensions.tab.plugins"), "extension gui built-in"),
        (ExtensionsTab::Skills, "skills", t!("settings.extensions.tab.skills"), ""),
    ] {
        let mut e = entry(format!("extensions:{id}"), &Page::Extensions, title, Page::Extensions.label(), None, keywords, "", false);
        e.subtab = Some(tab);
        out.push(e);
    }
    append_shortcut_entries(s, &mut out);
    plugin_entries(s, inputs.plugin_search, inputs.resolved_pages, &mut out);
    for e in out.iter_mut().filter(|e| e.page.per_server() || e.target.as_deref() == Some("settings-shell")) {
        if multiple {
            e.owner = selected.name.clone();
            e.server = Some(selected.key.clone());
        }
    }
    for server in servers {
        let mut e = entry(
            format!("server:{}", server.key),
            &Page::Link,
            &server.name,
            t!("settings.server.section.connection"),
            None,
            "server servers",
            "",
            false,
        );
        e.owner = t!("settings.tab.servers").into();
        e.entity = true;
        e.server = multiple.then(|| server.key.clone());
        out.push(e);
    }
    // The projects of the server the pages show, once the window has read them.
    if selected.availability.can_index() && *inputs.active_server_key == selected.key {
        for project in s.projects() {
            let name = pages::projects::name(project);
            let target = format!("project-{}", project.directory);
            let mut e = entry(
                format!("project:{}:{}", selected.key, project.directory),
                &Page::Projects,
                &name,
                t!("settings.tab.projects"),
                Some(&target),
                "",
                "",
                false,
            );
            e.owner = selected.name.clone();
            e.entity = true;
            e.project = Some(project.directory.clone());
            e.server = multiple.then(|| selected.key.clone());
            out.push(e);
        }
    }
    if !link_enabled {
        let server_icon = pages::devices::page_icon(false);
        for e in &mut out {
            if e.page == Page::Link {
                e.icon = server_icon;
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn entry(id: String, page: &Page, title: &str, where_: &str, target: Option<&str>, keywords: &str, description: &str, top: bool) -> Entry {
    Entry {
        id,
        title: title.to_owned(),
        description: description.to_owned(),
        keywords: keywords.to_owned(),
        owner: String::new(),
        where_: where_.to_owned(),
        page: page.clone(),
        target: target.map(str::to_owned),
        subtab: None,
        top,
        entity: false,
        project: None,
        icon: page.icon(),
        server: None,
    }
}

/// Appends the terminal leader key and every listed shortcut from `cached_shortcut_entries(s)`
/// with live chord labels and searchable keywords (command id, formatted labels, or unassigned).
fn append_shortcut_entries(s: &dyn SettingsHost, out: &mut Vec<Entry>) {
    let shortcuts_label = Page::Shortcuts.label();
    let unassigned = t!("settings.shortcuts.unassigned");
    let leader_label = s.settings().terminal_leader_key().map(keymap::label).unwrap_or_default();
    let mut leader_keywords = String::from("leader terminal prefix shortcuts keybind chord tmux ");
    leader_keywords.push_str(if leader_label.is_empty() { unassigned } else { &leader_label });
    let terminal_label = Page::Terminal.label();
    let leader_where = if leader_label.is_empty() {
        Cow::Borrowed(terminal_label)
    } else {
        Cow::Owned(format!("{terminal_label} · {leader_label}"))
    };
    out.push(entry(
        format!("{}:terminal-leader-key", Page::Terminal.id()),
        &Page::Terminal,
        t!("rune.settings.shortcuts.leader.title"),
        &leader_where,
        Some("terminal-leader-key"),
        &leader_keywords,
        t!("rune.settings.shortcuts.leader.description"),
        false,
    ));
    let cached = pages::shortcuts::cached_shortcut_entries(s);
    let mut keywords = String::with_capacity(64);
    for e in cached.entries.iter() {
        keywords.clear();
        keywords.push_str("shortcut keybind ");
        keywords.push_str(&e.id);
        let mut first_label = "";
        for raw in e.labels.iter() {
            let chord_label: &str = raw.as_ref();
            if chord_label.is_empty() {
                continue;
            }
            if first_label.is_empty() {
                first_label = chord_label;
            }
            keywords.push(' ');
            keywords.push_str(chord_label);
        }
        if first_label.is_empty() {
            keywords.push(' ');
            keywords.push_str(unassigned);
        }
        let target = format!("shortcut-{}", e.id);
        let where_ = if first_label.is_empty() {
            Cow::Borrowed(shortcuts_label)
        } else {
            Cow::Owned(format!("{shortcuts_label} · {first_label}"))
        };
        out.push(entry(
            format!("shortcut:{}", e.id),
            &Page::Shortcuts,
            &e.title,
            &where_,
            Some(&target),
            &keywords,
            "",
            false,
        ));
    }
}

/// What plugins declare: their manifests' `[[settings_search]]` rows (known before they load),
/// their settings rows (Extensions › Plugins) and their pages' entries.
fn plugin_entries(s: &dyn SettingsHost, items: &[PluginSearchItem], resolved: &[cache::ResolvedPage<'_>], out: &mut Vec<Entry>) {
    for e in items {
        let (page, where_) = match e.page.as_str() {
            "general" => (Page::General, format!("{} / {}", Page::General.label(), e.owner)),
            "plugins" => (Page::Extensions, Page::Extensions.label().to_owned()),
            "servers" => (Page::Link, crate::shell::label(s, &Page::Link)),
            id => {
                let (key, title) = resolved
                    .iter()
                    .find(|(page, _)| *page == id)
                    .map(|(_, (key, title))| (key.clone(), title.clone()))
                    .unwrap_or_else(|| s.resolve_plugin_page(id));
                (Page::Plugin(key), title.unwrap_or_else(|| e.owner.clone()))
            }
        };
        let top = matches!(page, Page::Plugin(_)) && e.id == e.page;
        out.push(entry(format!("plugin:{}:{}", e.owner, e.id), &page, &e.title, &where_, (!top).then_some(e.id.as_str()), &e.keywords, &e.description, top));
    }
}

/// Handwritten rows whose controls are custom widgets rather than [`crate::PreferenceRow`]s
/// (radio cards, scale sliders, font inputs, theme picker, server-scoped controls).
type Row = (Page, &'static str, opencode_i18n::Key, Option<opencode_i18n::Key>, Option<opencode_i18n::Key>, &'static str);

const CUSTOM_ROWS: &[Row] = &[
    (Page::Chat, "settings-timeline-detail", key!("settings.timeline.detail"), Some(key!("settings.timeline.title")), None, "thinking reasoning tools timeline detail summary detailed"),
    (Page::Appearance, "settings-theme", key!("settings.general.row.theme.title"), None, None, ""),
    (Page::Appearance, "settings-ui-font", key!("settings.general.row.uiFont.title"), None, None, "interface typeface"),
    (Page::Appearance, "settings-code-font", key!("settings.general.row.font.title"), None, None, "code typeface"),
    (Page::Terminal, "settings-terminal-font", key!("settings.general.row.terminalFont.title"), None, None, "terminal typeface"),
    (Page::Appearance, "settings-zoom", key!("settings.appearance.row.zoom.title"), None, None, "scale size text font larger bigger accessibility"),
    (Page::Appearance, "settings-text-renderer", key!("rune.textRendering.title"), None, Some(key!("rune.textRendering.description")), "font antialiasing smoothing windfoil directwrite cleartype retina"),
    #[cfg(not(target_arch = "wasm32"))]
    (Page::Appearance, "settings-renderer", key!("rune.renderer.title"), None, Some(key!("rune.renderer.description")), "graphics gpu cpu software hardware acceleration memory remote desktop rdp vm restart"),
    #[cfg(target_arch = "wasm32")]
    (Page::Appearance, "settings-renderer", key!("rune.renderer.title"), None, Some(key!("rune.renderer.description.web")), "graphics gpu cpu software hardware acceleration memory webgpu canvas reload"),
    (Page::Terminal, "settings-shell", key!("settings.general.row.shell.title"), None, Some(key!("settings.general.row.shell.description")), "bash zsh powershell"),
];

/// `rankSettings`: entries any of whose words the query names, the pages first, then the
/// best match (the whole title, every word in it, in its keywords, anywhere), then by title.
pub fn rank(query: &str, items: Vec<Entry>) -> Vec<Entry> {
    let value = normalize(query);
    if value.is_empty() {
        return Vec::new();
    }
    let mut title = String::new();
    let mut primary = String::new();
    let mut description = String::new();
    let mut context = String::new();
    let mut scored: Vec<(Entry, u8)> = items
        .into_iter()
        .filter_map(|item| {
            title.clear();
            normalize_into(&mut title, &item.title);
            primary.clear();
            primary.push_str(&title);
            normalize_into(&mut primary, &item.keywords);
            description.clear();
            normalize_into(&mut description, &item.description);
            let is_fuzzy = fuzzy(&value, &title);
            let named = value.split(' ').any(|t| primary.contains(t) || description.contains(t));
            if !named && !is_fuzzy {
                return None;
            }
            let all_in = |hay: &str| value.split(' ').all(|t| hay.contains(t));
            let score = if title == value {
                5
            } else if all_in(&title) {
                4
            } else if all_in(&primary) {
                3
            } else {
                context.clear();
                normalize_into(&mut context, &item.owner);
                if !item.entity {
                    normalize_into(&mut context, &item.where_);
                }
                if value.split(' ').all(|t| primary.contains(t) || description.contains(t) || context.contains(t)) {
                    2
                } else if is_fuzzy {
                    1
                } else {
                    0
                }
            };
            (score > 0).then_some((item, score))
        })
        .collect();
    scored.sort_by(|(a, sa), (b, sb)| b.top.cmp(&a.top).then(sb.cmp(sa)).then_with(|| rune::text::compare_names(&a.title, &b.title)));
    scored.into_iter().map(|(e, _)| e).collect()
}

/// A close fuzzy match on the title: its letters in order, mostly in runs (fuzzysort's 0.6).
fn fuzzy(query: &str, title: &str) -> bool {
    let len = query.chars().filter(|c| !c.is_whitespace()).count() as i64;
    opencode_search::model_search::score(query, &[title]).is_some_and(|s| s >= 18 * len)
}

fn normalize_into(out: &mut String, value: &str) {
    for word in value.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        if word.is_ascii() {
            let start = out.len();
            out.push_str(word);
            out[start..].make_ascii_lowercase();
        } else {
            out.push_str(&opencode_search::SearchFold::default().fold(word));
        }
    }
}

fn normalize(value: &str) -> String {
    let mut out = String::new();
    normalize_into(&mut out, value);
    out
}

/// A result's group (`category`): Pages, Settings, Projects or Servers.
fn category(e: &Entry) -> &'static str {
    if e.top {
        "Pages"
    } else if !e.entity {
        "Settings"
    } else if e.project.is_some() {
        "Projects"
    } else {
        "Servers"
    }
}

/// A group's header (`settings.search.group.*`).
fn category_label(group: &str) -> &'static str {
    match group {
        "Pages" => t!("settings.search.group.pages"),
        "Settings" => t!("settings.search.group.settings"),
        "Projects" => t!("settings.search.group.projects"),
        _ => t!("settings.search.group.servers"),
    }
}

/// The results as shown: the first 60, each group's together in the order they first rank.
fn shown(s: &dyn SettingsHost) -> (Rc<[Entry]>, bool) {
    cache::shown_cached(s)
}

fn shown_with(s: &dyn SettingsHost, snap: &Snapshot<'_>) -> (Rc<[Entry]>, bool) {
    cache::shown_cached_with(s, snap)
}

/// Opens result `e`: its page, its row scrolled to the middle and lit.
pub fn open(s: &mut dyn SettingsHost, e: &Entry, tx: &mut Tx) {
    let find = &mut s.settings_pages_mut().find;
    find.selected = Some(e.id.clone());
    find.highlighted = Some(e.id.clone());
    if crate::compact() {
        find.collapsed_narrow = true;
        find.query.focused = false;
    }
    reveal_entry(s, e, tx);
}

/// Opens `e` from the command palette: Settings on its page with its row lit, without a search.
pub fn reveal(s: &mut dyn SettingsHost, e: &Entry, tx: &mut Tx) {
    if !s.settings_open() {
        crate::open_settings_tx(s, e.page.clone(), tx);
    }
    clear(s);
    reveal_entry(s, e, tx);
    let key = e.target.as_ref().map_or_else(|| "settings".to_owned(), |t| format!("setting-{t}"));
    tx.focus_when_shown(key, tx.focus_visible());
}

fn reveal_entry(s: &mut dyn SettingsHost, e: &Entry, tx: &mut Tx) {
    tx.instant();
    let moved = e.server.as_ref().is_some_and(|server| *server != s.settings_pages().server.key);
    if let Some(server) = &e.server {
        s.settings_pages_mut().server.key = server.clone();
    }
    if s.settings_pages().page != e.page || moved {
        pages::show_page(s, e.page.clone());
    } else if s.settings_open() {
        s.wake_settings_plugins();
    }
    if let Some(tab) = e.subtab {
        s.settings_pages_mut().tab = tab;
    }
    s.settings_pages_mut().find.revealed_target = e.target.clone();
    match &e.target {
        Some(target) => {
            let now = s.clock();
            let effect = s.settings_pages_mut().find.reveal.step(RevealEvent::Start { target: target.clone(), now });
            tx.scroll_center(format!("setting-{target}"));
            if let RevealEffect::Changed { wake_after: Some(d) } = effect {
                tx.wake_after(d);
            }
        }
        None => tx.scroll_to_instant("settings", 0.0, 0.0),
    }
}

/// The command palette's Settings results for `query` (VP-09): the same index and ranking as
/// the rail, at most `max`.
pub fn palette(s: &dyn SettingsHost, query: &str, max: usize) -> Vec<Entry> {
    cache::rank_cached(s, query, max, |_| true)
}

/// Command-palette Settings results (excluding server/project entities and shortcut rows),
/// filtered before fuzzy scoring and sorting.
pub fn palette_settings(s: &dyn SettingsHost, query: &str) -> Vec<Entry> {
    cache::rank_cached(s, query, usize::MAX, |e| !e.entity && !e.id.starts_with("shortcut:"))
}

/// The field's and results' keys: ↑↓ light a result, Enter opens it, Escape clears the query;
/// ⌘F focuses the field from anywhere in Settings.
pub fn key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if Bind::SettingsSearch.matches_tx(ev, tx) {
        tx.instant();
        crate::pages::shortcuts::cancel_on_input_focus(s, tx);
        let pages = s.settings_pages_mut();
        pages.search.focused = false;
        pages.shortcuts.filter.focused = false;
        pages.projects.filter.focused = false;
        pages.find.collapsed_narrow = false;
        let q = &mut pages.find.query;
        q.focused = true;
        let end = q.text.len();
        q.set_selection(0, end);
        return true;
    }
    let focused = s.settings_pages().find.query.focused;
    if focused && s.settings_pages().find.query.is_composing() {
        return false;
    }
    if ev.key == Key::Escape && active(s) {
        tx.instant();
        clear(s);
        s.settings_pages_mut().find.query.focused = focused;
        return true;
    }
    if !focused || !active(s) {
        return false;
    }
    let step = opencode_ui::popover::nav_step_tx(ev, false, tx);
    if s.settings_pages().find.collapsed_narrow && step.is_some() {
        tx.instant();
        s.settings_pages_mut().find.collapsed_narrow = false;
        return true;
    }
    let (list, _) = shown(s);
    let at = active_index(&list, s.settings_pages().find.highlighted.as_deref());
    let next = if list.is_empty() {
        None
    } else if let Some(step) = step {
        Some(opencode_ui::popover::cycle(list.len(), Some(at), step))
    } else if ev.mods != Default::default() {
        None
    } else {
        match ev.key {
            Key::Home => Some(0),
            Key::End => Some(list.len() - 1),
            _ => None,
        }
    };
    if let Some(next) = next {
        tx.instant();
        s.settings_pages_mut().find.highlighted = Some(list[next].id.clone());
        if next == 0 {
            tx.scroll_to_instant("settings-results-scroll", 0.0, 0.0);
        } else {
            tx.scroll_into_view(format!("settings-result-{next}"));
        }
        return true;
    }
    if ev.key == Key::Enter
        && let Some(e) = list.get(at).cloned()
    {
        open(s, &e, tx);
        return true;
    }
    false
}

fn active_index(list: &[Entry], highlighted: Option<&str>) -> usize {
    highlighted.and_then(|id| list.iter().position(|e| e.id == id)).unwrap_or(0)
}

