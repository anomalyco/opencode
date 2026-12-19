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
use serde_json::{Value, json};

const SESSION: &str = "ses_a";

/// A reply that wrote more than a screen, read a file and runs a command, newest first as the server pages them.
fn reply() -> Value {
    let text: Vec<String> =
        (1..=40).map(|n| format!("Paragraph {n}.")).chain(["Checking the parser.".into()]).collect();
    json!([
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
    ])
}

/// `count` turns of `Question n` and `Answer n.`, each answered after `reads(n)` reads, newest first.
fn turns(count: usize, reads: impl Fn(usize) -> usize) -> Value {
    let read = |turn: usize, n: usize| {
        json!({
            "type": "tool", "id": format!("call_{turn}_{n}"), "name": "read",
            "time": { "created": 1500, "ran": 1500, "completed": 1501 },
            "state": { "status": "completed", "input": { "path": format!("/project/t{turn}/f{n}.rs") }, "content": [] },
        })
    };
    let mut messages = Vec::new();
    for turn in 1..=count {
        let at = 1000 * turn;
        messages.push(json!({
            "id": format!("msg_{turn:02}_u"), "type": "user", "text": format!("Question {turn}"),
            "time": { "created": at },
        }));
        let mut content: Vec<Value> = (0..reads(turn)).map(|n| read(turn, n)).collect();
        content.push(json!({ "type": "text", "text": format!("Answer {turn}.") }));
        messages.push(json!({
            "id": format!("msg_{turn:02}_a"), "type": "assistant", "agent": "build",
            "model": { "providerID": "provider", "id": "model" },
            "time": { "created": at + 1, "completed": at + 2 }, "finish": "stop", "content": content,
        }));
    }
    messages.reverse();
    Value::from(messages)
}

fn routes(messages: Value) -> Vec<MemoryRoute> {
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
    mount_with(quiet, verbosity, reply(), "Checking the parser.")
}

/// [`mount`] of `messages`, once `ready` shows.
fn mount_with(quiet: bool, verbosity: &str, messages: Value, ready: &str) -> support::Harness {
    let config = json!({
        "animations": false,
        "tabs": { "enabled": false },
        "session": { "sidebar": "hide", "verbosity": verbosity },
        "experimental": { "quiet-transcript": quiet },
    });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Memory::new(routes(messages))))
    };
    let h = support::mount_still(100, 30, deps);
    h.tui.data.set_status(&SessionID(SESSION.into()), SessionStatus::Running);
    h.tui.navigate(support::session_route(SESSION));
    h.wait_for(ready);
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

    // The reply rests: the live line holds 400 ms, then goes with its row, and nothing takes its place.
    status(&h, SessionStatus::Idle);
    h.app.advance(Duration::from_millis(300));
    assert!(h.app.text().contains("Running command"), "{}", h.app.text());
    h.app.advance(Duration::from_millis(150));
    let screen = h.app.text();
    assert!(!screen.contains("Running command") && !screen.contains("Worked"), "{screen}");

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

/// The row of `text` on the screen.
fn row(h: &support::Harness, text: &str) -> Option<u16> {
    h.app.text().lines().position(|line| line.contains(text)).map(|row| row as u16)
}

/// `<leader>d` keeps the prompt that message navigation put at the view's top there, though navigation ends.
#[test]
fn details_keeps_the_prompt_navigation_put_on_top() {
    let h = mount_with(true, "low", turns(2, |turn| if turn == 2 { 30 } else { 0 }), "Answer 2.");
    h.dispatch("session.messages_last_user");
    h.wait("the last prompt on top", || row(&h, "Question 2").is_some_and(|row| row <= 3));
    h.leader("d");
    h.wait_for("t2/f0.rs");
    assert!(row(&h, "Question 2").is_some_and(|row| row <= 3), "{}", h.app.text());
}

/// Folding Quiet's work with only a group in view keeps the prompt above it on its line, and the rows around it.
#[test]
fn folding_the_work_with_only_a_group_in_view_keeps_the_rows_around_it() {
    let h = mount_with(true, "low", turns(30, |turn| if turn <= 5 { 30 } else { 1 }), "Answer 30.");
    h.dispatch("session.first");
    h.wait("the first prompt on top", || row(&h, "Question 1").is_some_and(|row| row <= 3));
    let on_top = |h: &support::Harness| row(h, "Question 3").is_some_and(|row| row <= 1);
    for _ in 0..200 {
        if on_top(&h) {
            break;
        }
        h.dispatch("session.line.down");
    }
    assert!(on_top(&h), "{}", h.app.text());
    h.leader("d");
    h.wait_for("t3/f0.rs");
    // Past the prompt's three rows and the blank row below it.
    for _ in 0..4 {
        h.dispatch("session.line.down");
    }
    let screen = h.app.text();
    assert!(!screen.contains("Question 3") && !screen.contains("Answer 3."), "only the group shows:\n{screen}");
    h.leader("d");
    h.wait_for("Answer 3.");
}

/// As the prompt grows and shrinks, the view's height changes, and the footer's pill or Quiet's live line, never
/// both, counts the work wherever the reader is.
#[test]
fn the_pill_or_the_line_counts_the_work_as_the_views_height_changes() {
    let h = mount(true, "low");
    shell_started(&h);
    h.app.advance(Duration::from_millis(1));
    h.app.advance(Duration::from_millis(400));
    h.wait_for("Running command · 1 shell");
    let once = |h: &support::Harness| h.app.text().matches("1 shell").count() == 1;
    for _ in 0..3 {
        h.app.type_text("line");
        h.app.press("ctrl+j");
    }
    h.wait("the line alone", || h.app.text().contains("Running command · 1 shell") && once(&h));
    for _ in 0..3 {
        h.dispatch("session.line.up");
    }
    h.wait("the pill alone", || !h.app.text().contains("Running command") && once(&h));
    h.dispatch("prompt.clear");
    h.wait("the line or the pill", || once(&h));
}

/// A finished reply in Quiet ends in no footer of its own, an interrupted one in its `Interrupted` row; `<leader>d`
/// shows each footer in full beside the work, and folds both again.
#[test]
fn details_shows_the_footers_in_full_beside_the_work() {
    let mut messages = turns(2, |_| 1);
    messages[0]["error"] = json!({ "type": "aborted", "message": "Step interrupted" });
    let h = mount_with(true, "low", messages, "Answer 2.");
    status(&h, SessionStatus::Idle);
    h.app.advance(Duration::from_millis(500));
    let screen = h.app.text();
    assert!(screen.contains("Interrupted") && !screen.contains("Build ·") && !screen.contains("t1/f0.rs"), "{screen}");
    h.leader("d");
    let screen = h.wait_for_all(&["t1/f0.rs", "t2/f0.rs"]);
    assert_eq!(screen.matches("Build · ").count(), 2, "{screen}");
    assert!(screen.contains("· interrupted") && !screen.contains("Interrupted"), "{screen}");
    h.leader("d");
    h.wait_gone("t1/f0.rs");
    let screen = h.app.text();
    assert!(screen.contains("Interrupted") && !screen.contains("Build ·"), "{screen}");
}

fn mount_animated(quiet: bool, messages: Value, ready: &str) -> support::Harness {
    let config = json!({
        "animations": true,
        "tabs": { "enabled": false },
        "session": { "sidebar": "hide", "verbosity": "low" },
        "experimental": { "quiet-transcript": quiet },
    });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Memory::new(routes(messages))))
    };
    let h = support::mount_still(100, 30, deps);
    h.tui.data.set_status(&SessionID(SESSION.into()), SessionStatus::Running);
    h.tui.navigate(support::session_route(SESSION));
    h.wait_for(ready);
    h
}

fn single_tool(name: &str, retry: bool) -> Value {
    let mut assistant = json!({
        "id": "msg_2", "type": "assistant", "agent": "build",
        "model": { "providerID": "provider", "id": "model" }, "time": { "created": 1500 },
        "content": [
            { "type": "text", "text": "Working on it." },
            { "type": "tool", "id": "c1", "name": name, "time": { "created": 1500, "ran": 1500 },
              "state": { "status": "running", "input": {}, "metadata": {} } },
        ],
    });
    if retry {
        assistant["retry"] =
            json!({ "attempt": 1, "at": 1000, "error": { "type": "provider", "message": "rate limit" } });
    }
    json!([assistant, { "id": "msg_1", "type": "user", "text": "Go", "time": { "created": 1000 } }])
}

fn glyph_fg(h: &support::Harness, needle: &str) -> opentui::style::Color {
    let frame = h.app.render();
    let (x, y) = support::at(&frame.text(), needle).unwrap_or_else(|| panic!("{needle:?} missing:\n{}", frame.text()));
    frame.cell(x as u32, y as u32).unwrap().fg
}

/// Without Kitty graphics, Quiet's live line renders neutral Braille for working states and amber `↻` for retry,
/// and stays gated behind `experimental["quiet-transcript"]`.
#[test]
fn quiet_live_line_renders_neutral_amber_and_stays_gated() {
    for (retry, expected, amber) in [(false, "⠋ Running command", false), (true, "↻ Waiting to retry", true)] {
        let h = mount_with(true, "low", single_tool("shell", retry), "Working on it.");
        h.wait_for(expected);
        let fg = glyph_fg(&h, expected);
        if amber {
            assert_ne!(fg.r, fg.b, "retry glyph should be amber: {fg:?}");
        } else {
            assert!(fg.r == fg.g && fg.g == fg.b, "working glyph should be neutral: {fg:?}");
        }
    }

    let off = mount_with(false, "low", single_tool("shell", false), "Working on it.");
    let off_screen = off.app.text();
    assert!(off_screen.contains("⋯ Running command") && !off_screen.contains("⠋ Running command"), "{off_screen}");
}

/// Theme switches re-color Quiet's live line in place and navigating away unmounts it cleanly.
#[test]
fn quiet_live_line_recolors_and_clears_on_unmount() {
    let h = mount_with(true, "low", single_tool("shell", false), "Working on it.");
    h.wait_for("⠋ Running command");
    let dark_fg = glyph_fg(&h, "⠋ Running command");
    assert!(h.tui.theme.borrow_mut().set_mode(Some(opencode_tui_ui::theme::ThemeMode::Light), false));
    h.tui.theme_changed();
    h.app.advance(Duration::from_millis(1));
    let light_fg = glyph_fg(&h, "⠋ Running command");
    assert_ne!(dark_fg, light_fg, "theme switch must re-color Quiet's live line");
    assert!(light_fg.r == light_fg.g && light_fg.g == light_fg.b, "light ink stays neutral: {light_fg:?}");

    h.tui.navigate(opencode_tui::Route::Home);
    h.app.advance(Duration::from_millis(1));
    assert!(!h.app.text().contains("Running command"), "{}", h.app.text());
}

/// With animations on, finishing holds for Quiet's 400 ms settle, fades out over 240 ms, then hides without lingering;
/// a permission request hides it immediately even mid-fade-out.
#[test]
fn quiet_live_line_fades_out_on_finish_and_hides_immediately_on_permission() {
    let h = mount_animated(true, single_tool("shell", false), "Working on it.");
    h.wait_for("Running command");
    status(&h, SessionStatus::Idle);
    // Still settling at 300 ms, mid-fade-out at 500 ms (400 ms settle + ~100 ms of 240 ms fade).
    h.app.advance(Duration::from_millis(300));
    h.app.render();
    assert!(h.app.text().contains("Running command"), "still settling:\n{}", h.app.text());
    h.app.advance(Duration::from_millis(200));
    h.app.render();
    assert!(h.app.text().contains("Running command"), "still fading out:\n{}", h.app.text());
    // Gone after the 240 ms fade finishes.
    h.app.advance(Duration::from_millis(250));
    h.app.render();
    assert!(!h.app.text().contains("Running command"), "must vanish after fade:\n{}", h.app.text());

    // Resume, start fading out, then interrupt with a permission request: vanishes immediately.
    status(&h, SessionStatus::Running);
    h.wait_for("Running command");
    status(&h, SessionStatus::Idle);
    h.app.advance(Duration::from_millis(450));
    h.app.render();
    assert!(h.app.text().contains("Running command"), "mid-fade:\n{}", h.app.text());
    let asked = json!({
        "id": "evt_perm_fade", "created": 10, "type": "permission.asked",
        "data": { "id": "perm_fade", "sessionID": SESSION, "action": "shell", "resources": ["ls"], "save": [] },
    });
    h.tui.data.apply(vec![serde_json::from_value::<V2Event>(asked).unwrap()]);
    h.app.advance(Duration::from_millis(1));
    assert!(!h.app.text().contains("Running command"), "permission hides immediately:\n{}", h.app.text());
}

/// Scrolling up while a solo session runs (no background work) shows its settled action in the footer pill, and a
/// permission request hides the pill immediately.
#[test]
fn scrolled_up_solo_working_pill_hides_on_permission() {
    let h = mount(true, "low");
    h.wait_for("Running command");
    for _ in 0..3 {
        h.dispatch("session.line.up");
    }
    h.wait("solo working pill on footer row", || {
        let text = h.app.text();
        text.lines().rev().find(|line| !line.trim().is_empty()).is_some_and(|line| line.contains("Running command"))
    });
    let asked = json!({
        "id": "evt_perm_pill", "created": 11, "type": "permission.asked",
        "data": { "id": "perm_pill", "sessionID": SESSION, "action": "shell", "resources": ["ls"], "save": [] },
    });
    h.tui.data.apply(vec![serde_json::from_value::<V2Event>(asked).unwrap()]);
    h.app.advance(Duration::from_millis(1));
    assert!(!h.app.text().contains("Running command"), "permission must hide solo pill:\n{}", h.app.text());
}

/// In Quiet, a working child session omits the duplicate left scanner/spinner on its strip while the live line shows.
#[test]
fn child_strip_omits_duplicate_left_spinner_in_quiet() {
    let parent = support::test_session("ses_parent", "Parent");
    let child = support::merge(
        support::test_session(SESSION, "Child task"),
        json!({ "agent": "explore", "parentID": "ses_parent" }),
    );
    let mut r = routes(single_tool("shell", false));
    r.retain(|route| route.path != "/api/session/ses_a");
    r.extend([
        MemoryRoute::json("GET", "/api/session/ses_parent", 200, &json!({ "data": parent })),
        MemoryRoute::json("GET", "/api/session/ses_a", 200, &json!({ "data": child })),
        MemoryRoute::json("GET", "/api/session/ses_parent/children", 200, &json!({ "data": [child] })),
    ]);
    let config = json!({
        "animations": false,
        "tabs": { "enabled": false },
        "session": { "sidebar": "hide", "verbosity": "low" },
        "experimental": { "quiet-transcript": true },
    });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Memory::new(r)))
    };
    let h = support::mount_still(100, 30, deps);
    h.tui.data.set_status(&SessionID(SESSION.into()), SessionStatus::Running);
    h.tui.navigate(support::session_route(SESSION));
    let screen = h.wait_for_all(&["Running command", "┃  Explore", "ctrl+d"]);
    assert!(!screen.contains("[⋯]"), "child strip must omit scanner in Quiet:\n{screen}");
    assert_eq!(screen.matches('⠋').count(), 1, "only Quiet's live line should spin:\n{screen}");
}
