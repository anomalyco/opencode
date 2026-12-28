//! Focus follows handled clicks, not every mouse press.

use crate::support;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_api::pty::{self, Incoming, Remote};
use opencode_plugin::abi;
use opencode_tui::{Args, Deps};
use opencode_tui_ui::keymap::{Bind, KeymapLayer, TuiCommand};
use opencode_tui_ui::toast::{ToastOptions, Variant};
use opentui::AppOptions;
use opentui::prelude::*;
use opentui::testing::TestApp;
use serde_json::{Value, json};

const DIRECTORY: &str = "/project";

fn terminal() -> Value {
    json!({
        "id": "pty_1", "title": "Terminal", "command": "/bin/sh", "args": [], "cwd": DIRECTORY,
        "status": "running", "pid": 42, "sessionID": "ses_a", "foregroundProcess": null,
        "size": { "cols": 80, "rows": 24 }, "output": { "head": 0, "tail": 0 },
    })
}

fn routes() -> Vec<MemoryRoute> {
    let location =
        json!({ "directory": DIRECTORY, "project": { "id": "proj", "directory": DIRECTORY, "canonical": DIRECTORY } });
    let list = |data: Value| json!({ "location": location, "data": data });
    let session = json!({
        "id": "ses_a", "title": "Fix the parser", "projectID": "proj", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": 1, "updated": 1 },
        "location": { "directory": DIRECTORY },
    });
    let diff = json!({
        "file": "src/main.rs", "patch": "@@ -1 +1 @@\n-old\n+new\n", "additions": 1, "deletions": 1,
        "status": "modified",
    });
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/location", 200, &location),
        MemoryRoute::json("GET", "/api/agent", 200, &list(json!([]))),
        MemoryRoute::json("GET", "/api/model", 200, &list(json!([]))),
        MemoryRoute::json(
            "GET",
            "/api/info",
            200,
            &json!({ "version": "test", "pid": 0, "urls": [], "paths": { "tmp": "/tmp" },
                     "capabilities": { "persistentPty": true } }),
        ),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [session], "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/ses_a", 200, &json!({ "data": session })),
        MemoryRoute::json("GET", "/api/session/ses_a/diff", 200, &json!({ "data": [diff] })),
        MemoryRoute::json("GET", "/api/vcs/base", 200, &list(Value::Null)),
        MemoryRoute::json("GET", "/api/vcs/diff", 200, &list(json!([diff]))),
        MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/experimental/session/ses_a/terminal", 200, &json!({ "data": [terminal()] })),
        MemoryRoute::json(
            "GET",
            "/api/experimental/persistent-pty/pty_1/snapshot",
            200,
            &json!({ "data": { "info": terminal(), "text": "", "checkpoint": "", "cursor": { "x": 0, "y": 0 } } }),
        ),
        MemoryRoute::json(
            "POST",
            "/api/experimental/persistent-pty/pty_1/connect-token",
            200,
            &json!({ "data": { "ticket": "tk", "expires_in": 30 } }),
        ),
    ];
    for list in ["inbox", "permission", "form"] {
        routes.push(MemoryRoute::json("GET", &format!("/api/session/ses_a/{list}"), 200, &json!({ "data": [] })));
    }
    routes
}

struct Focus {
    harness: support::Harness,
    remotes: Arc<Mutex<Vec<Remote>>>,
    memory: Memory,
}

support::deref_harness!(Focus);

fn mount() -> Focus {
    mount_with(r#"{"animations":false}"#, Vec::new())
}

/// [`mount`] with `config` (cli.json) and `first` answering before the usual routes.
fn mount_with(config: &str, first: Vec<MemoryRoute>) -> Focus {
    let memory = Memory::new(first.into_iter().chain(routes()).collect());
    let deps = Deps {
        config: support::config(support::decode(config)),
        events: true,
        ..support::deps(Arc::new(memory.clone()))
    };
    let options = AppOptions { capture_stderr: false, ..opencode_tui::app::options() };
    let harness = support::mount_on(TestApp::with_options(160, 30, options), deps, Args::default());
    let remotes: Arc<Mutex<Vec<Remote>>> = Arc::default();
    let opened = remotes.clone();
    harness.tui.terminals.set_connector(Arc::new(move |_| {
        let (socket, remote) = pty::pair();
        opened.lock().unwrap().push(remote);
        Ok(socket)
    }));
    let harness = Focus { harness, remotes, memory };
    harness.wait_for("Fix the parser");
    harness
}

impl Focus {
    /// The cell of the `nth` line that contains `what`, at its first character.
    fn find(&self, what: &str, nth: usize) -> (u16, u16) {
        let screen = self.wait_for(what);
        let (y, line) = screen
            .lines()
            .enumerate()
            .filter(|(_, line)| line.contains(what))
            .nth(nth)
            .unwrap_or_else(|| panic!("no line {nth} with {what:?}:\n{screen}"));
        let x = line[..line.find(what).unwrap()].chars().count();
        (x as u16, y as u16)
    }

    fn prompt_text(&self) -> String {
        self.tui.textarea.borrow().as_ref().unwrap().text()
    }

    fn prompt_focused(&self) -> bool {
        let textarea = self.tui.textarea.borrow().clone().unwrap();
        self.tui.app.focused().is_some_and(|widget| widget.id() == textarea.id())
    }

    fn click_then_type(&self, what: &str, at: (u16, u16), text: &str) {
        let before = self.prompt_text();
        self.app.click(at.0, at.1);
        self.app.type_text(text);
        assert_eq!(
            self.prompt_text(),
            format!("{before}{text}"),
            "typing after a click on the {what} at {at:?} missed the prompt:\n{}",
            self.app.text()
        );
        assert!(self.prompt_focused(), "the {what} took the focus");
    }

    /// Opens the session's terminal and attaches its socket, so the pane shows the embedded terminal.
    fn open_terminal(&self) -> (u16, u16) {
        assert!(
            self.app.wait_until(support::WAIT, || self.tui.terminals.available()),
            "the server never reported terminals"
        );
        self.tui.keymap.dispatch("terminal.toggle", None);
        assert!(
            self.app.wait_until(support::WAIT, || { !self.remotes.lock().unwrap().is_empty() }),
            "no socket opened"
        );
        let deliver = self.remotes.lock().unwrap()[0].deliver.clone();
        for text in [
            r#"{"type":"attached","inputProtocol":1,"info":{"size":{"cols":80,"rows":24}},"role":"controller"}"#,
            r#"{"type":"replay_complete"}"#,
        ] {
            deliver.try_send(Incoming::Text(text.into())).unwrap();
        }
        self.app.wait_until(Duration::from_millis(200), || false);
        let (x, y) = self.find("╹▀", 0);
        let line = self.app.text().lines().nth(y as usize).unwrap().to_owned();
        (x + line.trim().chars().count() as u16 + 5, 10)
    }

    /// Bytes the terminal's socket sent so far.
    fn sent(&self) -> Vec<u8> {
        self.app.render();
        let mut remotes = self.remotes.lock().unwrap();
        let mut bytes = Vec::new();
        while let Ok(frame) = remotes[0].sent.try_recv() {
            bytes.extend(frame);
        }
        bytes
    }
}

#[test]
fn clicks_outside_the_prompt_leave_it_focused() {
    let h = mount();
    h.wait_for("ctrl+p commands");
    assert!(h.prompt_focused(), "the session did not focus its prompt");
    let (width, _) = h.tui.app.size();
    h.click_then_type("transcript", (20, 8), "a");
    let (_, y) = h.find("Fix the parser", 1);
    h.click_then_type("sidebar", (width - 10, y), "b");
    h.click_then_type("tab strip", (5, 0), "c");
    let (x, y) = h.find("shift+tab agents", 0);
    h.click_then_type("footer", (x + 2, y), "d");
    h.tui.toasts.show(ToastOptions::new(Variant::Info, "Saved the draft"));
    let at = h.find("Saved the draft", 0);
    h.click_then_type("toast", at, "e");
    assert_eq!(h.prompt_text(), "abcde");
}

#[test]
fn a_drag_selection_copies_and_keeps_the_prompt_focused() {
    let h = mount();
    h.wait_for("ctrl+p commands");
    let (x, y) = h.find("Fix the parser", 1);
    h.app.drag((x, y), (x + 8, y));
    assert!(h.prompt_focused(), "a drag took the focus");
    assert_eq!(h.tui.app.selected_text().as_deref(), Some("Fix the p"));
    h.app.type_text("z");
    assert_eq!(h.prompt_text(), "z");
}

#[test]
fn a_click_inside_a_dialog_leaves_its_filter_focused() {
    let h = mount();
    h.wait_for("ctrl+p commands");
    h.app.press("ctrl+p");
    let (x, y) = h.find("Suggested", 0);
    h.app.click(x, y);
    // Nothing binds Tab there, and it does not move the focus to the prompt under the dialog.
    h.app.press("tab");
    h.app.type_text("zq");
    h.wait_for("zq");
    assert_eq!(h.prompt_text(), "");
}

#[test]
fn a_click_on_the_prompt_focuses_it() {
    let h = mount();
    h.wait_for("ctrl+p commands");
    h.tui.app.blur();
    // The prompt's first row, right of its `┃` border.
    let (x, y) = h.find("┃", 0);
    h.click_then_type("prompt", (x + 4, y + 1), "f");
}

#[test]
fn a_click_on_the_terminal_focuses_it_and_one_on_the_session_pane_gives_it_back() {
    let h = mount();
    h.wait_for("ctrl+p commands");
    let at = h.open_terminal();
    h.tui.keymap.dispatch("pane.focus.left", None);
    assert!(h.prompt_focused());
    h.sent();
    h.app.click(at.0, at.1);
    h.app.type_text("t");
    assert!(h.sent().ends_with(b"t"), "a click on the terminal did not focus it:\n{}", h.app.text());
    assert_eq!(h.prompt_text(), "");
    h.click_then_type("session pane", (20, 8), "g");
}

/// W05 and #71399: while the terminal has the input, a click on the background hint only gives the prompt the input
/// back, as under TS's click guard; the next one moves the running work.
#[test]
fn a_click_on_the_background_hint_takes_the_input_back_first() {
    let tool = json!({
        "type": "tool", "id": "call_1", "name": "bash", "time": { "created": 2000, "ran": 2000 },
        "state": { "status": "running", "input": { "command": "make" }, "metadata": {} },
    });
    let assistant = json!({
        "id": "msg_2", "type": "assistant", "agent": "build", "model": { "providerID": "provider", "id": "model" },
        "time": { "created": 2000 }, "content": [tool],
    });
    let messages = json!({ "data": [assistant], "cursor": {} });
    let h = mount_with(
        r#"{"animations":false}"#,
        vec![MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &messages)],
    );
    h.tui.data.set_status(&opencode_api::generated::SessionID("ses_a".into()), opencode_store::SessionStatus::Running);
    let hint = h.find("Press ctrl+b", 0);
    let at = h.open_terminal();
    h.app.click(at.0, at.1);
    assert!(!h.prompt_focused(), "the terminal did not take the input");
    let posts = || h.memory.requests().iter().filter(|seen| seen.path == "/api/session/ses_a/background").count();
    let dispatched = Rc::new(Cell::new(0));
    let counted = dispatched.clone();
    let spy = TuiCommand::new("session.background", move |_, _| {
        counted.set(counted.get() + 1);
        false
    })
    .bind(Bind::Off);
    let _spy = h.tui.keymap.layer(KeymapLayer::global(vec![spy]).priority(10)).unwrap();
    h.app.advance(Duration::from_millis(600));
    h.app.click(hint.0 + 10, hint.1);
    assert!(h.prompt_focused(), "the click did not give the prompt the input back");
    assert_eq!(dispatched.get(), 0, "the click ran session.background while the terminal had the input");
    h.app.advance(Duration::from_millis(600));
    h.app.click(hint.0 + 10, hint.1);
    assert_eq!(dispatched.get(), 1);
    assert!(h.app.wait_until(support::WAIT, || posts() == 1), "the second click moved nothing");
}

/// TS turns the session's layers off while the right pane has the input (`InteractivityProvider`): no session binding
/// claims Ctrl+B in a focused panel, running or not, even where the panel binds none of its own (the diff viewer's page
/// up is `pageup` here), so the key goes on to the panel.
#[test]
fn ctrl_b_in_a_focused_panel_leaves_the_session_alone() {
    let h = mount_with(r#"{"animations":false,"keybinds":{"diff.page.up":"pageup"}}"#, Vec::new());
    h.wait_for("ctrl+p commands");
    let ctrl_b = KeyEvent::from_shortcut("ctrl+b").unwrap();
    let claimed = || h.tui.keymap.handle_key(&ctrl_b).handled;
    h.tui.keymap.dispatch("diff.open", None);
    h.wait_for("src/main.rs");
    let (x, y) = h.find("src/main.rs", 0);
    h.app.click(x, y + 2);
    assert!(!h.prompt_focused());
    for running in [false, true] {
        let status = if running { opencode_store::SessionStatus::Running } else { opencode_store::SessionStatus::Idle };
        h.tui.data.set_status(&opencode_api::generated::SessionID("ses_a".into()), status);
        h.app.render();
        assert!(!claimed(), "a session binding took Ctrl+B from the panel (running: {running})");
    }
    h.tui.keymap.dispatch("pane.focus.left", None);
    assert!(claimed(), "Ctrl+B in the session is no session.background");
}

#[test]
fn a_click_on_a_panel_focuses_its_host() {
    let h = mount();
    h.wait_for("ctrl+p commands");
    h.tui.keymap.dispatch("diff.open", None);
    h.wait_for("src/main.rs");
    h.tui.keymap.dispatch("pane.focus.left", None);
    assert!(h.prompt_focused());
    let (x, y) = h.find("src/main.rs", 0);
    h.app.click(x, y + 2);
    assert!(!h.prompt_focused(), "a click on the panel left the prompt focused");
    h.app.type_text("h");
    assert_eq!(h.prompt_text(), "", "keys after a panel click reached the prompt");
}

thread_local! {
    static MOUNTS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

fn probe(setup: &mut abi::Setup) -> Result<(), String> {
    let at = || abi::Placement::append("prompt.footer");
    setup.slot(at(), |_, _, _| abi::Render::Show(abi::Node::text([abi::Span::new("probe claim")])));
    setup.on_mount(at(), |_, _, mounted| {
        MOUNTS.with(|mounts| {
            let (up, down) = mounts.get();
            mounts.set(if mounted { (up + 1, down) } else { (up, down + 1) });
        });
    });
    Ok(())
}

#[test]
fn a_pane_focus_switch_dims_the_footer_hints_without_remounting_the_footer() {
    let h = mount();
    opencode_tui::plugins::host::add(&h.tui, abi::Plugin { id: "probe", setup: probe }.into());
    h.wait_for("probe claim");
    h.wait_for("ctrl+p commands");
    let reads = || h.memory.requests().iter().filter(|logged| logged.path == "/api/rpc/opencode.goal/get").count();
    h.wait("the goal read", || reads() >= 1);
    let fg = || {
        h.app.advance(Duration::from_millis(1));
        let (x, y) = h.find("ctrl+p commands", 0);
        h.app.render().cell(u32::from(x), u32::from(y)).unwrap().fg
    };
    let claim = || {
        let (x, y) = h.find("probe claim", 0);
        h.tui.app.widget_at(x, y).map(|widget| widget.id())
    };
    let active = fg();
    h.tui.keymap.dispatch("diff.open", None);
    h.wait_for("src/main.rs");
    assert!(!h.prompt_focused());
    let dimmed = fg();
    assert_ne!(dimmed, active, "the hints did not dim");
    h.app.wait_until(Duration::from_millis(200), || false);
    let (before, mounts, widget) = (reads(), MOUNTS.with(|mounts| mounts.get()), claim());
    assert!(widget.is_some() && mounts.0 > mounts.1, "{mounts:?}");
    for _ in 0..3 {
        h.tui.keymap.dispatch("pane.focus.left", None);
        assert!(h.prompt_focused());
        h.wait("the hints to brighten", || fg() == active);
        assert_eq!(claim(), widget, "the claim was drawn again");
        h.tui.keymap.dispatch("pane.focus.right", None);
        assert!(!h.prompt_focused());
        h.wait("the hints to dim again", || fg() == dimmed);
        assert_eq!(claim(), widget, "the claim was drawn again");
    }
    h.app.wait_until(Duration::from_millis(100), || false);
    assert_eq!(MOUNTS.with(|mounts| mounts.get()), mounts, "a focus switch mounted the footer's claims again");
    assert_eq!(reads(), before, "a focus switch read the goal again");
}
