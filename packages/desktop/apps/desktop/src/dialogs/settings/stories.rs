//! The storybook's Settings > Page story: the whole screen with its Back to app button. B presses
//! the button (it closes the page in the real app), R replays. And a scene per page
//! (`--scene settings-<page>`), plus settings search and a shortcut being recorded.

use rune::{El, Tx, col};

use super::pages::Page;
use crate::App;
use crate::settings::new_navigation::{NavMode, SidebarSort};
use crate::palette::Pal;
use crate::stories::{Trigger, replay};

pub const KEYS: &[Trigger] = &[
    replay(|_, _| {}),
    Trigger { key: 'b', label: "Press Back to app", run: |s, tx| { tx.instant(); s.close_settings() } },
];

fn view(s: &App, p: &Pal) -> El {
    col().key("settings-story").w(1056.0).h(640.0).fill(p.bg_base).child(crate::settings::page(s, p, (1056.0, 640.0)))
}

/// Settings › Layout over the whole window, at rest in top tabs: S, T and L switch to the Sidebar
/// sorted by Manual (side tabs), top tabs and the Sidebar sorted by Recent, and each tab flies between the titlebar and the sidebar under the page.
pub const LAYOUT_KEYS: &[Trigger] = &[
    replay(|s, _| {
        crate::open_scene(s);
        s.finish_stream();
        s.settings.new_navigation.mode = NavMode::Tabs;
        *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
        s.open_settings();
    }),
    Trigger { key: 's', label: "Side tabs", run: |s, tx| pick_layout(s, NavMode::Sessions, SidebarSort::Manual, tx) },
    Trigger { key: 't', label: "Top tabs", run: |s, tx| pick_layout(s, NavMode::Tabs, SidebarSort::Recent, tx) },
    Trigger { key: 'l', label: "Sidebar", run: |s, tx| pick_layout(s, NavMode::Sessions, SidebarSort::Recent, tx) },
];

fn pick_layout(s: &mut App, mode: NavMode, sort: SidebarSort, tx: &mut Tx) {
    s.change_settings(|x| {
        x.new_navigation.mode = mode;
        x.new_navigation.sidebar_sort = sort;
    });
    s.sync_tab_layout(tx);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story { path: "Settings/Page", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: &[] },
    crate::stories::Story { path: "Settings/Layout switch", scene: |_| {}, knobs: &[], keys: LAYOUT_KEYS, variants: &[] },
]);

fn providers_with_accounts(s: &mut App) {
    use crate::connect::catalog::ProviderInfo;
    use opencode_kit::integration::{Connection, Integration};
    let account = |id: &str, label: &str| Connection { credential: true, id: id.into(), label: label.into(), method: "oauth".into(), status: None, identity: None };
    let integration = |id: &str, name: &str, connections| Integration { id: id.into(), name: name.into(), connections, ..Default::default() };
    let provider = |id: &str, name: &str, via: Option<&str>| ProviderInfo { id: id.into(), name: name.into(), integration: via.map(str::to_owned) };
    s.seed_catalogs(
        vec![
            integration("opencode", "OpenCode", vec![account("cred-console", "Anomaly")]),
            integration("anthropic", "Anthropic", vec![account("cred-claude-work", "Work"), account("cred-claude-home", "Personal")]),
        ],
        vec![
            provider("opencode", "OpenCode Zen", None),
            provider("opencode-go", "OpenCode Go", Some("opencode")),
            provider("console-anomaly", "Anomaly", Some("opencode")),
            provider("anthropic", "Anthropic", None),
        ],
    );
}

/// Models for the Orchestrator scenes: OpenCode Go's and Zen's with a paid DeepSeek V4.1 Flash
/// (`go`), or another provider's only.
fn orchestrator_models(go: bool) -> serde_json::Value {
    use serde_json::json;
    let model = |provider: &str, group: &str, id: &str, name: &str| json!({ "id": id, "provider": provider, "group": group, "name": name, "limit": { "context": 200000 }, "cost": { "input": 0.4, "output": 1.6 } });
    let mut models = vec![model("anthropic", "Anthropic", "claude-opus-5-5", "Claude Opus 5.5"), model("anthropic", "Anthropic", "claude-sonnet-5", "Claude Sonnet 5")];
    if go {
        models.extend([
            model("opencode-go", "OpenCode Go", "kimi-k3.1-pro", "Kimi K3.1 Pro"),
            model("opencode-go", "OpenCode Go", "deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
            model("opencode-go", "OpenCode Go", "glm-5.3-flash", "GLM-5.3 Flash"),
            model("opencode", "OpenCode Zen", "deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
        ]);
    }
    json!(models)
}

/// The active server's Orchestrator through the paths a live server's answers take: the
/// composer's agent list (`orchestrator` listed when `listed`, on Kimi K3.1 Pro with DeepSeek V4.1
/// Flash as Core picks them for a Go user, else on Claude with no worker), then Settings' read of
/// `/api/config` (`explicit` as its `experimental.orchestrator`) and `/api/agent`.
fn orchestrator(s: &mut App, explicit: Option<bool>, listed: bool, go: bool) {
    use super::SettingsHost as _;
    use super::pages::orchestrator::{Reply, apply, wire};
    use serde_json::json;
    let mut agents = vec![json!({ "id": "build", "mode": "primary" }), json!({ "id": "plan", "mode": "primary" })];
    if listed {
        let (model, experimental) = if go {
            (json!({ "providerID": "opencode-go", "id": "kimi-k3.1-pro" }), json!({ "subagent_model": { "providerID": "opencode-go", "id": "deepseek-v4.1-flash" } }))
        } else {
            (json!({ "providerID": "anthropic", "id": "claude-opus-5-5" }), json!({}))
        };
        agents.push(json!({ "id": "orchestrator", "name": "Orchestrator", "mode": "primary", "model": model, "experimental": experimental }));
    }
    let providers = json!([{ "id": "opencode", "name": "OpenCode Zen", "integrationID": "opencode" }, { "id": "opencode-go", "name": "OpenCode Go", "integrationID": "opencode" }, { "id": "anthropic", "name": "Anthropic" }]);
    s.composer_ext.pickers.load(&json!({ "models": orchestrator_models(go), "providers": providers, "agents": [] }));
    s.composer_ext.pickers.load_agents(&json!(agents));
    super::orchestrator::agents_changed(s);
    let info = explicit.map_or_else(|| json!({}), |on| json!({ "experimental": { "orchestrator": on } }));
    let config = json!([{ "type": "document", "path": "~/.config/opencode/opencode.jsonc", "info": info }, { "type": "directory", "path": "~/.config/opencode" }]);
    let key = s.active_server_key();
    let reply = Reply::Loaded {
        key,
        config: wire::parse_config_bytes(config.to_string().as_bytes()).ok().flatten(),
        agent: wire::parse_agent_bytes(json!({ "location": {}, "data": agents }).to_string().as_bytes()).ok(),
    };
    apply(s, reply, &mut Tx::default());
    crate::session::meta::flags::set_fixture(s, None, "orchestrator", explicit != Some(false));
}

/// [`on`] with the active server's Orchestrator as [`orchestrator`] gives it.
fn on_orchestrator(s: &mut App, page: Page, explicit: Option<bool>, listed: bool, go: bool) {
    crate::open_scene(s);
    s.finish_stream();
    orchestrator(s, explicit, listed, go);
    s.open_settings_at(page);
}

/// The open session behind Settings, on `page`.
fn on(s: &mut App, page: Page) {
    crate::open_scene(s);
    s.finish_stream();
    s.open_settings_at(page);
}

// Settings with the sidebar hidden, and each page.
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("settings-sidebar-closed", |s| {
        crate::open_scene(s);
        s.finish_stream();
        crate::scenes::side_tabs(s);
        *s.sidebar_open = false;
        s.open_settings();
    }),
    ("settings-providers", |s| on(s, Page::Providers)),
    // Providers with the Console signed in (Zen, Go and a workspace share its account) and
    // Anthropic on two accounts: each row has its own account menu.
    ("settings-providers-accounts", |s| {
        on(s, Page::Providers);
        providers_with_accounts(s);
    }),
    ("settings-models", |s| on(s, Page::Models)),
    ("settings-roles", |s| {
        s.settings.model_roles = Some(true);
        on(s, Page::Roles);
    }),
    ("settings-secrets", |s| {
        crate::session::meta::flags::set_fixture(s, None, "env_secrets", true);
        on(s, Page::Secrets);
    }),
    ("settings-extensions", |s| on(s, Page::Extensions)),
    // Extensions > Plugins matching official `app-dialog-settings--plugins` story (#64511).
    ("settings-extensions-plugins", |s| {
        use opencode_kit::model::{PluginFeatures, PluginInfo, PluginSource, PluginState};
        on(s, Page::Extensions);
        let sp = s.kernel.slots.get_mut(&super::SETTINGS_PAGES);
        sp.tab = super::pages::ExtensionsTab::Plugins;
        let pkg = |id: &str, target: &str, outdated: bool| PluginInfo {
            id: Some(id.into()),
            source: PluginSource::Package { target: target.into(), version: None, outdated, updating: false },
            features: PluginFeatures { server: true, ..Default::default() },
            state: PluginState::Active,
        };
        sp.extensions.plugins = Some(Ok(vec![
            pkg("wakatime", "opencode-wakatime@latest", true),
            pkg("notifier", "opencode-notifier@latest", true),
            pkg("review", "opencode-review@latest", false),
        ]));
    }),
    ("settings-projects", |s| on(s, Page::Projects)),
    ("settings-worktrees", |s| on(s, Page::Worktrees)),
    ("settings-preferences", |s| on(s, Page::General)),
    // Preferences with new sessions in a new worktree of the current project.
    ("settings-new-session-worktree", |s| {
        on(s, Page::General);
        s.settings.worktree = crate::settings::Worktree::New;
    }),
    // Preferences with new sessions in the server's default directory, as it reported it.
    ("settings-new-session-directory", |s| {
        on(s, Page::General);
        s.settings.start_in = crate::settings::StartIn::Directory;
        crate::start_location::seed_for_story(s, "/home/me".into());
    }),
    ("settings-appearance", |s| on(s, Page::Appearance)),
    // Appearance with Renderer changed to CPU (shows the inline "Restart to apply" button).
    ("settings-appearance-renderer-cpu", |s| {
        on(s, Page::Appearance);
        s.settings.renderer = crate::settings::Renderer::Cpu;
    }),
    // Appearance with Renderer changed to GPU (shows the inline "Restart to apply" button).
    ("settings-appearance-renderer-gpu", |s| {
        on(s, Page::Appearance);
        s.settings.renderer = crate::settings::Renderer::Gpu;
    }),
    ("settings-notifications", |s| on(s, Page::Notifications)),
    ("settings-shortcuts", |s| on(s, Page::Shortcuts)),
    ("settings-pairing", |s| on(s, Page::Plugin("pairing.pairing".into()))),
    ("settings-server", |s| on(s, Page::Servers)),
    ("settings-experimental", |s| on(s, Page::Experimental)),
    // Orchestrator as a Go user's server adds it by itself: Kimi K3.1 Pro with DeepSeek V4.1 Flash.
    ("settings-orchestrator-experimental", |s| {
        on_orchestrator(s, Page::Experimental, None, true, true);
    }),
    ("settings-orchestrator", |s| {
        on_orchestrator(s, Page::Orchestrator, None, true, true);
    }),
    // Its worker menu, open.
    ("settings-orchestrator-worker", |s| {
        on_orchestrator(s, Page::Orchestrator, None, true, true);
        super::pages::orchestrator::open_menu(s, &mut Tx::default());
    }),
    // The toast a Go user sees once Orchestrator is there.
    ("orchestrator-ready", |s| {
        crate::open_scene(s);
        s.finish_stream();
        orchestrator(s, None, true, true);
        let key = super::SettingsHost::active_server_key(s);
        super::orchestrator::ready_toast(s, &key, "opencode-go/kimi-k3.1-pro", "opencode-go/deepseek-v4.1-flash");
    }),
    // Turned on without OpenCode Go: no worker to suggest, so the toast offers to choose one.
    ("orchestrator-on", |s| {
        on_orchestrator(s, Page::Experimental, Some(true), true, false);
        let key = super::SettingsHost::active_server_key(s);
        super::orchestrator::on_toast(s, &key);
    }),
    // Turned off: the row stays so it can be turned back on, and the rail has no Orchestrator.
    ("orchestrator-off", |s| {
        on_orchestrator(s, Page::Experimental, Some(false), false, true);
    }),
    // The composer's agent menu, as the server lists its agents.
    ("orchestrator-agents", |s| {
        use crate::pickers::PickerHost as _;
        crate::open_scene(s);
        s.finish_stream();
        orchestrator(s, None, true, true);
        s.settings.show_agent = true;
        s.open_picker(crate::pickers::Kind::Agent);
    }),
    ("settings-about", |s| on(s, Page::About)),
    // Settings search for "notif": its results in the rail, Preferences beside them.
    ("settings-search", |s| {
        on(s, Page::General);
        let sp = s.kernel.slots.get_mut(&super::SETTINGS_PAGES);
        sp.find.query = rune::TextEdit::new("notif");
        sp.find.query.focused = true;
    }),
    // A result opened: Appearance with its Theme row lit, the results still in the rail.
    ("settings-search-opened", |s| {
        on(s, Page::General);
        s.kernel.slots.get_mut(&super::SETTINGS_PAGES).find.query = rune::TextEdit::new("theme");
        let hit = crate::settings::search::rank("theme", crate::settings::search::index(s)).into_iter().find(|e| e.target.as_deref() == Some("settings-theme"));
        if let Some(e) = hit {
            crate::settings::search::open(s, &e, &mut rune::Tx::default());
        }
    }),
    // Shortcuts recording Auto-accept permissions' chord.
    ("settings-shortcut-recording", |s| {
        on(s, Page::Shortcuts);
        s.kernel.slots.get_mut(&super::SETTINGS_PAGES).shortcuts.capture = crate::settings::pages::shortcuts::Capture::Recording { id: "permissions.autoaccept".into(), prefix: Vec::new() };
    }),
    // Providers disconnect confirmation dialog.
    ("provider-disconnect", |s| {
        s.open_settings_at(Page::Providers);
        super::pages::providers::step_accounts(
            s,
            super::pages::providers::Event::Ask(super::pages::providers::Removal::Provider {
                id: "anthropic".into(),
                name: "Anthropic".into(),
                description: opencode_i18n::t!("settings.providers.disconnect.description").into(),
            }),
            &mut rune::Tx::default(),
        );
    }),
]);
