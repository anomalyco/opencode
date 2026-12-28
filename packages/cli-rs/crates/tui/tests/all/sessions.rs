//! Session list and open-dialog navigation.

use crate::support::{self, Fake, Harness, Log, WAIT, deref_harness};

use std::sync::Arc;
use std::time::Duration;

use opencode_api::generated::SessionID;
use opencode_tui::{Args, Deps, Route};
use serde_json::{Value, json};

const DIRECTORY: &str = "/tmp/opencode/app";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    List,
    Open,
}

type Logged = (String, String, Option<Value>);

fn fake(mode: Mode, now: f64, delete_status: u16) -> Fake {
    Fake::new(move |seen| {
        let path = seen.path.as_str();
        let param = |name: &str| Some(seen.param(name)).filter(|value| !value.is_empty());
        match (seen.method.as_str(), path) {
            ("GET", "/api/location") => (
                200,
                json!({
                    "directory": param("location[directory]").unwrap_or_else(|| DIRECTORY.to_owned()),
                    "project": { "id": "proj_app", "directory": DIRECTORY, "canonical": DIRECTORY },
                }),
            ),
            ("GET", "/api/project") => (200, projects()),
            ("GET", "/api/worktree") => (200, json!([{ "directory": "/tmp/opencode/app-feature" }])),
            ("POST", "/api/worktree") => (200, json!({ "directory": "/tmp/opencode/app-new" })),
            ("POST", "/api/worktree/refresh") => (204, Value::Null),
            ("GET", "/api/session") => {
                let all = param("project").is_none() && param("directory").is_none();
                let (base, extra) = match mode {
                    Mode::List => (scoped(), other()),
                    Mode::Open => (recent(now), recent_other(now)),
                };
                let mut sessions = base;
                if all {
                    sessions.push(extra);
                }
                sessions.sort_by(|a, b| {
                    b["time"]["updated"].as_f64().unwrap().total_cmp(&a["time"]["updated"].as_f64().unwrap())
                });
                if let Some(search) = param("search") {
                    sessions.retain(|session| {
                        session["title"].as_str().is_some_and(|title| title.to_lowercase().contains(&search))
                    });
                }
                (200, json!({ "data": sessions, "cursor": {} }))
            }
            ("DELETE", _) if path.starts_with("/api/session/") => {
                (delete_status, json!({ "_tag": "NotFound", "message": "gone" }))
            }
            ("PATCH", _) if path.starts_with("/api/session/") => (204, Value::Null),
            ("GET", _) if path.starts_with("/api/session/") && path.ends_with("/message") => {
                (200, json!({ "data": [], "cursor": {} }))
            }
            ("GET", _) if path.starts_with("/api/session/") => {
                let id = path.trim_start_matches("/api/session/");
                let short = session("ses_12345678901234567", Some("Short direct"), noon(4), json!({}));
                match scoped().into_iter().chain(recent(now)).chain([short]).find(|session| session["id"] == id) {
                    Some(session) => (200, json!({ "data": session })),
                    None => support::not_found(),
                }
            }
            _ => support::not_found(),
        }
    })
}

fn noon(day: u32) -> f64 {
    let date = opencode_util::time::Date { year: 2026, month: 3, day };
    opencode_util::time::UTC.instant(date, 12 * 3600) as f64
}

fn session(id: &str, title: Option<&str>, updated: f64, extra: Value) -> Value {
    let mut session = json!({
        "id": id, "projectID": "proj_app", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": updated, "updated": updated },
        "location": { "directory": DIRECTORY },
    });
    if let Some(title) = title {
        session["title"] = json!(title);
    }
    for (key, value) in extra.as_object().unwrap() {
        session[key] = value.clone();
    }
    session
}

fn scoped() -> Vec<Value> {
    vec![
        session("ses_b", Some("Write docs"), noon(3) - 3_600_000.0, json!({})),
        session("ses_a", Some("Fix the parser"), noon(3), json!({})),
        session("ses_c", None, noon(1), json!({ "location": { "directory": "/tmp/opencode/app-feature" } })),
    ]
}

fn other() -> Value {
    session(
        "ses_d",
        Some("Other project"),
        noon(2),
        json!({ "projectID": "proj_other", "location": { "directory": "/tmp/other" } }),
    )
}

fn recent(now: f64) -> Vec<Value> {
    vec![
        session("ses_r1", Some("Review the plan"), now - 5.0 * 60_000.0, json!({})),
        session("ses_r2", Some("Fix the parser"), now - 3.0 * 3_600_000.0, json!({})),
        session(
            "ses_r3",
            Some("Explore the worktree"),
            now - 2.0 * 86_400_000.0,
            json!({ "location": { "directory": "/tmp/opencode/app-feature" } }),
        ),
    ]
}

fn recent_other(now: f64) -> Value {
    session(
        "ses_r4",
        Some("Other project"),
        now - 40.0 * 86_400_000.0,
        json!({ "projectID": "proj_other", "location": { "directory": "/tmp/other" } }),
    )
}

fn projects() -> Value {
    json!([
        { "id": "proj_app", "canonical": DIRECTORY, "name": "App", "vcs": "git",
          "time": { "created": 1, "updated": 2, "active": 3 }, "sandboxes": [] },
        { "id": "proj_other", "canonical": "/tmp/other",
          "time": { "created": 1, "updated": 2, "active": 2 }, "sandboxes": [] },
    ])
}

struct Kit {
    harness: Harness,
    log: Log,
    state: std::path::PathBuf,
    _home: opencode_util::temp::TempDir,
}

deref_harness!(Kit);

impl Kit {
    fn new(mode: Mode) -> Self {
        Self::with(mode, 200)
    }

    fn with(mode: Mode, delete_status: u16) -> Self {
        let home = opencode_util::temp::tempdir().unwrap();
        let paths = support::home_paths(home.path());
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::write(paths.state.join("session.json"), r#"{"pinned":["ses_b"]}"#).unwrap();
        let state = paths.state.clone();
        let fake = fake(mode, opencode_tui::dialogs::session_list::now_ms(), delete_status);
        let log = fake.log();
        let info = support::decode(r#"{ "tabs": { "mode": "off" }, "theme": { "name": "opencode", "mode": "dark" } }"#);
        let deps = Deps {
            directory: DIRECTORY.into(),
            config: support::config(info),
            roots: support::roots(paths, "test"),
            route: Route::Home,
            ..support::deps(Arc::new(fake))
        };
        let harness = support::mount_on(support::dark_app(100, 34), deps, Args::default());
        let kit = Self { harness, log, state, _home: home };
        // Exclude the background list read, identifiable by its directory, from dialog reads.
        let ids: Vec<&str> = match mode {
            Mode::List => vec!["ses_a", "ses_b", "ses_c"],
            Mode::Open => vec!["ses_r1", "ses_r2", "ses_r3"],
        };
        let tui = kit.tui.clone();
        let client = tui.data.client().clone();
        let remember = tui.weak();
        tui.app.spawn(
            async move {
                client
                    .session_list(&opencode_api::generated::SessionListInput {
                        limit: Some(50),
                        parent_id: Some(None),
                        directory: Some(DIRECTORY.to_owned().into()),
                        ..Default::default()
                    })
                    .await
            },
            move |_, result| {
                let tui = remember.upgrade().unwrap();
                for session in result.unwrap().data {
                    tui.data.remember(session);
                }
            },
        );
        assert!(
            kit.app.wait_until(WAIT, || {
                tui.data.read(|state| ids.iter().all(|id| state.session(&SessionID((*id).into())).is_some()))
            }),
            "the home never loaded the sessions:\n{}",
            kit.app.text()
        );
        kit
    }

    fn requests(&self) -> Vec<Logged> {
        let log = self.log.lock().unwrap();
        log.iter()
            .map(|seen| (seen.method.clone(), seen.url(), Some(seen.body.clone()).filter(|body| !body.is_null())))
            .collect()
    }

    /// Dialog reads in order, excluding the background session list.
    fn dialog_reads(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|(method, url, _)| {
                method == "GET"
                    && ["/api/location?", "/api/project", "/api/session?"].iter().any(|path| url.starts_with(path))
                    && !url.contains("&directory=")
            })
            .map(|(_, url, _)| url)
            .collect()
    }

    fn clear_log(&self) {
        self.log.lock().unwrap().clear();
    }

    /// Mutating requests, in order.
    fn mutations(&self) -> Vec<Logged> {
        self.requests().into_iter().filter(|(method, _, _)| method != "GET").collect()
    }

    fn open_list(&self) -> String {
        self.app.press("ctrl+x");
        self.app.press("l");
        assert!(self.tui.dialogs.is_open(), "{}", self.app.text());
        self.wait_for("Fix the parser")
    }

    fn pins(&self) -> Value {
        let file = self.state.join("session.json");
        let read = || std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        read().unwrap()
    }
}

#[test]
fn session_list_matches_typescript() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.only_dialog();
    support::wait_fixture(&kit.app, "E.11a/sessions");

    kit.app.press("ctrl+d");
    kit.wait_for("again to confirm");
    support::wait_fixture(&kit.app, "E.11a/sessions-delete");
}

#[test]
fn session_list_scope_and_search_match_typescript() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.app.press("ctrl+a");
    kit.wait_for("Other project");
    kit.only_dialog();
    support::wait_fixture(&kit.app, "E.11a/sessions-all");

    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.app.type_text("docs");
    kit.app.advance(Duration::from_millis(200));
    kit.wait_gone("Tue Mar 03 2026");
    kit.only_dialog();
    support::wait_fixture(&kit.app, "E.11a/sessions-search");
}

#[test]
fn open_dialog_matches_typescript() {
    let kit = Kit::new(Mode::Open);
    kit.app.press("ctrl+o");
    kit.wait_for("Other project");
    kit.wait_gone("Refreshing");
    kit.only_dialog();
    support::wait_fixture(&kit.app, "E.11a/open");

    for _ in 0..4 {
        kit.app.press("down");
    }
    kit.app.press("right");
    kit.wait_for("app-feature    ");
    support::wait_fixture(&kit.app, "E.11a/open-worktrees");
}

/// A session in a subdirectory of a worktree is named by the worktree: its `subpath` leads up to the worktree's root.
#[test]
fn a_session_below_a_worktree_root_is_named_by_the_worktree() {
    let nested = session(
        "ses_n",
        Some("Nested work"),
        noon(3),
        json!({ "location": { "directory": "/tmp/opencode/app-feature/src/lib" }, "subpath": "src/lib" }),
    );
    let fake = Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/project") => (200, projects()),
        ("GET", "/api/session") => (200, json!({ "data": [nested.clone()], "cursor": {} })),
        _ => support::base(seen, DIRECTORY),
    });
    let deps = Deps { directory: DIRECTORY.into(), route: Route::Home, ..support::deps(Arc::new(fake)) };
    let harness = support::mount(100, 30, deps);
    harness.wait_for("Model M");
    harness.app.press("ctrl+x");
    harness.app.press("l");
    let screen = harness.wait_for("Nested work");
    let row = screen.lines().find(|line| line.contains("Nested work")).unwrap();
    assert!(row.contains("app-feature") && !row.contains("lib"), "{screen}");
}

fn evented() -> (Harness, opencode_api::memory::Memory) {
    use opencode_api::memory::{Memory, Route as MemoryRoute};
    let session = session("ses_r1", Some("Review the plan"), 1.0, json!({}));
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [session], "cursor": {} })),
        MemoryRoute::json("GET", "/api/project", 200, &projects()),
        MemoryRoute::json(
            "GET",
            "/api/location",
            200,
            &json!({ "directory": DIRECTORY, "project": { "id": "proj_app", "directory": DIRECTORY, "canonical": DIRECTORY } }),
        ),
        MemoryRoute::json("GET", "/api/worktree", 200, &json!([{ "directory": "/tmp/opencode/app-feature" }])),
        MemoryRoute::body("POST", "/api/worktree/refresh", 204, None, ""),
    ];
    routes.extend(support::session_routes(&session));
    let memory = Memory::new(routes);
    let deps = Deps {
        directory: DIRECTORY.into(),
        config: support::config(support::decode(r#"{ "tabs": { "mode": "off" }, "animations": false }"#)),
        events: true,
        route: Route::Home,
        ..support::deps(Arc::new(memory.clone()))
    };
    (support::mount(100, 34, deps), memory)
}

#[test]
fn a_session_waiting_on_a_form_is_marked_with_a_question() {
    let (harness, memory) = evented();
    memory.emit(&json!({
        "id": "evt_form", "created": 1, "type": "form.created", "location": { "directory": DIRECTORY },
        "data": { "form": { "id": "frm_1", "sessionID": "ses_r1", "title": "Pick one", "fields": [] } },
    }));
    let id = SessionID("ses_r1".into());
    let attention = || harness.tui.data.read(|state| opencode_tui::dialogs::session_list::attention(state, &id));
    harness.wait("the form never arrived", || harness.tui.data.read(|state| state.form_sessions().next().is_some()));
    assert_eq!(attention(), Some('?'));
}

#[test]
fn open_reads_the_worktrees_again_on_worktree_updated() {
    let (harness, memory) = evented();
    let reads = || memory.requests().iter().filter(|seen| seen.path == "/api/worktree").count();
    harness.app.press("ctrl+o");
    harness.wait_for("App");
    harness.wait_gone("Refreshing");
    harness.app.press("alt+down");
    harness.app.press("right");
    harness.wait_for("app-feature");
    assert_eq!(reads(), 1);
    memory.emit(&json!({
        "id": "evt_wt", "created": 1, "type": "worktree.updated", "data": { "projectID": "proj_app" },
    }));
    harness.wait("worktree.updated read nothing", || reads() == 2);
}

#[test]
fn open_and_session_list_follow_project_updated() {
    let (harness, memory) = evented();
    let rename = |name: &str| {
        memory.emit(&json!({
            "id": format!("evt_{name}"), "created": 1, "type": "project.updated",
            "data": { "id": "proj_app", "canonical": DIRECTORY, "name": name, "vcs": "git",
                      "time": { "created": 1, "updated": 3, "active": 3 }, "sandboxes": [] },
        }));
    };
    harness.app.press("ctrl+o");
    harness.wait_for("App");
    harness.wait_gone("Refreshing");
    rename("Renamed");
    harness.wait_for("Renamed");
    harness.app.press("escape");

    harness.app.press("ctrl+x");
    harness.app.press("l");
    harness.wait_for("Search sessions in Renamed");
    rename("Again");
    harness.wait_for("Search sessions in Again");
}

#[test]
fn session_list_and_open_read_the_home_location_not_the_launch_directory() {
    let kit = Kit::new(Mode::List);
    opencode_tui::features::location::navigate_home(&kit.tui, Some(opencode_store::Location::new("/tmp/other")));
    kit.clear_log();
    let launch = "/api/location?location%5Bdirectory%5D=%2Ftmp%2Fopencode%2Fapp";
    kit.open_list();
    kit.wait_gone("Loading");
    let reads = kit.dialog_reads();
    assert!(!reads.contains(&launch.to_owned()), "{reads:?}");
    assert!(
        reads.iter().any(|url| url.starts_with("/api/session?") && url.ends_with("subpath=..%2F..%2Fother")),
        "{reads:?}"
    );
    kit.app.press("escape");
    kit.clear_log();
    kit.app.press("ctrl+o");
    kit.wait_gone("Refreshing");
    let reads = kit.dialog_reads();
    assert!(!reads.contains(&launch.to_owned()), "{reads:?}");
}

#[test]
fn session_list_reads_the_scoped_list_then_all_projects_and_saves_the_scope() {
    let kit = Kit::new(Mode::List);
    kit.clear_log();
    kit.open_list();
    kit.wait_gone("Loading");
    let mut reads = kit.dialog_reads();
    reads[..2].sort();
    assert_eq!(
        reads,
        [
            "/api/location?location%5Bdirectory%5D=%2Ftmp%2Fopencode%2Fapp",
            "/api/project",
            "/api/session?limit=50&order=desc&parentID=null&archived=false&project=proj_app&subpath=",
        ],
    );

    kit.clear_log();
    kit.app.press("ctrl+a");
    kit.wait_for("Other project");
    assert_eq!(kit.dialog_reads(), ["/api/session?limit=50&order=desc&parentID=null&archived=false"]);
    let file = kit.tui.storage().unwrap().file("session-list").unwrap();
    assert!(kit.app.wait_until(WAIT, || {
        std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|value| value == json!({ "allProjects": true }))
    }));

    // The search reads once, after the debounce.
    kit.clear_log();
    kit.app.type_text("docs");
    assert!(kit.dialog_reads().is_empty(), "{:?}", kit.requests());
    kit.app.advance(Duration::from_millis(200));
    kit.wait_gone("Tue Mar 03 2026");
    assert_eq!(kit.dialog_reads(), ["/api/session?limit=50&order=desc&search=docs&parentID=null&archived=false"]);
}

#[test]
fn delete_needs_a_second_press_and_removes_the_row() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.clear_log();
    kit.app.press("ctrl+d");
    kit.wait_for("Press ctrl+d again to confirm");
    assert!(kit.mutations().is_empty(), "one press only marks the row");

    kit.app.press("down");
    kit.wait_gone("again to confirm");
    kit.app.press("up");
    kit.app.press("ctrl+d");
    kit.wait_for("again to confirm");
    kit.app.press("ctrl+d");
    kit.wait_gone("again to confirm");
    assert_eq!(kit.mutations(), [("DELETE".to_owned(), "/api/session/ses_b".to_owned(), None)]);
    assert!(kit.tui.dialogs.is_open());
}

#[test]
fn a_failed_delete_shows_a_toast_and_keeps_the_row() {
    let kit = Kit::with(Mode::List, 404);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.app.press("ctrl+d");
    kit.app.press("ctrl+d");
    kit.wait_for("Failed to delete session");
    let screen = kit.wait_for("Write docs");
    assert!(!screen.contains("again to confirm"), "{screen}");
}

#[test]
fn pin_toggles_session_json() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_for("Pinned");
    kit.app.press("ctrl+f");
    kit.wait_gone("Pinned");
    assert!(
        kit.app.wait_until(WAIT, || { kit.pins() == json!({ "pinned": [] }) }),
        "{}\n{}",
        kit.pins(),
        kit.app.text()
    );
    // Selection stays on ses_b when it leaves Pinned, so pressing ctrl+f again pins ses_b back.
    kit.app.press("ctrl+f");
    kit.wait_for("Pinned");
    assert!(kit.app.wait_until(WAIT, || { kit.pins() == json!({ "pinned": ["ses_b"] }) }));
    assert!(kit.mutations().is_empty(), "pins are local");
}

/// #71012: pins are global. A pin no page loaded is read, keeping its row and its slot outside the directory; an
/// archived pin has neither.
#[test]
fn a_pin_outside_the_loaded_page_keeps_its_row_and_slot() {
    use opencode_api::memory::{Memory, Route as MemoryRoute};
    let old = session("ses_old", Some("Old pin"), noon(3), json!({ "location": { "directory": "/elsewhere" } }));
    let archived = session(
        "ses_archived",
        Some("Archived pin"),
        noon(3),
        json!({ "time": { "created": 1, "updated": 1, "archived": 1 } }),
    );
    let memory = Memory::new(vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/project", 200, &projects()),
        MemoryRoute::json("GET", "/api/session/ses_old", 200, &json!({ "data": old })),
        MemoryRoute::json("GET", "/api/session/ses_archived", 200, &json!({ "data": archived })),
    ]);
    let home = opencode_util::temp::tempdir().unwrap();
    let paths = support::home_paths(home.path());
    std::fs::create_dir_all(&paths.state).unwrap();
    std::fs::write(paths.state.join("session.json"), r#"{"pinned":["ses_archived","ses_old"]}"#).unwrap();
    let deps = Deps {
        directory: DIRECTORY.into(),
        config: support::config(support::decode(r#"{ "tabs": { "mode": "off" }, "animations": false }"#)),
        roots: support::roots(paths, "test"),
        events: true,
        route: Route::Home,
        ..support::deps(Arc::new(memory))
    };
    let h = support::mount(100, 34, deps);
    h.app.press("ctrl+x");
    h.app.press("l");
    // Both pins are read, so the archived one would hold slot 1 if it counted.
    let archived = SessionID("ses_archived".into());
    h.wait("the archived pin was never read", || h.tui.data.read(|state| state.session(&archived).is_some()));
    let screen = h.wait_for("Old pin");
    let lines: Vec<&str> = screen.lines().map(str::trim).collect();
    let row = lines.iter().position(|line| line.contains("Old pin")).unwrap();
    assert!(lines[row - 1] == "Pinned" && lines[row].starts_with("┃ 1 Old pin"), "{screen}");
    assert!(!screen.contains("Archived pin"), "{screen}");
    h.app.press("ctrl+r");
    let screen = h.wait_for("Rename session");
    assert!(screen.contains("Old pin"), "{screen}");
}

/// `session.pinned_scope: "scoped"` makes the Pinned group follow the session-list scope, while a pin outside the
/// loaded page still keeps its row and slot in the all-projects view.
#[test]
fn scoped_pinned_setting_follows_the_session_list_scope() {
    use opencode_api::memory::{Memory, Route as MemoryRoute};
    let local = session("ses_local", Some("Local pin"), noon(3), json!({}));
    let old = session("ses_old", Some("Old pin"), noon(3), json!({ "location": { "directory": "/elsewhere" } }));
    let memory = Memory::new(vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [local], "cursor": {} })),
        MemoryRoute::json(
            "GET",
            "/api/location",
            200,
            &json!({
                "directory": DIRECTORY,
                "project": { "id": "proj_app", "directory": DIRECTORY, "canonical": DIRECTORY },
            }),
        ),
        MemoryRoute::json("GET", "/api/project", 200, &projects()),
        MemoryRoute::json("GET", "/api/session/ses_local", 200, &json!({ "data": local })),
        MemoryRoute::json("GET", "/api/session/ses_old", 200, &json!({ "data": old })),
    ]);
    let home = opencode_util::temp::tempdir().unwrap();
    let paths = support::home_paths(home.path());
    std::fs::create_dir_all(&paths.state).unwrap();
    std::fs::write(paths.state.join("session.json"), r#"{"pinned":["ses_old","ses_local"]}"#).unwrap();
    let deps = Deps {
        directory: DIRECTORY.into(),
        config: support::config(support::decode(
            r#"{ "tabs": { "mode": "off" }, "session": { "pinned_scope": "scoped" }, "animations": false }"#,
        )),
        roots: support::roots(paths, "test"),
        events: true,
        route: Route::Home,
        ..support::deps(Arc::new(memory))
    };
    let h = support::mount(100, 34, deps);
    h.app.press("ctrl+x");
    h.app.press("l");
    let old_id = SessionID("ses_old".into());
    h.wait("the scoped-out pin was never read", || h.tui.data.read(|state| state.session(&old_id).is_some()));
    let screen = h.wait_for("Local pin");
    assert!(!screen.contains("Old pin"), "{screen}");
    h.app.press("ctrl+a");
    h.wait_for("Old pin");
    h.app.press("ctrl+a");
    h.wait_gone("Old pin");
}

/// A pin that lands in the store while the list is open joins it, as TS's `sessionMap` follows the store; a new pin the
/// store lacks, as from a search result, is read (`local.tsx`'s effect follows the pins). The kit reads nothing else.
#[test]
fn a_pin_read_while_the_list_is_open_joins_it() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    let pin = |id: &str| opencode_tui::dialogs::session_list::pins::toggle(&kit.tui, &SessionID(id.into()));
    let row = |text: &str| {
        let screen = kit.wait_for(text);
        assert!(screen.lines().any(|line| line.trim().starts_with(text)), "{screen}");
    };
    // Not connected yet, so nothing reads the pin: it lands as a read would.
    pin("ses_later");
    let later = session("ses_later", Some("Later pin"), noon(2), json!({ "location": { "directory": "/elsewhere" } }));
    kit.tui.data.remember(serde_json::from_value(later).unwrap());
    row("2 Later pin");
    let connected =
        opencode_api::events::State { status: opencode_api::events::Status::Connected, attempt: 0, error: None };
    opencode_tui::features::overlays::connection_changed(&kit.tui, &connected);
    pin("ses_r1");
    row("3 Review the plan");
}

#[test]
fn rename_after_arming_delete_prefills_the_session_title() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.clear_log();
    kit.app.press("ctrl+d");
    kit.wait_for("again to confirm");
    kit.app.press("ctrl+r");
    let screen = kit.wait_for("Rename session");
    assert!(screen.contains("Write docs"), "{screen}");
    assert!(!screen.contains("again to confirm"), "{screen}");
    kit.app.press("enter");
    assert!(kit.app.wait_until(WAIT, || !kit.tui.dialogs.is_open()), "{}", kit.app.text());
    assert_eq!(
        kit.mutations(),
        [("PATCH".to_owned(), "/api/session/ses_b".to_owned(), Some(json!({ "title": "Write docs" })))]
    );
}

#[test]
fn a_running_current_session_keeps_the_current_marker_color_on_its_spinner() {
    use opencode_api::memory::{Memory, Route as MemoryRoute};
    let sessions = vec![
        session("ses_c", Some("session-C"), 3000.0, json!({})),
        session("ses_b", Some("session-B"), 2000.0, json!({})),
        session("ses_a", Some("session-A"), 1000.0, json!({})),
    ];
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json(
            "GET",
            "/api/session/active",
            200,
            &json!({ "data": { "ses_a": { "type": "running" }, "ses_b": { "type": "running" } } }),
        ),
        MemoryRoute::json("GET", "/api/project", 200, &projects()),
        MemoryRoute::json(
            "GET",
            "/api/location",
            200,
            &json!({ "directory": DIRECTORY, "project": { "id": "proj_app", "directory": DIRECTORY, "canonical": DIRECTORY } }),
        ),
    ];
    for item in &sessions {
        routes.extend(support::session_routes(item));
    }
    let deps = Deps {
        directory: DIRECTORY.into(),
        config: support::config(support::decode(r#"{ "tabs": { "mode": "off" }, "animations": false }"#)),
        events: true,
        route: support::session_route("ses_b"),
        ..support::deps(Arc::new(Memory::new(routes)))
    };
    let harness = support::mount(100, 34, deps);
    harness.app.press("ctrl+x");
    harness.app.press("l");
    harness.wait("both running sessions spin", || {
        harness.app.text().lines().filter(|line| line.contains("session-") && line.contains('⋯')).count() == 2
    });
    let capture = harness.app.render();
    let spinner_fg = |title: &str| {
        let row = capture.text().lines().position(|line| line.contains(title)).unwrap();
        let line = capture.text().lines().nth(row).unwrap().to_owned();
        let col = line[..line.find('⋯').unwrap()].chars().count();
        capture.cells[row * capture.width as usize + col].fg
    };
    let selected = harness.tui.page().surface(opencode_tui_ui::theme::Surface::Dialog).text.formfield.selected;
    assert_eq!(spinner_fg("session-B"), selected);
    assert_ne!(spinner_fg("session-A"), selected);
}

#[test]
fn rename_opens_the_prompt_and_patches_the_title() {
    let kit = Kit::new(Mode::List);
    kit.open_list();
    kit.wait_gone("Loading");
    kit.clear_log();
    kit.app.press("ctrl+r");
    kit.wait_for("Rename session");
    for _ in 0.."Write docs".len() {
        kit.app.press("backspace");
    }
    kit.app.type_text("Ship docs");
    kit.app.press("enter");
    assert!(kit.app.wait_until(WAIT, || !kit.tui.dialogs.is_open()), "{}", kit.app.text());
    assert_eq!(
        kit.mutations(),
        [("PATCH".to_owned(), "/api/session/ses_b".to_owned(), Some(json!({ "title": "Ship docs" })))]
    );
}

#[test]
fn open_dialog_reads_worktrees_and_creates_one() {
    let kit = Kit::new(Mode::Open);
    kit.app.press("ctrl+o");
    kit.wait_for("Other project");
    kit.wait_gone("Refreshing");
    kit.app.press("ctrl+o");
    kit.wait_for("Other project");

    kit.clear_log();
    for _ in 0..4 {
        kit.app.press("down");
    }
    kit.app.press("right");
    kit.wait_for("App / Worktrees");
    kit.wait_for("app-feature    ");
    // The list draws from the GET's answer and the refresh goes out after it, so wait for the fixture to see
    // the request rather than for the screen.
    let refreshed = kit.app.wait_until(WAIT, || {
        kit.requests().iter().any(|(method, url, _)| method == "POST" && url == "/api/worktree/refresh")
    });
    assert!(refreshed, "the fixture never saw the worktree refresh: {:?}", kit.requests());
    // Only the worktree requests: the prompt's catalog reads after connect are not ordered against them.
    let requests: Vec<(String, String)> = kit
        .requests()
        .into_iter()
        .filter(|(_, url, _)| url.starts_with("/api/worktree"))
        .map(|(method, url, _)| (method, url))
        .collect();
    assert_eq!(
        requests,
        [
            ("GET".to_owned(), "/api/worktree?projectID=proj_app".to_owned()),
            ("POST".to_owned(), "/api/worktree/refresh".to_owned()),
        ]
    );

    kit.app.press("left");
    kit.wait_for("Projects");
    kit.app.press("right");
    kit.wait_for("App / Worktrees");
    // The worktree refresh runs once per project.
    kit.clear_log();
    kit.app.press("ctrl+n");
    kit.wait_for("Leave blank for a random name.");
    kit.app.type_text("spike");
    kit.app.press("enter");
    assert!(kit.app.wait_until(WAIT, || !kit.tui.dialogs.is_open()), "{}", kit.app.text());
    assert_eq!(
        kit.mutations(),
        [("POST".to_owned(), "/api/worktree".to_owned(), Some(json!({ "projectID": "proj_app", "name": "spike" })))]
    );
    assert_eq!(*kit.tui.route(), Route::Home);
}

#[test]
fn open_dialog_opens_a_session() {
    let kit = Kit::new(Mode::Open);
    kit.app.press("ctrl+o");
    kit.wait_for("Other project");
    kit.app.press("down");
    kit.app.press("enter");
    assert!(kit.app.wait_until(WAIT, || { *kit.tui.route() == Route::Session { id: SessionID("ses_r2".into()) } }));
}

#[test]
fn palette_uses_cached_archived_session_and_open_matches_short_id() {
    let kit = Kit::new(Mode::List);
    let mut cached: opencode_api::generated::SessionInfo = serde_json::from_value(scoped().remove(0)).unwrap();
    cached.time.archived = Some(3.0);
    kit.tui.data.remember(cached);
    kit.clear_log();
    kit.app.press("ctrl+p");
    kit.wait_for("Search commands");
    kit.app.paste("ses_b");
    kit.wait_for("Archived session");
    assert!(kit.requests().iter().all(|(_, url, _)| url != "/api/session/ses_b"));
    kit.app.press("enter");
    assert!(kit.app.wait_until(WAIT, || *kit.tui.route() == Route::Session { id: SessionID("ses_b".into()) }));
    kit.app.press("ctrl+o");
    kit.wait_for("Projects");
    kit.app.paste("ses_12345678901234567");
    kit.wait_for("Short direct");
}
