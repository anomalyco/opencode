//! Storybook stages (`⌘⇧D`) for the Side Region (`Side panel/Side region`) and `Browser/Pane`.

use browser_pane::EngineStatus;
use rune::{El, Play};

use crate::App;
use crate::palette::Pal;
use crate::panels::tabs::{ClosedSideTab, panel_key, push_closed_tab};
use crate::panels::SessionPane;
use crate::stories::{Story, Trigger, replay, stage};

pub const REGION_VARIANTS: &[(&str, usize)] = &[
    ("Multiple tabs", 0),
    ("New tab and recently closed", 1),
    ("Split panes", 2),
];

pub const BROWSER_VARIANTS: &[(&str, usize)] = &[
    ("Active tab", 0),
    ("Multiple tabs", 1),
    ("Element picker", 2),
];

pub const INSTALL_VARIANTS: &[(&str, usize)] = &[
    ("Download prompt", 0),
    ("Downloading", 1),
    ("Download failed", 2),
    ("No GitHub login", 3),
    ("Verifying", 4),
    ("Paused on battery", 5),
];

pub const INSTALL_KEYS: &[Trigger] = &[
    replay(setup_install),
    Trigger::key('p', "Step download +19 MB", |s, play| {
        play.animated();
        let total = 128_352_035u64;
        let next = match s.workspace_panes.browser.host.status() {
            EngineStatus::Downloading { downloaded_bytes, .. } => (downloaded_bytes + 19_000_000).min(total),
            _ => 19_000_000,
        };
        s.workspace_panes.browser.host.set_mock_status(EngineStatus::Downloading {
            downloaded_bytes: next,
            total_bytes: Some(total),
        });
    }),
];

pub const REGION_KEYS: &[Trigger] = &[
    replay(setup_region),
    Trigger::key('b', "Toggle side panel", |s, play| {
        play.animated();
        s.toggle_side_region(&mut rune::Tx::default());
    }),
    Trigger::key('t', "Next tab", |s, _| {
        let _ = s.select_adjacent_side_tab(1, &mut rune::Tx::default());
    }),
    Trigger::key('n', "Open New tab", |s, _| {
        s.open_side_new_tab(SessionPane::Side);
    }),
    Trigger::key('w', "Toggle wide split", |s, play| {
        play.animated();
        // The side region takes what the chat panel leaves: widen the chat to narrow it.
        if let Some(sid) = s.active_session_id().map(str::to_owned) {
            let st = s.session_side_mut(&sid);
            st.session_width = if st.session_width.is_some() { None } else { Some(856.0) };
        }
    }),
];

pub const BROWSER_KEYS: &[Trigger] = &[
    replay(setup_browser),
    Trigger::key('t', "New browser tab", |s, _| {
        s.open_new_browser_tab("https://github.com/anomalyco/rune");
    }),
    Trigger::key('i', "Toggle element picker", |s, _| {
        if let Some(id) = s.active_browser_tab_id() {
            s.workspace_panes.browser.host.toggle_inspect(id);
        }
    }),
];

fn reset_side_stage(s: &mut App) {
    crate::stories::scenes::open_settled(s);
    *s.kernel.slots.get_mut(&crate::panels::SIDE) = Default::default();
    s.workspace_panes.browser = Default::default();
}

fn push_closed_settings_tab(s: &mut App, sid: &str) {
    let now = *s.now_ms;
    push_closed_tab(
        &mut s.session_side_mut(sid).closed,
        ClosedSideTab {
            key: "browser:99".into(),
            title: "localhost:5173/settings".into(),
            icon_name: Some("globe".into()),
            file: None,
            detail: Some("localhost:5173".into()),
            data: Some("http://localhost:5173/settings".into()),
            closed_ms: now,
        },
    );
}

fn add_mock_browser_tab(s: &mut App, url: &str, title: &str, status: EngineStatus) -> u64 {
    let id = s.workspace_panes.browser.host.insert_mock_tab(url, title, status);
    s.register_existing_browser_tab(id);
    id
}

fn seed_browser_history(s: &mut App, visits_json: &str) {
    crate::plugin_host::stores::set("plugin.browser", "history", visits_json.into());
    crate::plugin_host::services::store::store_changed("browser", "history");
    s.toggle_side_region(&mut rune::Tx::default());
}

pub fn init_region(s: &mut App) {
    reset_side_stage(s);
    let Some(sid) = s.active_session_id().map(str::to_owned) else { return };
    match *s.fixture_run.variant {
        0 => {
            s.open_new_browser_tab("http://localhost:3000/dashboard");
            s.open_new_browser_tab("https://github.com/anomalyco/rune");
        }
        1 => {
            s.open_new_browser_tab("http://localhost:3000/");
            push_closed_settings_tab(s, &sid);
            s.open_side_new_tab(SessionPane::Side);
        }
        _ => {
            let t1 = s.open_new_browser_tab("http://localhost:3000/");
            let t2 = s.open_new_browser_tab("https://github.com/anomalyco/rune");
            let mut tx = rune::Tx::default();
            s.move_side_tab(&panel_key("browser", &t2.to_string()), SessionPane::Split, None, &mut tx);
            s.select_side_tab(&panel_key("browser", &t1.to_string()), &mut tx);
        }
    }
}

pub fn setup_region(s: &mut App, _play: &mut Play<'_, App>) {
    init_region(s);
}

pub const CLOSE_LAST_KEYS: &[Trigger] = &[
    replay(setup_close_last),
    Trigger::key('c', "Close the last tab", close_last),
];

/// Changes alone in the side panel, which closes 0.8 s on.
pub fn init_close_last(s: &mut App) {
    reset_side_stage(s);
    let Some(sid) = s.active_session_id().map(str::to_owned) else { return };
    s.show_review(&sid, &mut rune::Tx::default());
}

pub fn setup_close_last(s: &mut App, play: &mut Play<'_, App>) {
    init_close_last(s);
    play.after(0.8, close_last);
}

fn close_last(s: &mut App, play: &mut Play<'_, App>) {
    play.animated();
    s.close_side_tab(crate::review::REVIEW_KEY, &mut rune::Tx::default());
}

pub fn init_browser(s: &mut App) {
    reset_side_stage(s);
    match *s.fixture_run.variant {
        0 => {
            add_mock_browser_tab(s, "http://localhost:3000/dashboard", "Local Preview", EngineStatus::Ready);
        }
        1 => {
            add_mock_browser_tab(s, "http://localhost:3000/", "Local Preview", EngineStatus::Ready);
            add_mock_browser_tab(s, "https://github.com/anomalyco/rune", "anomalyco/rune", EngineStatus::Ready);
        }
        _ => {
            let id = add_mock_browser_tab(s, "http://localhost:5173/settings", "Settings App", EngineStatus::Ready);
            s.workspace_panes.browser.host.toggle_inspect(id);
        }
    }
}

pub fn setup_browser(s: &mut App, _play: &mut Play<'_, App>) {
    init_browser(s);
}

pub fn init_install(s: &mut App) {
    reset_side_stage(s);
    let status = match *s.fixture_run.variant {
        0 => EngineStatus::NotInstalled,
        1 => EngineStatus::Downloading { downloaded_bytes: 58_400_000, total_bytes: Some(128_352_035) },
        2 => EngineStatus::Failed(browser_pane::Fault::Unreachable { host: "anoma.ly".to_owned(), why: browser_pane::Net::NotFound }.into()),
        4 => EngineStatus::Verifying,
        5 => EngineStatus::Paused(browser_pane::PauseReason::OnBattery),
        // The engine went away with a page open.
        _ => EngineStatus::Failed(browser_pane::Fault::Stopped { ended: None, stderr: None }.into()),
    };
    add_mock_browser_tab(s, "http://localhost:3000/", "Local Preview", status);
}

pub fn setup_install(s: &mut App, _play: &mut Play<'_, App>) {
    init_install(s);
}

pub fn view_card(s: &App, p: &Pal) -> El {
    crate::panels::view::story_card(s, p, s.side_width(s.kernel.slots.get(&crate::panels::SIDE).laid_w.get()).min(640.0), 540.0)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Side panel/Side region", scene: |s| { init_region(s); stage(s, view_card); }, knobs: &[], keys: REGION_KEYS, variants: REGION_VARIANTS },
    // The whole window, so the panel slides shut beside the chat.
    Story { path: "Side panel/Close last tab", scene: init_close_last, knobs: &[], keys: CLOSE_LAST_KEYS, variants: &[] },
    Story { path: "Browser/Pane", scene: |s| { init_browser(s); stage(s, view_card); }, knobs: &[], keys: BROWSER_KEYS, variants: BROWSER_VARIANTS },
    Story { path: "Browser/Engine install", scene: |s| { init_install(s); stage(s, view_card); }, knobs: &[], keys: INSTALL_KEYS, variants: INSTALL_VARIANTS },
]);

/// Side panel New tab with browser address bar, recent pages, launchers, and recently closed
/// (`opencode#66818`, UP-270).
fn scene_side_new_tab(s: &mut App) {
    reset_side_stage(s);
    s.workspace_panes.browser.host.set_mock_status(EngineStatus::Ready);
    if let Some(sid) = s.active_session_id().map(str::to_owned) {
        push_closed_settings_tab(s, &sid);
    }
    seed_browser_history(
        s,
        r#"{"visits":[{"url":"https://github.com/anomalyco/rune","title":"anomalyco/rune"},{"url":"http://localhost:3000/dashboard","title":"Local Dashboard"}]}"#,
    );
}

/// Headless verification scene for `opencode#67580`: side panel New tab page with "From this
/// session" links (4 GitHub PRs showing open/draft/merged/closed status icons & live titles, a
/// Console artifact link with Console logo, a normalized 0.0.0.0 -> localhost link, and a preview
/// link) plus deduplicated "Recent" visits below.
fn scene_browser_new_tab_links(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, Part};
    reset_side_stage(s);
    s.workspace_panes.browser.host.set_mock_status(EngineStatus::Ready);
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::plugin_host::native::browser::github_pr::{PullRequestInfo, PullRequestStatus, seed_fixture};
        for (url, status, title) in [
            ("https://github.com/anomalyco/opencode/pull/67580", PullRequestStatus::Open, "Show session links and PR status on New tab"),
            ("https://github.com/anomalyco/opencode/pull/67581", PullRequestStatus::Draft, "WIP browser link grouping"),
            ("https://github.com/anomalyco/opencode/pull/67542", PullRequestStatus::Merged, "Ignore Stop right after a Send click"),
            ("https://github.com/anomalyco/opencode/pull/67100", PullRequestStatus::Closed, "Deprecated tab switcher prototype"),
        ] {
            seed_fixture(url, PullRequestInfo { status, title: Some(title.into()) });
        }
    }
    if let Some(sid) = s.active_session_id().map(str::to_owned)
        && let Some(t) = s.transcripts.get_mut(&sid)
    {
        t.messages.push(Message::Assistant(Assistant {
            id: "msg_bntl_a1".into(),
            completed: Some(1).into(),
            parts: vec![Part::Text {
                text: [
                    "Here are the session links:",
                    "- https://github.com/anomalyco/opencode/pull/67580",
                    "- https://github.com/anomalyco/opencode/pull/67581",
                    "- https://github.com/anomalyco/opencode/pull/67542",
                    "- https://github.com/anomalyco/opencode/pull/67100",
                    "- [Design doc](https://opncd.ai/s/abc123)",
                    "- http://0.0.0.0:3000/dashboard",
                    "- https://pr-42.opencode-preview.vercel.app",
                ]
                .join("\n"),
            }]
            .into(),
            ..Default::default()
        }));
    }
    seed_browser_history(
        s,
        r#"{"visits":[{"url":"http://localhost:3000/dashboard","title":"Local Dashboard"},{"url":"https://docs.rs/rune","title":"rune - Rust"}]}"#,
    );
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("side-new-tab", scene_side_new_tab),
    ("browser-new-tab-links", scene_browser_new_tab_links),
]);
