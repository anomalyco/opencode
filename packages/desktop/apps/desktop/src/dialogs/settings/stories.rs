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

fn seed_link_page(s: &mut App, pair_tab: Option<crate::settings::pages::devices::machine::PairTab>, show_remove: bool) {
    use crate::settings::pages::devices::{
        machine::{LoadPhase, PairCodeData, PairPhase, RemovePhase},
        qr::{build_qr_icon, qr_payload},
        wire::{DeviceConnection, DeviceInfo, DeviceKind, DeviceStatus},
    };
    on(s, Page::Link);
    let active = crate::servers::runtime::active(s).clone();
    s.kernel.slots.get_mut(&crate::session::meta::flags::FLAGS).set_fixture(&active, None, "devices", true);
    let now_ms = *s.now_ms;
    let sp = s.kernel.slots.get_mut(&super::SETTINGS_PAGES);
    let server = sp.server.key.clone();
    let hailmary = DeviceInfo {
        id: "hailmary".into(),
        name: Some("hailmary".into()),
        role: "worker".into(),
        kind: DeviceKind::Worker,
        capabilities: vec!["worker".into()],
        platform: Some("darwin/arm64".into()),
        paired_at: None,
        last_seen: None,
        current: false,
        running_processes: Some(2),
        status: DeviceStatus::Online {
            version: Some("0.0.0-dev-1650".into()),
            os: Some("darwin".into()),
            arch: Some("arm64".into()),
            connection: Some(DeviceConnection::BloodP2p { path: Some("direct".into()), rtt: Some(12) }),
        },
    };
    let devices = vec![
        DeviceInfo {
            id: "apollo".into(),
            name: Some("apollo".into()),
            role: "desktop".into(),
            kind: DeviceKind::Client,
            capabilities: vec!["client".into(), "worker".into()],
            platform: Some("linux/x64".into()),
            paired_at: None,
            last_seen: None,
            current: false,
            running_processes: None,
            status: DeviceStatus::Online {
                version: Some("0.0.0-dev-1650".into()),
                os: Some("linux".into()),
                arch: Some("x64".into()),
                connection: Some(DeviceConnection::BloodP2p { path: Some("direct".into()), rtt: Some(6) }),
            },
        },
        hailmary.clone(),
        DeviceInfo {
            id: "serenity".into(),
            name: Some("serenity".into()),
            role: "desktop".into(),
            kind: DeviceKind::Client,
            capabilities: vec!["client".into(), "worker".into()],
            platform: Some("darwin/arm64".into()),
            paired_at: None,
            last_seen: Some(now_ms.saturating_sub(3 * 60 * 60 * 1000)),
            current: false,
            running_processes: None,
            status: DeviceStatus::Offline,
        },
        DeviceInfo {
            id: "dev_9k2mPq1x".into(),
            name: Some("iPhone 16".into()),
            role: "client".into(),
            kind: DeviceKind::Client,
            capabilities: vec!["client".into()],
            platform: Some("iOS 19".into()),
            paired_at: None,
            last_seen: None,
            current: false,
            running_processes: None,
            status: DeviceStatus::Online {
                version: None,
                os: None,
                arch: None,
                connection: Some(DeviceConnection::Http),
            },
        },
        DeviceInfo {
            id: "old_dzVNGC74aRXVhjTy".into(),
            name: None,
            role: "client".into(),
            kind: DeviceKind::Legacy,
            capabilities: vec!["client".into()],
            platform: Some("ureq/3.5.0".into()),
            paired_at: None,
            last_seen: None,
            current: true,
            running_processes: None,
            status: DeviceStatus::Online {
                version: None,
                os: None,
                arch: None,
                connection: Some(DeviceConnection::Http),
            },
        },
    ];
    sp.devices.load = LoadPhase::Ready { server, devices };
    sp.devices.pair = match pair_tab {
        Some(tab) => {
            let code = "k9Xm2pQ7vR4nL8wT3yB6cA".to_owned();
            let urls = vec!["https://romulus.example.com".to_owned()];
            let payload = qr_payload(&code, &urls, Some("romulus"));
            PairPhase::PairCode(Box::new(PairCodeData {
                id: Some("pair_demo123".into()),
                code,
                urls,
                hostname: Some("romulus".into()),
                version: Some("0.0.0-dev-1650".into()),
                expires_in: 300,
                qr: build_qr_icon(&payload),
                tab,
                copied: None,
                poll: crate::settings::pages::devices::machine::PollState::Unarmed,
            }))
        }
        None => PairPhase::Idle,
    };
    sp.devices.remove = if show_remove {
        RemovePhase::Confirming { device: Box::new(hailmary) }
    } else {
        RemovePhase::Idle
    };
    if pair_tab.is_some() {
        opencode_kernel::AppOverlays::on_overlay_opened(s, crate::settings::DEVICE_PAIR_OVERLAY_ID, None);
    }
}

fn seed_link_servers(multi: bool) {
    use opencode_kit::servers::{HttpBase, ServerKey};
    use opencode_servers::ServerConn;
    use opencode_servers::health::{Endpoint, ProbeResult, Slot};
    let make_server = |url: &str, name: &str| crate::servers::Server {
        url: url.to_owned(),
        username: None,
        password: None,
        name: Some(name.to_owned()),
        label: None,
        auth_token: None,
        worker_enabled: None,
        relays: None,
        p2p_device_id: None,
        worker_server_pub: None,
    };
    let slot = |url: &str, result: ProbeResult| Slot::Settled {
        endpoint: Endpoint { http: HttpBase::new(url), auth: String::new(), managed: false },
        result,
        attempt: rune::machine::Attempt(1),
    };
    let own_url = "http://127.0.0.1:4096";
    let romulus_url = "https://romulus.example.com";
    let staging_url = "https://staging.example.com";
    let key_of = |url: &str| ServerConn::http_server(url).map_or_else(|| ServerKey::new(url), |c| c.key());
    let mut probes = vec![
            (ServerKey::sidecar(), slot(own_url, ProbeResult::Healthy { version: Some("0.0.0-dev-1650".into()), hostname: None })),
            (key_of(romulus_url), slot(romulus_url, ProbeResult::Healthy { version: Some("0.0.0-dev-1650".into()), hostname: Some("romulus".into()) })),
            (key_of(staging_url), slot(staging_url, ProbeResult::Unauthorized)),
    ];
    let servers = if multi { vec![make_server(romulus_url, "romulus"), make_server(staging_url, "staging")] } else { Vec::new() };
    probes.truncate(servers.len() + 1);
    crate::servers::seed_for_story(own_url, servers, probes);
}

fn seed_devices(s: &mut App, pair_tab: Option<crate::settings::pages::devices::machine::PairTab>, show_remove: bool) {
    seed_link_servers(false);
    seed_link_page(s, pair_tab, show_remove);
}

fn seed_devices_multi(s: &mut App) {
    seed_link_servers(true);
    seed_link_page(s, None, false);
}

fn seed_link_phase(s: &mut App, phase: &str) {
    use crate::settings::pages::devices::machine::{LoadPhase, PairPhase};
    if phase == "signed-out" {
        seed_link_servers(true);
        seed_link_page(s, None, false);
        if let Some(key) = opencode_servers::ServerConn::http_server("https://staging.example.com").map(|c| c.key()) {
            s.kernel.slots.get_mut(&super::SETTINGS_PAGES).server.key = key;
        }
        return;
    }
    seed_devices(s, None, false);
    let sp = s.kernel.slots.get_mut(&super::SETTINGS_PAGES);
    let server = sp.server.key.clone();
    let pair = match phase {
        "empty" => { sp.devices.load = LoadPhase::Ready { server, devices: Vec::new() }; return; }
        "disabled" => { sp.devices.load = LoadPhase::Disabled { server }; return; }
        "loading" => return sp.devices.load = LoadPhase::Idle,
        "failed" => { sp.devices.load = LoadPhase::Error { server, message: "Connection refused".into() }; return; }
        "paired" => PairPhase::Paired { device_name: Some("defiant".into()), capabilities: vec!["client".into(), "worker".into()], platform: None },
        "ended" => PairPhase::Ended { reason: "Code expired.".into() },
        _ => PairPhase::Error { message: "The server took too long to respond.".into() },
    };
    sp.devices.pair = pair;
    opencode_kernel::AppOverlays::on_overlay_opened(s, crate::settings::DEVICE_PAIR_OVERLAY_ID, None);
}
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

fn mcp_with_credential(s: &mut App) -> String {
    use opencode_kit::integration::{Connection, Integration, McpServer, McpStatus, Method, MethodKind};
    use opencode_kit::servers::ServerKey;
    on(s, Page::Extensions);
    let integration = Integration {
        id: "mcp_test".into(),
        name: "Test MCP".into(),
        methods: vec![Method { kind: MethodKind::Oauth, id: Some("mcp_test".into()), label: Some("Test MCP".into()), form: vec![] }],
        connections: vec![Connection { credential: true, id: "cred-mcp".into(), label: "Personal".into(), method: "oauth".into(), status: None, identity: None }],
        source: Some("mcp".into()),
        ..Default::default()
    };
    s.seed_catalogs(vec![integration], vec![]);
    let dir = opencode_feature_settings::SettingsHost::active_session_directory(s).unwrap_or_default();
    for key in [String::new(), dir.clone()] {
        opencode_feature_mcp::McpHost::mcp_mut(s).insert_list(
            &ServerKey::sidecar(),
            key,
            vec![McpServer { name: "test".into(), status: McpStatus::Connected, integration: Some("mcp_test".into()) }],
            &mut rune::Tx::default(),
        );
    }
    dir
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
    ("settings-link", |s| seed_devices(s, None, false)),
    ("settings-link-multi", seed_devices_multi),
    ("settings-link-mobile", |s| seed_devices(s, Some(crate::settings::pages::devices::machine::PairTab::Mobile), false)),
    ("settings-link-desktop", |s| seed_devices(s, Some(crate::settings::pages::devices::machine::PairTab::Desktop), false)),
    ("settings-link-headless", |s| seed_devices(s, Some(crate::settings::pages::devices::machine::PairTab::Headless), false)),
    ("settings-link-unlink", |s| seed_devices(s, None, true)),
    ("settings-link-empty", |s| seed_link_phase(s, "empty")),
    ("settings-link-disabled", |s| seed_link_phase(s, "disabled")),
    ("settings-link-failed", |s| seed_link_phase(s, "failed")),
    ("settings-link-signed-out", |s| seed_link_phase(s, "signed-out")),
    ("settings-link-paired", |s| seed_link_phase(s, "paired")),
    ("settings-link-ended", |s| seed_link_phase(s, "ended")),
    ("settings-link-error", |s| seed_link_phase(s, "error")),
    ("settings-server-add-pair", |s| {
        seed_devices(s, None, false);
        #[cfg(not(target_arch = "wasm32"))]
        crate::servers::dialog::open_pair(s, "m4Zt8qW2xN6jK3vP9rF5dQ", &mut rune::Tx::default());
    }),
    ("settings-experimental", |s| on(s, Page::Experimental)),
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
    // An OAuth MCP with a stored credential: the row's ⋯ menu offers Sign out.
    ("mcp-auth", |s| { mcp_with_credential(s); }),
    ("mcp-options", |s| {
        let dir = mcp_with_credential(s);
        opencode_feature_mcp::view::open_options(s, &opencode_kit::servers::ServerKey::sidecar(), &dir, "test", &mut rune::Tx::default());
    }),
    ("mcp-sign-out", |s| {
        let dir = mcp_with_credential(s);
        opencode_feature_mcp::prompt_sign_out(s, opencode_kit::servers::ServerKey::sidecar(), &dir, "test", &mut rune::Tx::default());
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
