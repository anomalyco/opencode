//! The `quiet-transcript` experiment: Quiet's live line on the app clock, `session.details`, and the levels it moves
//! one step.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use opencode_api::generated::{SessionID, V2Event};
use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_store::SessionStatus;
use opencode_tui::Deps;
use opencode_tui::dialogs::settings;
use opentui::keymap::RunResult;
use serde_json::json;

const SESSION: &str = "ses_a";

/// A reply that wrote more than a screen, read a file and runs a command.
fn routes() -> Vec<MemoryRoute> {
    let text: Vec<String> =
        (1..=40).map(|n| format!("Paragraph {n}.")).chain(["Checking the parser.".into()]).collect();
    // Newest first, as the server pages them.
    let messages = json!([
        {
            "id": "msg_2", "type": "assistant", "agent": "build",
            "model": { "providerID": "provider", "id": "model" }, "time": { "created": 1500 },
            "content": [
                { "type": "text", "text": text.join("\n\n") },
                { "type": "tool", "id": "c1", "name": "read", "time": { "created": 1500, "ran": 1500 },
                  "state": { "status": "completed", "input": { "path": "/project/src/a.rs" }, "content": [] } },
                { "type": "tool", "id": "c2", "name": "shell", "time": { "created": 1500, "ran": 1500 },
                  "state": { "status": "running", "input": { "command": "npm test" }, "metadata": {} } },
            ],
        },
        { "id": "msg_1", "type": "user", "text": "Run the tests", "time": { "created": 1000 } },
    ]);
    let session = support::merge(support::test_session(SESSION, "Fix the parser"), json!({ "agent": "build" }));
    let mut routes: Vec<MemoryRoute> = support::session_routes(&session)
        .into_iter()
        .filter(|route| route.path != "/api/session/ses_a/message")
        .collect();
    routes.extend([
        MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &json!({ "data": messages, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/experimental/migration/v1", 200, &json!({ "status": "completed" })),
    ]);
    routes
}

/// Mounts the running session at `verbosity`, with the experiment `quiet`, on a clock that moves only as the test
/// advances it.
fn mount(quiet: bool, verbosity: &str) -> support::Harness {
    let config = json!({
        "animations": false,
        "tabs": { "enabled": false },
        "session": { "sidebar": "hide", "verbosity": verbosity },
        "experimental": { "quiet-transcript": quiet },
    });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Memory::new(routes())))
    };
    let h = support::mount_still(100, 30, deps);
    h.tui.data.set_status(&SessionID(SESSION.into()), SessionStatus::Running);
    h.tui.navigate(support::session_route(SESSION));
    h.wait_for("Checking the parser.");
    h
}

/// A background shell of the session starts where it ran before it moved.
fn shell_started(h: &support::Harness) {
    let shell = json!({
        "id": "sh_1", "status": "running", "command": "make watch", "cwd": "/elsewhere", "shell": "/bin/sh",
        "file": "/tmp/sh_1.log", "pid": 7, "metadata": { "sessionID": SESSION }, "time": { "started": 1 },
    });
    let started = json!({
        "id": "evt_shell", "created": 1, "type": "shell.created", "location": support::location("/elsewhere"),
        "data": { "info": shell },
    });
    h.tui.data.apply(vec![serde_json::from_value::<V2Event>(started).unwrap()]);
}

fn verbosity(h: &support::Harness, verbosity: &str) {
    let value = json!(verbosity);
    settings::update(&h.tui, move |draft| settings::set_path(draft, &["session", "verbosity"], value.clone()));
    h.app.advance(Duration::from_millis(1));
}

fn status(h: &support::Harness, status: SessionStatus) {
    h.tui.data.set_status(&SessionID(SESSION.into()), status);
    h.app.advance(Duration::from_millis(1));
}

/// The screen at the experiment's `on` and `verbosity`, once every read the app started has ended and drawn.
fn screen(on: bool, verbosity: &str) -> String {
    let h = mount(on, verbosity);
    let tasks = h.app.runtime().metrics();
    h.wait("the app to rest", || {
        h.app.render();
        tasks.num_alive_tasks() == 0 && !h.app.needs_frame()
    });
    h.app.text()
}

#[test]
fn quiet_shows_its_line_at_once_settles_its_end_and_gives_way_to_a_request() {
    let h = mount(true, "low");
    let screen = h.wait_for("Running command");
    assert!(!screen.contains("npm test") && !screen.contains("a.rs"), "the work hides:\n{screen}");

    // The reply rests: the live line holds 400 ms, then the closing line takes its row.
    status(&h, SessionStatus::Idle);
    h.app.advance(Duration::from_millis(300));
    assert!(h.app.text().contains("Running command"), "{}", h.app.text());
    h.app.advance(Duration::from_millis(150));
    let screen = h.app.text();
    assert!(screen.contains("Worked") && !screen.contains("Running command"), "{screen}");

    // The live line comes back at once, and a permission request takes it away at once.
    status(&h, SessionStatus::Running);
    assert!(h.app.text().contains("Running command"), "{}", h.app.text());
    let asked = json!({
        "id": "evt_perm", "created": 10, "type": "permission.asked",
        "data": { "id": "perm_1", "sessionID": SESSION, "action": "shell", "resources": ["ls"], "save": [] },
    });
    h.tui.data.apply(vec![serde_json::from_value::<V2Event>(asked).unwrap()]);
    h.app.advance(Duration::from_millis(1));
    assert!(!h.app.text().contains("Running command"), "{}", h.app.text());
}

#[test]
fn details_shows_and_folds_the_work_and_is_bound_only_with_the_experiment() {
    let h = mount(true, "low");
    h.wait_for("Running command");
    h.leader("d");
    h.wait_for("npm test");
    h.leader("d");
    h.wait_gone("npm test");

    let off = mount(false, "low");
    assert_eq!(off.tui.keymap.dispatch("session.details", None), RunResult::NotFound);
    assert!(!off.app.text().contains("Running command"), "{}", off.app.text());
}

/// With the experiment on, Medium folds as Low does without it, and High as Medium.
#[test]
fn medium_and_high_fold_as_the_level_below_them() {
    assert_eq!(screen(true, "medium"), screen(false, "low"));
    assert_eq!(screen(true, "high"), screen(false, "medium"));
}

/// While the reader has Quiet's live line in view, it counts the background work and the footer's pill does not; once
/// they scroll it away, the pill counts it alone. The hint below the rows keeps the line in view a line up. The shell
/// runs where the session ran before it moved.
#[test]
fn the_live_line_and_the_pill_never_count_the_work_together() {
    let h = mount(true, "low");
    shell_started(&h);
    // A change to the live line shows once it held 400 ms.
    h.app.advance(Duration::from_millis(1));
    h.app.advance(Duration::from_millis(400));
    let counted = |h: &support::Harness| h.app.text().matches("1 shell").count();
    h.wait_for("Running command · 1 shell");
    h.wait_for("to move running work to the background");
    assert_eq!(counted(&h), 1, "{}", h.app.text());
    h.dispatch("session.line.up");
    assert!(h.app.text().contains("Running command · 1 shell") && counted(&h) == 1, "{}", h.app.text());
    h.dispatch("session.page.up");
    h.wait_for("1 shell");
    assert!(!h.app.text().contains("Running command") && counted(&h) == 1, "{}", h.app.text());
    h.dispatch("session.last");
    h.wait_for("Running command · 1 shell");
    assert_eq!(counted(&h), 1, "{}", h.app.text());
}

/// Work that began while another verbosity showed is on Quiet's live line as soon as Quiet comes back.
#[test]
fn quiet_reads_the_work_again_as_it_comes_back() {
    let h = mount(true, "low");
    h.wait_for("Running command");
    verbosity(&h, "medium");
    shell_started(&h);
    verbosity(&h, "low");
    h.wait_for("Running command · 1 shell");
}
