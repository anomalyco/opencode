//! Animation and idle-frame behavior on the app clock.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use opencode_api::generated::SessionID;
use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_store::SessionStatus;
use opencode_tui::Deps;
use opencode_tui::dialogs::settings;
use opencode_tui_ui::motion::{SPINNER_FRAMES, SPINNER_INTERVAL};
use opentui::prelude::Color;
use serde_json::{Value, json};

fn session(id: &str, parent: Option<&str>, title: &str) -> Value {
    support::merge(support::test_session(id, title), json!({ "parentID": parent, "agent": "build" }))
}

fn tool(id: &str, name: &str, input: Value, metadata: Value) -> Value {
    json!({
        "type": "tool", "id": id, "name": name, "time": { "created": 1500, "ran": 1500 },
        "state": { "status": "running", "input": input, "metadata": metadata },
    })
}

fn routes() -> Vec<MemoryRoute> {
    // Newest first, as the server pages them.
    let messages = json!([
        {
            "id": "msg_2", "type": "assistant", "agent": "build",
            "model": { "providerID": "provider", "id": "model" }, "time": { "created": 1500 },
            "content": [
                tool("c1", "read", json!({ "path": "/project/src/a.rs" }), json!({})),
                tool("c2", "task", json!({ "description": "Survey the views", "subagent_type": "explore" }),
                    json!({ "sessionID": "ses_child" })),
                tool("c3", "shell", json!({ "command": "npm test" }), json!({})),
            ],
        },
        { "id": "msg_1", "type": "user", "text": "Run the tools", "time": { "created": 1000 } },
    ]);
    let mut routes: Vec<MemoryRoute> = [session("ses_a", None, "Fix the parser"), session("ses_b", None, "Write docs")]
        .iter()
        .flat_map(support::session_routes)
        .filter(|route| route.path != "/api/session/ses_a/message")
        .collect();
    routes.extend([
        MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &json!({ "data": messages, "cursor": {} })),
        MemoryRoute::json(
            "GET",
            "/api/session/ses_child",
            200,
            &json!({ "data": session("ses_child", Some("ses_a"), "Child") }),
        ),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/experimental/migration/v1", 200, &json!({ "status": "completed" })),
    ]);
    routes
}

fn mount(layout: &str, animations: bool) -> support::Harness {
    mount_with(json!({ "layout": layout }), animations, &["ses_a", "ses_b"])
}

/// Mounts `ses_a` with the sessions `running`. Frames are counted here, so nothing may cost one by the real clock: the
/// plugin monitor's clock stands still, as a frame whose plugin calls take over 1 ms wants one more, and there is no
/// event connection, so every task the app starts ends ([`rest`]).
fn mount_with(tabs: Value, animations: bool, running: &[&str]) -> support::Harness {
    let config = json!({
        "animations": animations,
        "tabs": tabs,
        "session": { "sidebar": "hide", "verbosity": "medium" },
    });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Memory::new(routes())))
    };
    let h = support::mount_still(120, 30, deps);
    for id in running {
        h.tui.data.set_status(&SessionID((*id).into()), SessionStatus::Running);
    }
    if tabs["enabled"] != false {
        h.tui.navigate(support::session_route("ses_b"));
        h.wait_for("Write docs");
    }
    h.tui.navigate(support::session_route("ses_a"));
    h.wait_for("Survey the views");
    h.wait_for("npm test");
    h.wait_for("esc interrupt");
    h
}

/// Detect an advancing spinner; a busy tab also shows its first glyph when animation is off.
fn moving(screen: &str) -> bool {
    screen.chars().any(|c| ('⠀'..='⣿').contains(&c) && c != '⠋')
}

/// Renders, then lets `span` pass in steps, counting the steps after which the app wanted another frame.
fn frames(h: &support::Harness, span: Duration) -> usize {
    h.app.render();
    let step = Duration::from_millis(40);
    (0..span.as_millis() / step.as_millis())
        .filter(|_| {
            h.app.advance(step);
            let wants = h.app.needs_frame();
            h.app.render();
            wants
        })
        .count()
}

/// Waits until every task the app started has ended, so each has handed this thread what it had, and a frame has drawn
/// that and left nothing to draw. The server's in-flight count is not enough: it drops before the hand-over.
fn rest(h: &support::Harness) {
    let tasks = h.app.runtime().metrics();
    h.wait("the app to rest", || {
        if tasks.num_alive_tasks() != 0 {
            return false;
        }
        h.app.render();
        tasks.num_alive_tasks() == 0 && !h.app.needs_frame()
    });
}

/// Drain startup reads and the timers they set before measuring idle frames.
fn settle(h: &support::Harness) {
    rest(h);
    frames(h, Duration::from_secs(2));
    rest(h);
}

/// The glyph before the running shell's command.
fn shell_glyph(h: &support::Harness) -> char {
    let screen = h.app.text();
    let line = screen.lines().find(|line| line.contains(" npm test")).unwrap_or_else(|| panic!("{screen}"));
    line.trim_start_matches([' ', '┃']).chars().next().unwrap()
}

/// Every cell's background, which only the tab pulse moves here.
fn backgrounds(h: &support::Harness) -> Vec<Color> {
    let capture = h.app.render();
    (0..30).flat_map(|y| (0..120).map(move |x| (x, y))).map(|(x, y)| capture.cell(x, y).unwrap().bg).collect()
}

#[test]
fn off_draws_still_glyphs_and_asks_for_no_frames() {
    for layout in ["horizontal", "vertical"] {
        let h = mount(layout, false);
        let screen = h.app.text();
        assert!(screen.contains("⋯ npm test"), "{layout}:\n{screen}");
        assert!(screen.contains("⋯ Explore Subagent — Survey the views"), "{layout}:\n{screen}");
        assert!(screen.contains("⠋ Fix the parser") && screen.contains("⠋ Write docs"), "{layout}:\n{screen}");
        assert!(screen.contains("[⋯] esc interrupt"), "{layout}:\n{screen}");
        assert!(!moving(&screen), "{layout}: a spinner frame shows:\n{screen}");
        settle(&h);
        let still = backgrounds(&h);
        assert_eq!(frames(&h, Duration::from_secs(3)), 0, "{layout}: frames with animations off");
        assert_eq!(h.app.text(), screen);
        assert!(backgrounds(&h) == still, "{layout}: the tab pulse moved");
    }
}

#[test]
fn turning_animations_off_and_on_takes_effect_at_once() {
    for layout in ["horizontal", "vertical"] {
        let h = mount(layout, true);
        let before = backgrounds(&h);
        assert!(frames(&h, Duration::from_secs(1)) > 0, "{layout}: no frames with animations on");
        assert!(backgrounds(&h) != before, "{layout}: the tab pulse did not move");

        h.dispatch("app.toggle.animations");
        assert_eq!(h.tui.settings.info().animations, Some(false));
        h.app.render();
        let screen = h.app.text();
        assert!(screen.contains("⋯ npm test"), "{layout}:\n{screen}");
        assert!(screen.contains("⋯ Explore Subagent — Survey the views"), "{layout}:\n{screen}");
        assert!(!moving(&screen), "{layout}: a spinner frame shows:\n{screen}");
        settle(&h);
        assert_eq!(frames(&h, Duration::from_secs(3)), 0, "{layout}: frames after turning animations off");

        settings::update(&h.tui, |draft| settings::set_path(draft, &["animations"], json!(true)));
        assert!(frames(&h, Duration::from_millis(200)) > 0, "{layout}: no frames after turning animations on");
        let first = SPINNER_FRAMES.iter().position(|frame| frame.starts_with(shell_glyph(&h))).unwrap();
        for step in 1..=10 {
            h.app.advance(SPINNER_INTERVAL);
            let expected = SPINNER_FRAMES[(first + step) % SPINNER_FRAMES.len()];
            assert_eq!(shell_glyph(&h).to_string(), expected, "{layout}: step {step}");
        }
        let before = backgrounds(&h);
        frames(&h, Duration::from_millis(400));
        assert!(backgrounds(&h) != before, "{layout}: the tab pulse did not resume");
    }
}

// A spinner out of sight costs no frames and no wakeups, after at most two. `TestApp::idle` sleeps as `App::run`
// does. Tabs are off: a busy tab's indicator animates by design (`tabs.rs`). Only `ses_a` runs, so `ses_b` shows
// no spinner. The devtools sampler wakes the app every 2 s whatever shows, without a frame, and leaving a session
// frees its rows, which wakes it once more for the release (`features/release.rs`).
#[test]
fn a_spinner_out_of_sight_costs_no_frames_and_no_wakeups() {
    for case in ["another session", "animations off", "a dialog beside it"] {
        let h = mount_with(json!({ "enabled": false }), true, &["ses_a"]);
        settle(&h);
        // The footer asks the terminal for its cell size for three seconds.
        h.app.advance(Duration::from_secs(3));
        let shown = h.app.idle(Duration::from_secs(1));
        assert!((25..=26).contains(&shown.frames) && shown.wakeups <= shown.frames + 1, "{case}: shown {shown:?}");
        match case {
            "another session" => {
                h.tui.navigate(support::session_route("ses_b"));
                h.wait_gone("npm test");
                rest(&h);
            }
            "animations off" => h.dispatch("app.toggle.animations"),
            _ => h.dispatch("command.palette.show"),
        }
        let hiding = h.app.idle(Duration::from_secs(1));
        let hidden = h.app.idle(Duration::from_secs(4));
        if case == "a dialog beside it" {
            assert!(h.app.text().contains(" npm test"), "{case}:\n{}", h.app.text());
            assert!((100..=104).contains(&hidden.frames), "{case}: {hidden:?}");
            continue;
        }
        assert!(hiding.frames <= 2 && hiding.wakeups <= 3, "{case}: hiding {hiding:?}");
        let release = u64::from(case == "another session");
        assert!(hidden.frames == 0 && hidden.wakeups <= 2 + release, "{case}: hidden {hidden:?}");
    }
}
