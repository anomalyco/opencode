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
    // Fixture data marks background tabs running (e.g. `ses_fx0006`); clear them so settled
    // scenes stay quiescent without background tab spinners (`busy_scene` re-inserts the open id).
    if !s.running.is_empty() {
        s.running.clear();
    }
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

/// Shows the scene in side tabs (the Sidebar sorted by Manual) rather than Desktop's default top tabs.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn side_tabs(s: &mut App) {
    s.settings.new_navigation.mode = crate::settings::new_navigation::NavMode::Sessions;
    s.settings.new_navigation.sidebar_sort = crate::settings::new_navigation::SidebarSort::Manual;
    *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
}

/// Pins two of the fixture's sessions.
#[cfg(not(target_arch = "wasm32"))]
fn pin_two(s: &mut App) {
    let srv = crate::servers::runtime::active(s).clone();
    for id in ["ses_fx0003aaaaaaaaaaaaaaaaaa", "ses_fx0006aaaaaaaaaaaaaaaaaa"] {
        crate::tabs::pins::update(s, |d| d.pin(crate::tabs::pins::PinRef::new(srv.clone(), id)));
    }
}

/// The Recent sidebar under Group by Status, showing the given Show on row items.
#[cfg(not(target_arch = "wasm32"))]
fn sidebar_rows(s: &mut App, time: bool, project: bool, server: bool) {
    busy_scene(s);
    side_tabs(s);
    let nav = &mut s.settings.new_navigation;
    nav.mode = crate::settings::new_navigation::NavMode::Sessions;
    nav.sidebar_sort = crate::settings::new_navigation::SidebarSort::Recent;
    nav.group_by = crate::settings::new_navigation::GroupBy::Status;
    (nav.show_time, nav.show_project, nav.show_server) = (time, project, server);
}

/// One session per background-work state, each named for it: a shell that outlives its turn, read,
/// unread or failed; a shell beside a running turn; and no shell. Every list shows the same state.
#[cfg(not(target_arch = "wasm32"))]
fn background_work(s: &mut App) {
    use opencode_kit::model::SessionOutcome;
    const ROWS: [(&str, &str, bool); 6] = [
        ("ses_fx0001aaaaaaaaaaaaaaaaaa", "Open, shell", true),
        ("ses_fx0006aaaaaaaaaaaaaaaaaa", "Turn and shell", true),
        ("ses_fx0003aaaaaaaaaaaaaaaaaa", "Read, shell", true),
        ("ses_fx0004aaaaaaaaaaaaaaaaaa", "Unread, shell", true),
        ("ses_fx0007aaaaaaaaaaaaaaaaaa", "Failed, shell", true),
        ("ses_fx0010aaaaaaaaaaaaaaaaaa", "Read, no shell", false),
    ];
    open_settled(s);
    s.requests.clear();
    let now = *s.now_ms;
    let mut tabs = Vec::new();
    for (id, title, shell) in ROWS {
        if let Some(info) = s.sessions.iter_mut().find(|x| x.id == id) {
            info.title = Box::from(title);
            let unread = title.starts_with("Unread") || title.starts_with("Failed");
            info.idle = Some(now - 60_000).into();
            info.viewed = Some(if unread { now - 120_000 } else { now }).into();
            info.outcome = if title.starts_with("Failed") { SessionOutcome::Failed } else { SessionOutcome::Succeeded };
            tabs.push(crate::tabs::Tab::session(id, title, info.directory.clone()));
        }
        if shell {
            let job = serde_json::json!({ "info": {
                "id": format!("job_{id}"), "sessionID": id, "status": "running", "kind": "shell",
                "shellID": format!("sh_{id}"), "command": "bun run dev", "time": { "started": now - 90_000 },
            } });
            crate::subagents::jobs::event(s, "experimental.job.updated", &job);
        }
    }
    *s.tabs = tabs;
    s.running.insert(ROWS[1].0.to_owned());
}

/// [`background_work`] in the sidebar, sorted by Recent under Group by Status, or by Manual.
#[cfg(not(target_arch = "wasm32"))]
fn background_work_sidebar(s: &mut App, sort: crate::settings::new_navigation::SidebarSort) {
    background_work(s);
    side_tabs(s);
    s.settings.new_navigation.sidebar_sort = sort;
    s.settings.new_navigation.group_by = crate::settings::new_navigation::GroupBy::Status;
}

/// The Recent sidebar with three sessions hidden (forever, for a day, until reply), its Hidden
/// section folded or `open`.
#[cfg(not(target_arch = "wasm32"))]
fn sidebar_hidden(s: &mut App, open: bool) {
    use crate::session_menu::preferences;
    sidebar_rows(s, false, false, false);
    crate::session_menu::hydrate(s);
    let srv = crate::servers::runtime::active(s).clone();
    preferences::update(s, preferences::Kind::Hidden, &srv, "ses_fx0005aaaaaaaaaaaaaaaaaa", true);
    let until = s.now_minute_ms() + 24 * 60 * 60 * 1000;
    preferences::hide_until(s, &srv, "ses_fx0009aaaaaaaaaaaaaaaaaa", until);
    let now = *s.now_ms;
    preferences::hide_until_reply(s, &srv, "ses_fx0011aaaaaaaaaaaaaaaaaa", now);
    if open {
        crate::shell::navigation::state_mut(s).collapsed.insert(crate::shell::navigation::view_model::HIDDEN.to_owned());
    }
}

/// The Sidebar sorted by Manual, showing the given Show on row items.
#[cfg(not(target_arch = "wasm32"))]
fn manual_rows(s: &mut App, time: bool, project: bool, server: bool) {
    busy_scene(s);
    side_tabs(s);
    let nav = &mut s.settings.new_navigation;
    (nav.show_time, nav.show_project, nav.show_server) = (time, project, server);
}

/// The Sidebar sorted by Manual and grouped by project, one line a row.
#[cfg(not(target_arch = "wasm32"))]
fn manual_grouped(s: &mut App) {
    manual_rows(s, false, false, false);
    s.settings.new_navigation.manual_group_by = crate::settings::new_navigation::ManualGroupBy::Project;
}

/// The Sidebar sorted by Manual with the second tab carried down about one and a half rows.
#[cfg(not(target_arch = "wasm32"))]
fn manual_drag(s: &mut App, time: bool, project: bool) {
    use crate::tabs::sections::{self as sec, drag};
    manual_rows(s, time, project, false);
    let Some(lead) = s.tabs.get(1).map(crate::tabs::Tab::uid) else { return };
    let end = crate::view::sidebar::sections::look::section_style(s);
    let row_h = end.row_h(&lead, false);
    let spec = drag::TabDragSpec {
        lead: lead.clone(),
        uids: vec![lead],
        items: sec::shown_items(s),
        end,
        grab_y: 0.0,
        start_scroll: 0.0,
        grouping: std::rc::Rc::new(sec::grouping(s)),
    };
    let st = &mut sec::state_mut(s).drag;
    drag::step(st, drag::Event::Down { spec, touch: false });
    for dy in [10.0, row_h, row_h * 1.6] {
        drag::step(st, drag::Event::Move { dy, scroll_y: 0.0, viewport: None, reduced_motion: false });
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn open_side_tabs(s: &mut App) {
    open_settled(s);
    side_tabs(s);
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
    "streaming",
    "busy",
    "busy-deliver",
    "queue",
    "queue-3",
    "queue-quotes",
    "queue-quotes-more",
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

#[cfg(not(target_arch = "wasm32"))]
fn home_folder(s: &mut App) {
    side_tabs(s);
    *s.home = "/Users/demo".into();
    s.settings.home_folder = Some(true);
    s.settings.new_navigation.mode = crate::settings::new_navigation::NavMode::Sessions;
    s.settings.new_navigation.sidebar_sort = crate::settings::new_navigation::SidebarSort::Recent;
    s.settings.new_navigation.group_by = crate::settings::new_navigation::GroupBy::Project;
}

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
    ("home", |s| {
        *s.route = crate::Route::Home;
        *s.gestures.home_open = true;
    }),
    ("session", open_settled),
    // The settled session with Experimental › Unified search off: the separate dialogs.
    ("search-off", |s| {
        open_settled(s);
        s.settings.unified_search = Some(false);
    }),
    ("streaming", streaming_scene),
    // The open session's turn still running, so Enter steers and ⌘⏎ queues.
    ("busy", busy_scene),
    // New Navigation grouped by project, on a server whose home folder is known.
    ("home-folder", home_folder),
    // The same with Experimental › Home folder off: no pinned row, new sessions in the last project.
    ("home-folder-off", |s| {
        home_folder(s);
        s.settings.home_folder = Some(false);
    }),
    // New Navigation with the open session's turn running (its row's radar) and two pinned sessions at the top.
    ("new-navigation-busy", |s| {
        busy_scene(s);
        side_tabs(s);
        s.settings.new_navigation.mode = crate::settings::new_navigation::NavMode::Sessions;
        s.settings.new_navigation.sidebar_sort = crate::settings::new_navigation::SidebarSort::Recent;
        let srv = crate::servers::runtime::active(s).clone();
        for id in ["ses_fx0003aaaaaaaaaaaaaaaaaa", "ses_fx0006aaaaaaaaaaaaaaaaaa"] {
            crate::tabs::pins::update(s, |d| d.pin(crate::tabs::pins::PinRef::new(srv.clone(), id)));
        }
    }),
    ("sidebar-rows-none", |s| sidebar_rows(s, false, false, false)),
    ("sidebar-recent-pinned", |s| {
        sidebar_rows(s, false, false, false);
        pin_two(s);
    }),
    // Pinned rows carry Show on row's details as every other row does.
    ("sidebar-recent-pinned-time-project", |s| {
        sidebar_rows(s, true, true, false);
        pin_two(s);
    }),
    // Time alone: each row's end slot shows its status, or its age when it has none.
    ("sidebar-recent-pinned-time", |s| {
        sidebar_rows(s, true, false, false);
        pin_two(s);
    }),
    ("sidebar-rows-time-actions", |s| {
        sidebar_rows(s, true, false, false);
        s.settings.new_navigation.row_actions = opencode_feature_settings::new_navigation::RowAction::ALL.to_vec();
    }),
    ("sidebar-manual-pinned-time-project", |s| {
        manual_rows(s, true, true, false);
        pin_two(s);
    }),
    ("background-work", background_work),
    ("background-work-recent", |s| background_work_sidebar(s, crate::settings::new_navigation::SidebarSort::Recent)),
    ("background-work-manual", |s| background_work_sidebar(s, crate::settings::new_navigation::SidebarSort::Manual)),
    ("background-work-pinned", |s| {
        background_work_sidebar(s, crate::settings::new_navigation::SidebarSort::Recent);
        pin_two(s);
    }),
    ("background-work-home", |s| {
        background_work(s);
        *s.route = crate::Route::Home;
        *s.gestures.home_open = true;
    }),
    ("sidebar-hidden", |s| sidebar_hidden(s, false)),
    ("sidebar-hidden-open", |s| sidebar_hidden(s, true)),
    ("sidebar-manual", |s| {
        busy_scene(s);
        side_tabs(s);
    }),
    ("sidebar-manual-pinned", |s| {
        busy_scene(s);
        side_tabs(s);
        pin_two(s);
    }),
    ("sidebar-manual-time", |s| manual_rows(s, true, false, false)),
    ("sidebar-manual-pinned-time", |s| {
        manual_rows(s, true, false, false);
        pin_two(s);
    }),
    ("sidebar-manual-time-actions", |s| {
        manual_rows(s, true, false, false);
        s.settings.new_navigation.row_actions = opencode_feature_settings::new_navigation::RowAction::ALL.to_vec();
    }),
    ("sidebar-manual-time-project", |s| manual_rows(s, true, true, false)),
    ("sidebar-manual-project-server", |s| manual_rows(s, false, true, true)),
    ("sidebar-manual-time-project-server", |s| manual_rows(s, true, true, true)),
    // Grouped by project, whose rows leave the project off: Time alone on their second line.
    ("sidebar-manual-grouped-time", |s| {
        manual_rows(s, true, true, false);
        s.settings.new_navigation.manual_group_by = crate::settings::new_navigation::ManualGroupBy::Project;
    }),
    ("sidebar-manual-grouped", |s| manual_grouped(s)),
    // A person's section over the projects' groups: a tab moves between it and its own project.
    ("sidebar-manual-grouped-sections", |s| {
        manual_grouped(s);
        let members = [1, 2].iter().filter_map(|&i| s.tabs.get(i)).map(crate::tabs::Tab::uid).collect();
        crate::tabs::sections::state_mut(s).doc.sections =
            vec![crate::tabs::sections::Section { id: "scene-review".into(), name: "Review".into(), collapsed: false, members }];
    }),
    // Every action turned on, shown on the second tab as while its menu is open.
    ("sidebar-manual-actions", |s| {
        manual_rows(s, true, true, false);
        s.settings.new_navigation.row_actions = opencode_feature_settings::new_navigation::RowAction::ALL.to_vec();
        let target = s.tabs.get(1).map(|t| crate::view::tab_strip::target(s, t));
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = target;
    }),
    // Actions on, a single line: the default row with its hover's buttons.
    ("sidebar-manual-actions-plain", |s| {
        manual_rows(s, false, false, false);
        s.settings.new_navigation.row_actions = opencode_feature_settings::new_navigation::RowAction::ALL.to_vec();
        let target = s.tabs.get(1).map(|t| crate::view::tab_strip::target(s, t));
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = target;
    }),
    // Time and Project, the second tab carried down past two-line rows: they part by its slot.
    ("sidebar-manual-drag", |s| manual_drag(s, true, true)),
    ("sidebar-manual-drag-plain", |s| manual_drag(s, false, false)),
    ("sidebar-rows-time", |s| sidebar_rows(s, true, false, false)),
    ("sidebar-rows-project", |s| sidebar_rows(s, false, true, false)),
    ("sidebar-rows-server", |s| sidebar_rows(s, false, false, true)),
    ("sidebar-rows-time-project", |s| sidebar_rows(s, true, true, false)),
    ("sidebar-rows-time-server", |s| sidebar_rows(s, true, false, true)),
    ("sidebar-rows-project-server", |s| sidebar_rows(s, false, true, true)),
    ("sidebar-rows-time-project-server", |s| sidebar_rows(s, true, true, true)),
    // Running turn with two active subagents so Working sits above the floating subagents pill.
    ("busy-subagents", |s| {
        busy_scene(s);
        let (parent, now) = (crate::stories::sid(s), *s.now_ms);
        seed_subagents(s, &parent, "", &[("ses_busy_sub_1", "Audit timeline motion", 0, now - 1000), ("ses_busy_sub_2", "Check scroll anchoring", 0, now - 2000)], true);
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
    // Settings › Layout: Tabs at the side, with the session open.
    ("layout-side-tabs", open_side_tabs),
    // Home with Tabs at the side, its compact project scope picker and ProviderTip.
    ("home-tabs", |s| {
        side_tabs(s);
        *s.route = crate::Route::Home;
        *s.gestures.home_open = true;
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
