//! Drive terminal-environment uploads through the root command's TUI arguments.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use opencode_api::generated::{SessionID, V2Event};
use opencode_api::memory::{Logged, Memory, Route as MemoryRoute};
use opencode_tui::{Args, Deps, Route};
use opentui::testing::TestApp;
use serde_json::{Value, json};

const DIRECTORY: &str = "/project";

fn routes() -> Vec<MemoryRoute> {
    let location =
        json!({ "directory": DIRECTORY, "project": { "id": "proj", "directory": DIRECTORY, "canonical": DIRECTORY } });
    let list = |data: Value| json!({ "location": location, "data": data });
    let agent = support::agent("build", "primary", false);
    let model = support::model("demo", "model", "Demo Model");
    let inbox = |id: &str| {
        json!({ "data": {
            "id": "msg_p", "sessionID": id, "time": { "created": 3 }, "type": "user",
            "payload": { "text": "hello" }, "delivery": "steer",
        } })
    };
    vec![
        MemoryRoute::json("GET", "/api/location", 200, &location),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/agent", 200, &list(json!([agent]))),
        MemoryRoute::json("GET", "/api/model", 200, &list(json!([model]))),
        MemoryRoute::json("POST", "/api/session", 200, &json!({ "data": session("ses_new") })),
        MemoryRoute::json("GET", "/api/session/ses_new", 200, &json!({ "data": session("ses_new") })),
        MemoryRoute::json("GET", "/api/session/ses_b", 200, &json!({ "data": session("ses_b") })),
        MemoryRoute::json("GET", "/api/session/:id/message", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/:id/inbox", 200, &json!({ "data": [] })),
        MemoryRoute::body("PUT", "/api/session/:id/environment", 204, None, ""),
        MemoryRoute::body("POST", "/api/session/:id/agent", 204, None, ""),
        MemoryRoute::body("POST", "/api/session/:id/model", 204, None, ""),
        MemoryRoute::json("POST", "/api/session/ses_new/prompt", 200, &inbox("ses_new")),
    ]
}

fn session(id: &str) -> Value {
    json!({
        "id": id, "title": "", "projectID": "proj", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": 1, "updated": 1 },
        "location": { "directory": DIRECTORY },
    })
}

fn environment() -> IndexMap<String, String> {
    IndexMap::from([("TERM_PROGRAM".to_owned(), "parity".to_owned())])
}

fn mount(app: &TestApp, memory: &Memory, route: Route, args: Args) -> std::rc::Rc<opencode_tui::Tui> {
    opencode_tui::mount_with(app, Deps { route, events: true, ..support::deps(Arc::new(memory.clone())) }, args)
}

fn writes(memory: &Memory) -> Vec<String> {
    memory
        .requests()
        .iter()
        .filter(|logged| logged.method != "GET")
        .map(|logged| format!("{} {}", logged.method, logged.path))
        .collect()
}

fn find<'a>(log: &'a [Logged], method: &str, path: &str) -> Option<&'a Logged> {
    log.iter().find(|logged| logged.method == method && logged.path == path)
}

#[test]
fn a_new_session_gets_the_environment_before_its_first_prompt() {
    let app = TestApp::new(100, 30);
    let memory = Memory::new(routes());
    let tui = mount(
        &app,
        &memory,
        Route::Home,
        Args {
            prompt: Some("hello".into()),
            new_session_id: Some(SessionID("ses_new".into())),
            local: true,
            environment: Some(environment()),
            ..Args::default()
        },
    );
    let sent =
        app.wait_until(support::WAIT, || writes(&memory).contains(&"POST /api/session/ses_new/prompt".to_owned()));
    assert!(sent, "no prompt: {:?}", writes(&memory));
    let writes = writes(&memory);
    let position = |write: &str| writes.iter().position(|sent| sent == write);
    let (create, upload, prompt) = (
        position("POST /api/session"),
        position("PUT /api/session/ses_new/environment"),
        position("POST /api/session/ses_new/prompt"),
    );
    assert!(create < upload && upload < prompt, "{writes:?}");
    let log = memory.requests();
    let body = find(&log, "PUT", "/api/session/ses_new/environment").and_then(|logged| logged.body.clone());
    assert_eq!(body, Some(json!({ "variables": { "TERM_PROGRAM": "parity" } })));
    drop(tui);
}

#[test]
fn an_opened_session_gets_the_environment_only_on_a_local_server() {
    for (environment, uploads) in [(Some(environment()), true), (None, false)] {
        let app = TestApp::new(100, 30);
        let memory = Memory::new(routes());
        let tui = mount(
            &app,
            &memory,
            support::session_route("ses_b"),
            Args { local: environment.is_some(), environment, ..Args::default() },
        );
        let uploaded = app.wait_until(Duration::from_secs(if uploads { 5 } else { 1 }), || {
            find(&memory.requests(), "PUT", "/api/session/ses_b/environment").is_some()
        });
        assert_eq!(uploaded, uploads, "{:?}", writes(&memory));
        drop(tui);
    }
}

/// Trigger the upload on connected status; an earlier event alone does not suffice.
#[test]
fn the_environment_is_uploaded_when_the_status_follows_server_connected() {
    let app = TestApp::new(100, 30);
    let memory = Memory::new(routes());
    let tui = opencode_tui::mount_with(
        &app,
        Deps { route: support::session_route("ses_b"), events: false, ..support::deps(Arc::new(memory.clone())) },
        Args { local: true, environment: Some(environment()), ..Args::default() },
    );
    let upload = || find(&memory.requests(), "PUT", "/api/session/ses_b/environment").is_some();
    assert!(app.wait_until(support::WAIT, || find(&memory.requests(), "GET", "/api/session/ses_b").is_some()));
    let connected =
        serde_json::from_value::<V2Event>(json!({ "id": "evt_c", "type": "server.connected", "data": {} })).unwrap();
    tui.data.apply(vec![connected]);
    assert!(!app.wait_until(Duration::from_millis(300), upload), "{:?}", writes(&memory));
    let state =
        opencode_api::events::State { status: opencode_api::events::Status::Connected, attempt: 0, error: None };
    opencode_tui::features::overlays::connection_changed(&tui, &state);
    assert!(app.wait_until(support::WAIT, upload), "{:?}", writes(&memory));
    drop(tui);
}

#[test]
fn a_startup_prompt_sent_to_session_is_not_resubmitted_by_a_later_home_view() {
    let app = TestApp::new(100, 30);
    let mut routes = routes();
    routes.push(MemoryRoute::json(
        "POST",
        "/api/session/ses_b/prompt",
        200,
        &json!({ "data": {
            "id": "msg_b", "sessionID": "ses_b", "time": { "created": 4 }, "type": "user",
            "payload": { "text": "STARTUP_ONCE" }, "delivery": "steer",
        } }),
    ));
    let memory = Memory::new(routes);
    let tui = mount(
        &app,
        &memory,
        support::session_route("ses_b"),
        Args { session: Some(SessionID("ses_b".into())), prompt: Some("STARTUP_ONCE".into()), ..Args::default() },
    );
    let prompts = || {
        memory
            .requests()
            .into_iter()
            .filter(|logged| logged.method == "POST" && logged.path.ends_with("/prompt"))
            .map(|logged| {
                let id = logged.path.split('/').nth(3).unwrap_or_default().to_owned();
                let text = logged.body.as_ref().and_then(|body| body["text"].as_str()).unwrap_or_default().to_owned();
                (id, text)
            })
            .collect::<Vec<_>>()
    };
    assert!(app.wait_until(support::WAIT, || prompts().len() == 1), "{:?}", prompts());
    assert_eq!(prompts(), [("ses_b".to_owned(), "STARTUP_ONCE".to_owned())]);

    tui.navigate(Route::Home);
    assert!(
        app.wait_until(support::WAIT, || app.text().contains("Demo Model") && !app.text().contains("STARTUP_ONCE"))
    );
    app.type_text("NEXT_PROMPT");
    app.press("return");
    assert!(app.wait_until(support::WAIT, || prompts().len() == 2), "{:?}", prompts());
    assert_eq!(prompts()[1].1, "NEXT_PROMPT");
    assert_ne!(prompts()[1].0, "ses_b");
    drop(tui);
}

#[test]
fn a_home_startup_prompt_is_submitted_once_and_not_refilled_by_a_later_home_view() {
    let app = TestApp::new(100, 30);
    let memory = Memory::new(routes());
    let tui = mount(&app, &memory, Route::Home, Args { prompt: Some("HOME_ONCE".into()), ..Args::default() });
    let texts = || {
        memory
            .requests()
            .into_iter()
            .filter(|logged| logged.method == "POST" && logged.path.ends_with("/prompt"))
            .map(|logged| logged.body.as_ref().and_then(|body| body["text"].as_str()).unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(app.wait_until(support::WAIT, || texts().len() == 1), "{:?}", texts());
    assert_eq!(texts(), ["HOME_ONCE"]);

    tui.navigate(Route::Home);
    assert!(app.wait_until(support::WAIT, || app.text().contains("Demo Model") && !app.text().contains("HOME_ONCE")));
    app.type_text("NEXT_PROMPT");
    app.press("return");
    assert!(app.wait_until(support::WAIT, || texts().len() == 2), "{:?}", texts());
    assert_eq!(texts(), ["HOME_ONCE", "NEXT_PROMPT"]);
    drop(tui);
}

#[cfg(feature = "ts")]
#[test]
fn startup_waits_for_plugin_instructions_and_the_first_command_sees_creation() {
    use opencode_tui::plugins::host::{External, external_with};

    let Some(config) = crate::plugin_pipe::config() else { return };
    let root = opencode_util::temp::tempdir().unwrap();
    let config_dir = root.path().join("config");
    let plugin = config_dir.join("plugins/pane");
    std::fs::create_dir_all(&plugin).unwrap();
    let log = root.path().join("creating");
    std::fs::write(
        plugin.join("tui.ts"),
        r#"import { appendFileSync } from "node:fs"
        export default { id: "example.pane", async setup(ctx) {
          await ctx.data.session.sync("ses_b")
          ctx.experimental.session.instructions.contribute([{ key: "pane", value: 2 }])
          ctx.keymap.layer(() => ({ mode: "global", commands: [{ id: "pane.check", run() {
            const id = ctx.ui.router.current().sessionID
            appendFileSync(LOG, `${id} ${ctx.data.session.creating(id)}\n`)
          } }] }))
        } }"#
            .replace("LOG", &json!(log).to_string()),
    )
    .unwrap();
    let bad = config_dir.join("plugins/bad");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(
        bad.join("tui.ts"),
        r#"export default { id: "example.bad", setup(ctx) {
          ctx.experimental.session.instructions.contribute([{ key: "acme/pane", value: 1 }])
        } }"#,
    )
    .unwrap();
    let mut routes = routes();
    routes.insert(0, MemoryRoute::json("POST", "/api/session", 200, &json!({ "data": session("ses_new") })).held());
    let memory = Memory::new(routes);
    let app = TestApp::new(100, 30);
    let args =
        Args { prompt: Some("hello".into()), new_session_id: Some(SessionID("ses_new".into())), ..Args::default() };
    let tui = mount(&app, &memory, Route::Home, args);
    external_with(&tui, External { config_dir, cwd: root.path().to_path_buf() }, Some(config));
    let scripts = tui.plugins.scripts.borrow().clone().unwrap();
    scripts.hold_answers(true);
    assert!(app.wait_until(support::WAIT, || tui.local.catalog_ready() && !scripts.held_types().is_empty()));
    assert!(find(&memory.requests(), "POST", "/api/session").is_none());
    scripts.hold_answers(false);
    assert!(app.wait_until(support::WAIT, || find(&memory.requests(), "POST", "/api/session").is_some()));
    let requests = memory.requests();
    let body = find(&requests, "POST", "/api/session").unwrap().body.as_ref().unwrap();
    assert_eq!(body["experimental"]["instructionEntries"], json!([{ "key": "pane", "value": 2 }]));
    assert!(tui.plugins.entries().iter().any(|entry| {
        matches!(&entry.status, opencode_plugin::Status::Failed(error) if error.contains("Instruction entry key"))
    }));
    tui.keymap.dispatch("pane.check", None);
    assert!(app.wait_until(support::WAIT, || std::fs::read_to_string(&log).is_ok_and(|s| s == "ses_new true\n")));
    memory.release("/api/session");
    assert!(
        app.wait_until(support::WAIT, || find(&memory.requests(), "POST", "/api/session/ses_new/prompt").is_some())
    );
    tui.keymap.dispatch("pane.check", None);
    assert!(app.wait_until(support::WAIT, || {
        std::fs::read_to_string(&log).is_ok_and(|s| s == "ses_new true\nses_new false\n")
    }));
    assert_eq!(writes(&memory).iter().filter(|write| *write == "POST /api/session").count(), 1);
}

/// `--continue --prompt` with no session to continue, or a failed lookup, lands home with the prompt's text unsent
/// (`finishStartup`, continue-startup.test.tsx): no session is created and nothing is sent. An explicit `--session`
/// wins over `--continue`, and the prompt goes to that session.
#[test]
fn continue_finds_no_session_or_yields_to_session_and_keeps_the_startup_prompt() {
    let failed = MemoryRoute::json("GET", "/api/session", 500, &json!({ "message": "list failed" }));
    let failing: Vec<_> = std::iter::once(failed).chain(routes()).collect();
    for routes in [routes(), failing] {
        let app = TestApp::new(100, 30);
        let memory = Memory::new(routes);
        let deps =
            Deps { route: Route::Home, continue_: true, events: true, ..support::deps(Arc::new(memory.clone())) };
        let tui = opencode_tui::mount_with(&app, deps, Args { prompt: Some("hello".into()), ..Args::default() });
        assert!(app.wait_until(support::WAIT, || app.text().contains("Demo Model") && app.text().contains("hello")));
        // Typing lands after it in the composer: the text was neither sent nor cleared.
        app.type_text("!");
        assert!(app.wait_until(support::WAIT, || app.text().contains("hello!")), "{}", app.text());
        assert_eq!(writes(&memory), Vec::<String>::new());
        drop(tui);
    }
    let mut routes = routes();
    routes.push(MemoryRoute::json("POST", "/api/session/ses_b/prompt", 200, &json!({ "data": session("ses_b") })));
    let app = TestApp::new(100, 30);
    let memory = Memory::new(routes);
    let deps = Deps {
        route: support::session_route("ses_b"),
        continue_: true,
        events: true,
        ..support::deps(Arc::new(memory.clone()))
    };
    let session = Some(SessionID("ses_b".into()));
    let tui = opencode_tui::mount_with(&app, deps, Args { session, prompt: Some("hello".into()), ..Args::default() });
    let sent = || writes(&memory).contains(&"POST /api/session/ses_b/prompt".to_owned());
    assert!(app.wait_until(support::WAIT, sent), "{:?}", writes(&memory));
    assert!(!writes(&memory).contains(&"POST /api/session".to_owned()), "{:?}", writes(&memory));
    drop(tui);
}

/// `--continue` mounts no route until it resolves, so the first one (`OPENCODE_ROUTE`) is never read, and with nothing
/// to continue it ends home.
#[test]
fn continue_reads_no_first_route_and_ends_home() {
    let app = TestApp::new(100, 30);
    let memory = Memory::new(routes());
    let route = support::session_route("ses_missing");
    let deps = Deps { route, continue_: true, events: true, ..support::deps(Arc::new(memory.clone())) };
    let tui = opencode_tui::mount_with(&app, deps, Args::default());
    assert!(app.wait_until(support::WAIT, || *tui.route() == Route::Home && app.text().contains("Demo Model")));
    let read = memory.requests().into_iter().any(|logged| logged.path.contains("ses_missing"));
    assert!(!read, "{:?}", memory.requests().iter().map(|logged| logged.path.clone()).collect::<Vec<_>>());
}
