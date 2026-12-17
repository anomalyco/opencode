#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::model::Message;

#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
use crate::{App, Route};

#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub(crate) fn open_scene(s: &mut App) {
    opencode_ui::readability::reset_table_look();
    let id = s.fixture_run.fixture["open"].as_str().map(str::to_owned).or_else(|| s.sessions.first().map(|x| x.id.to_string()));
    if let Some(id) = id {
        *s.route = Route::here(id.clone());
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_settled(s: &mut App) {
    open_scene(s);
    s.finish_stream();
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn busy_scene(s: &mut App) {
    open_settled(s);
    if let Route::Session { id, .. } = (*s.route).clone() {
        if let Some(Message::Assistant(a)) = s.transcripts.get_mut(&id).and_then(|t| t.messages.last_mut()) {
            a.completed = None.into();
        }
        s.running.insert(id);
    }
}

/// Shows the scene in side tabs rather than Desktop's default top tabs.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn side_tabs(s: &mut App) {
    s.settings.tab_layout = crate::layout_state::TabLayout::Vertical;
    *s.layout = crate::layout_state::Shell::at_rest(s.settings.tab_layout);
}

#[cfg(not(target_arch = "wasm32"))]
fn open_side_tabs(s: &mut App) {
    open_settled(s);
    side_tabs(s);
}

#[cfg(not(target_arch = "wasm32"))]
fn open_consolidated_list(s: &mut App) {
    open_settled(s);
    s.settings.sidebar_organize = crate::settings::Organize::Consolidated;
    s.settings.navigation = crate::settings::Navigation::List;
    *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
}

/// Ensures each `(id, title, created, updated)` child session exists under `parent` (inheriting
/// its project and directory, falling back to `default_dir`) and marks it running when `running`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn seed_subagents(
    s: &mut App,
    parent: &str,
    agent: &str,
    specs: &[(&str, &str, i64, i64)],
    running: bool,
) {
    let (project, directory) = s
        .session(parent)
        .map(|from| (from.project.clone(), from.directory.share()))
        .unwrap_or_else(|| (Default::default(), opencode_kit::model::intern_directory(&s.default_dir)));
    let agent = opencode_kit::model::intern_agent_opt(agent);
    for &(id, title, created, updated) in specs {
        if !s.sessions.iter().any(|info| info.id == id) {
            s.sessions.push(opencode_kit::model::SessionInfo {
                id: id.into(),
                parent: opencode_kit::model::intern_parent(parent),
                project: project.clone(),
                directory: directory.share(),
                title: title.into(),
                agent: agent.clone(),
                created,
                updated,
                ..Default::default()
            });
        }
        if running {
            s.running.insert(id.into());
        }
    }
}

/// A named scene: `--snap SCENE` and `--list-scenes`.
#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub(crate) type Scene = (&'static str, fn(&mut App));

/// The app's scenes in the order `--list-scenes` shows them. One not named here goes after these, by
/// module path.
#[cfg(not(target_arch = "wasm32"))]
const ORDER: &[&str] = &[
    "home",
    "no-server",
    "session",
    "compact-send",
    "streaming",
    "busy",
    "busy-deliver",
    "queue",
    "queue-3",
    "queue-5",
    "queue-25",
    "queue-50",
    "queue-question",
    "queue-question-3",
    "queue-question-morph",
    "draft",
    "settings",
    "settings-sidebar-closed",
    "question",
    "question-custom-multiline",
    "question-composer",
    "question-composer-multiline",
    "question-composer-many",
    "question-morph",
    "question-long",
    "sidebar-closed",
    "layout-side-tabs",
    "tab-overflow",
    "status",
    "tab-badges",
    "quote-long-selector",
    "demo",
];

/// Opens the built-in fixture session and queues its live streaming turn for playback.
#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub(crate) fn streaming_scene(s: &mut App) {
    open_scene(s);
    // Playback starts on the first poll.
    if let Some(id) = s.fixture_run.fixture["open"].as_str().map(str::to_owned) {
        s.start_stream_if_due(&id);
    }
}

#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub(crate) fn all() -> Vec<Scene> {
    #[cfg(all(target_arch = "wasm32", feature = "web-preview"))]
    {
        vec![("streaming", streaming_scene)]
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::stories::ordered(rune_register::collect(&SCENE_LIST), ORDER, |s| s.0)
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::slice!(pub(crate) SCENE_LIST: Scene);

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(SCENE_LIST: Scene = [
    ("home", |_| {}),
    ("session", open_settled),
    ("compact-send", |s| {
        open_settled(s);
        let dir = s.session(&crate::stories::sid(s)).map(|info| info.directory.clone());
        crate::session::meta::flags::set_fixture(s, dir, "compact_on_send", true);
    }),
    ("streaming", streaming_scene),
    // The open session's turn still running, so Enter steers and ⌘⏎ queues.
    ("busy", busy_scene),
    // A projectless draft and its session in New Navigation, grouped by project.
    ("no-project", |s| {
        side_tabs(s);
        s.fixture_run.fixture["scratch"] = "/demo/opencode/scratch/560fc64f-cce4-40d2-8f1b-f23716d1f6b6".into();
        s.settings.new_navigation.enabled = true;
        s.settings.new_navigation.mode = crate::settings::new_navigation::NavMode::Sessions;
        s.settings.new_navigation.group_by = crate::settings::new_navigation::GroupBy::Project;
        crate::session::meta::flags::set_fixture(s, None, "no_project", true);
    }),
    // New Navigation with the open session's turn running: its row's radar and the Running shelf.
    ("new-navigation-busy", |s| {
        busy_scene(s);
        side_tabs(s);
        s.settings.new_navigation.enabled = true;
        s.settings.new_navigation.mode = crate::settings::new_navigation::NavMode::Sessions;
        s.settings.new_navigation.running_at_bottom = true;
    }),
    // Running turn with two active subagents so Working sits above the floating subagents pill.
    ("busy-subagents", |s| {
        busy_scene(s);
        let (parent, now) = (crate::stories::sid(s), *s.now_ms);
        seed_subagents(s, &parent, "", &[("ses_busy_sub_1", "Audit timeline motion", 0, now - 1000), ("ses_busy_sub_2", "Check scroll anchoring", 0, now - 2000)], true);
    }),
    // The open session's own turn over and two subagents still running under it: its status
    // line says it waits for them, over their capsule.
    ("waiting-subagents", |s| {
        open_settled(s);
        let (parent, now) = (crate::stories::sid(s), *s.now_ms);
        seed_subagents(s, &parent, "", &[("ses_waiting_sub_1", "Audit timeline motion", 0, now - 1000), ("ses_waiting_sub_2", "Check scroll anchoring", 0, now - 2000)], true);
    }),
    // Busy, then the server takes the steer at 5.6 s and the queued prompts at 6.6 and
    // 7.6 s: with `apps/desktop/scripts/steer-dock.json`, a steer and two queued prompts delivered.
    ("busy-deliver", |s| {
        busy_scene(s);
        let Route::Session { id, .. } = (*s.route).clone() else { return };
        let next = |kind: &str| serde_json::json!({ "sessionID": id, "next": kind });
        *s.fixture_run.playback = [(5.6, "session.inbox.delivered".into(), next("steer")), (6.6, "session.inbox.delivered".into(), next("queue")), (7.6, "session.inbox.delivered".into(), next("queue"))].into();
    }),
    ("draft", |s| { s.open_draft_tab(); }),
    ("settings", |s| { open_settled(s); s.open_settings(); }),
    // The storybook (⌘⇧D)'s stories are scenes too, under their paths ("Timeline/Send"):
    // `--playground PATH [--variant NAME]` opens one with its motion playing (`stories/mod.rs`).
    ("sidebar-closed", |s| { open_side_tabs(s); *s.sidebar_open = false; }),
    // Settings › Interface layout: Side tabs, with the session open.
    ("layout-side-tabs", open_side_tabs),
    // Consolidated List: pinned area + grouped/sorted Recent in the sidebar (forces vertical).
    ("sidebar-consolidated-list", open_consolidated_list),
    // Consolidated List grouped by status with metadata on.
    ("sidebar-consolidated-list-grouped", |s| {
        open_consolidated_list(s);
        crate::view::sidebar::recent_view::update(s, |v| {
            v.group_by = crate::view::sidebar::recent_view::GroupBy::Status;
            v.metadata = true;
        });
    }),
    // Consolidated Home with compact project scope picker and ProviderTip.
    ("home-consolidated", |s| {
        s.settings.sidebar_organize = crate::settings::Organize::Consolidated;
        s.settings.navigation = crate::settings::Navigation::Tabs;
        s.settings.tab_layout = crate::layout_state::TabLayout::Vertical;
        *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
        *s.route = crate::Route::Home;
    }),
    // Settings > Experimental > Organize vertical sidebar: One list.
    ("sidebar-list", |s| { open_side_tabs(s); s.settings.sidebar_organize = crate::settings::Organize::List; }),
    // Settings > Experimental > Organize vertical sidebar: Customize, grouped by project.
    ("sidebar-customized", |s| { open_side_tabs(s); s.settings.sidebar_organize = crate::settings::Organize::Customize; }),
    // Customize in one list, by last update, subagents shown.
    ("sidebar-customized-list", |s| {
        open_side_tabs(s);
        s.settings.sidebar_organize = crate::settings::Organize::Customize;
        let c = &mut s.project_state.customize;
        c.grouping = crate::view::sidebar::grouping::Grouping::None;
        c.ordering = crate::view::sidebar::grouping::Ordering::Updated;
        c.show.subagents = true;
    }),
    // Settings > Experimental > Organize vertical sidebar: Recent, two sessions pinned.
    ("sidebar-recent", |s| {
        open_side_tabs(s);
        s.settings.sidebar_organize = crate::settings::Organize::Recent;
        let server = crate::servers::runtime::active(s).as_str().to_owned();
        let ids: Vec<String> = s.sessions.iter().filter(|i| i.parent.is_none()).skip(2).take(2).map(|i| i.id.to_string()).collect();
        for id in ids {
            s.project_state.recent.pin(crate::view::sidebar::state::key(&server, &id));
        }
    }),
    // Top tabs past what the titlebar holds: they shrink to icons, then scroll.
    ("tab-overflow", |s| {
        open_settled(s);
        let dir = (*s.default_dir).clone();
        for n in 1..=24 {
            s.tabs.push(crate::tabs::Tab::session(format!("ses_overflow_{n:02}"), format!("Overflow tab {n}"), dir.clone()));
        }
    }),
    ("status", |s| {
        open_settled(s);
        for e in s.fixture_run.fixture["status_events"].as_array().cloned().unwrap_or_default() {
            s.fixture_run.playback.push_back((e["t"].as_f64().unwrap_or(0.0), e["type"].as_str().unwrap_or("").into(), e["data"].clone()));
        }
    }),
    // User bubble with normal wrapping prose plus a long browser "Select element" note selector
    // and a long file line reference (#4041): both references truncate cleanly inside the bubble.
    ("quote-long-selector", |s| {
        open_settled(s);
        let id = crate::stories::sid(s);
        let msg_id = "msg_quote_long_selector";
        let selector = r#"div.tp-x.3.py-2\.5 > div.flex.items-center > a.p-1\.5.min-w-\[44px\] > span.material-symbols-outlined"#;
        opencode_kit::model::set_user_comments(
            msg_id,
            vec![
                opencode_kit::model::NoteComment {
                    origin: "browser".into(),
                    label: "Selected element".into(),
                    title: Some(selector.into()),
                    subtitle: Some("http://localhost:3000/dashboard".into()),
                    icon: Some("select-element".into()),
                    subject: format!("element `{selector}`"),
                    comment: "Center the icon vertically inside this button and keep the 44px tap target.".into(),
                    ..Default::default()
                }
                .into(),
                opencode_kit::model::FileComment {
                    path: "packages/session-ui/src/components/navigation/header_action_toolbar_button_layout.tsx".into(),
                    lines: Some((118, 142)),
                    comment: "Keep the icon alignment consistent with the toolbar button styles.".into(),
                    ..Default::default()
                }
                .into(),
            ],
        );
        if let Some(t) = s.transcripts.get_mut(&id) {
            t.messages = vec![
                Message::User {
                    id: msg_id.into(),
                    text: "Normal paragraph text in the same user bubble wraps cleanly across multiple lines while the attached browser element selector and file reference below truncate inside the bubble width.".into(),
                },
                Message::Assistant(opencode_kit::model::Assistant {
                    id: "msg_quote_long_selector_reply".into(),
                    completed: Some(1).into(),
                    parts: vec![opencode_kit::model::Part::Text {
                        text: "Updated the button alignment and verified the 44px minimum target size.".into(),
                    }]
                    .into(),
                    ..Default::default()
                }),
            ];
        }
    }),
]);
