//! The `quiet-transcript` experiment: Quiet's live line on the app clock, `session.details`, and the levels it moves
//! one step.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use opencode_api::generated::{SessionID, V2Event};
use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_store::SessionStatus;
use opencode_tui::Deps;
use opentui::keymap::RunResult;
use serde_json::json;

const SESSION: &str = "ses_a";

/// A reply that wrote, read a file and runs a command.
fn routes() -> Vec<MemoryRoute> {
    // Newest first, as the server pages them.
    let messages = json!([
        {
            "id": "msg_2", "type": "assistant", "agent": "build",
            "model": { "providerID": "provider", "id": "model" }, "time": { "created": 1500 },
            "content": [
                { "type": "text", "text": "Checking the parser." },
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
