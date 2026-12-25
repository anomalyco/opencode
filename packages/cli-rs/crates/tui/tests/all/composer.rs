//! Exercise the session popup, shell output, and client MCP tools against an in-memory transport.

use crate::support::{self, WAIT};

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use opencode_api::client::Auth;
use opencode_api::client_mcp;
use opencode_api::generated::SessionID;
use opencode_api::memory::{Logged, Memory, Route as MemoryRoute};
use opencode_api::pty::{self, Incoming};
use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_store::SessionStatus;
use opencode_tui::{Deps, Tui};
use opentui::prelude::MousePointer;
use opentui::testing::TestApp;
use serde_json::{Value, json};

const CHANNEL: &str = "test";
/// 2100-01-01: a clock that starts here reads `0:00` whatever the real clock says.
const FUTURE: u64 = 4_102_444_800_000;

fn session(id: &str, parent: Option<&str>, title: &str, updated: u32) -> Value {
    json!({
        "id": id, "parentID": parent, "title": title, "projectID": "proj_test", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": updated, "updated": updated, "busy": FUTURE },
        "location": { "directory": "/project" },
    })
}

fn terminal() -> Value {
    json!({
        "id": "pty_1", "title": "Terminal", "command": "/bin/sh", "args": [], "cwd": "/project",
        "status": "running", "pid": 42, "sessionID": "ses_a", "foregroundProcess": "vim",
        "size": { "cols": 80, "rows": 24 }, "output": { "head": 0, "tail": 0 },
    })
}

/// The screen the terminal restores from its snapshot: what a shown terminal draws, past its picker.
const TERMINAL_TEXT: &str = "$ vim src/main.rs";

fn shell() -> Value {
    json!({
        "id": "sh_1", "status": "running", "command": "make watch", "cwd": "/project", "shell": "/bin/sh",
        "file": "/tmp/sh_1.log", "pid": 7, "metadata": { "sessionID": "ses_a" }, "time": { "started": 1 },
    })
}

fn routes() -> Vec<MemoryRoute> {
    let location = json!({ "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } });
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/location", 200, &location),
        MemoryRoute::json(
            "GET",
            "/api/info",
            200,
            &json!({ "version": "test", "pid": 0, "urls": [], "paths": { "tmp": "/tmp" },
                     "capabilities": { "persistentPty": true } }),
        ),
        MemoryRoute::json(
            "GET",
            "/api/session/ses_a",
            200,
            &json!({ "data": session("ses_a", None, "Fix the parser", 3) }),
        ),
        MemoryRoute::json(
            "GET",
            "/api/session/ses_other",
            200,
            &json!({ "data": session("ses_other", None, "Elsewhere", 1) }),
        ),
        MemoryRoute::json(
            "GET",
            "/api/session",
            200,
            &json!({ "data": [session("ses_a", None, "Fix the parser", 3), session("ses_c", Some("ses_a"), "Scan (@explore subagent)", 2)], "cursor": {} }),
        ),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": { "ses_c": { "type": "running" } } })),
        MemoryRoute::json("POST", "/api/session/ses_c/interrupt", 200, &json!({ "interrupted": true })),
        MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json(
            "GET",
            "/api/session/ses_a/inbox",
            200,
            &json!({ "data": [{ "id": "msg_q", "sessionID": "ses_a", "type": "user", "payload": { "text": "Later" },
                                "delivery": "queue", "time": { "created": 5 } }] }),
        ),
        MemoryRoute::json("GET", "/api/experimental/session/ses_a/terminal", 200, &json!({ "data": [terminal()] })),
        MemoryRoute::json(
            "GET",
            "/api/experimental/persistent-pty/pty_1/snapshot",
            200,
            &json!({ "data": { "info": terminal(), "text": TERMINAL_TEXT,
                               "checkpoint": base64::engine::general_purpose::STANDARD.encode(TERMINAL_TEXT),
                               "cursor": { "x": 0, "y": 0 } } }),
        ),
        MemoryRoute::json(
            "POST",
            "/api/experimental/persistent-pty/pty_1/connect-token",
            200,
            &json!({ "data": { "ticket": "tk", "expires_in": 30 } }),
        ),
        MemoryRoute::json("GET", "/api/shell", 200, &json!({ "location": location, "data": [shell()] })),
        MemoryRoute::json("GET", "/api/shell/sh_1", 200, &json!({ "location": location, "data": shell() })),
        MemoryRoute::json(
            "GET",
            "/api/shell/sh_1/output",
            200,
            &json!({ "location": location,
                     "data": { "output": "hello \u{1b}[31mred\u{1b}[0m\r\nworld", "cursor": 20, "size": 20, "truncated": false } }),
        ),
    ];
    for list in ["permission", "form"] {
        routes.push(MemoryRoute::json("GET", &format!("/api/session/ses_a/{list}"), 200, &json!({ "data": [] })));
    }
    routes
}

type Opened = Arc<Mutex<Vec<(String, Vec<(String, String)>, client_mcp::Remote)>>>;

struct Harness {
    app: TestApp,
    tui: Rc<Tui>,
    memory: Memory,
    opened: Opened,
    state: PathBuf,
    next: std::cell::Cell<i64>,
    _home: opencode_util::temp::TempDir,
}

fn mount() -> Harness {
    mount_with(None)
}

type Endpoint = Arc<Mutex<(url::Url, Option<Auth>)>>;

struct Moving {
    memory: Memory,
    endpoint: Endpoint,
}

impl Transport for Moving {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.memory.send(request)
    }

    fn endpoint(&self, _: url::Url, _: Option<&Auth>) -> (url::Url, Option<Auth>) {
        self.endpoint.lock().unwrap().clone()
    }
}

fn mount_with(endpoint: Option<Endpoint>) -> Harness {
    mount_routes(endpoint, routes())
}

/// Three running subagents of `ses_a`, listed in this order.
fn mount_family() -> Harness {
    let children = [("ses_c", "Scan"), ("ses_d", "Lint"), ("ses_e", "Test")];
    let mut sessions = vec![session("ses_a", None, "Fix the parser", 3)];
    sessions.extend(
        children.iter().map(|(id, title)| session(id, Some("ses_a"), &format!("{title} (@explore subagent)"), 2)),
    );
    let running: serde_json::Map<String, Value> =
        children.iter().map(|(id, _)| ((*id).to_owned(), json!({ "type": "running" }))).collect();
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": running })),
    ];
    routes.extend(self::routes());
    mount_routes(None, routes)
}

fn mount_routes(endpoint: Option<Endpoint>, routes: Vec<MemoryRoute>) -> Harness {
    let home = opencode_util::temp::tempdir().unwrap();
    let paths = support::home_paths(home.path());
    let state = paths.state.clone();
    let config = r#"{"animations":false,"session":{"verbosity":"medium"}}"#;
    // On disk as well as in `Deps.config`, so a settings write or reload keeps both fields.
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("cli.json"), config).unwrap();
    let memory = Memory::new(routes);
    let transport: Arc<dyn Transport> = match endpoint {
        Some(endpoint) => Arc::new(Moving { memory: memory.clone(), endpoint }),
        None => Arc::new(memory.clone()),
    };
    let deps = Deps {
        config: support::config(support::decode(config)),
        roots: support::roots(paths, CHANNEL),
        events: true,
        ..support::deps(transport)
    };
    let support::Harness { app, tui } = support::mount(100, 30, deps);
    // Terminal panes get sockets that never answer.
    tui.terminals.set_connector(Arc::new(|_| {
        let (socket, remote) = pty::pair();
        std::mem::forget(remote);
        Ok(socket)
    }));
    let opened: Opened = Arc::default();
    let record = opened.clone();
    tui.client_mcp.set_connector(Arc::new(move |url: url::Url, headers: Vec<(String, String)>| {
        let (socket, remote) = client_mcp::pair();
        record.lock().unwrap().push((url.to_string(), headers, remote));
        Ok(socket)
    }));
    let harness = Harness { app, tui, memory, opened, state, next: std::cell::Cell::new(0), _home: home };
    assert!(harness.wait(|harness| harness.app.text().contains("1 queued")));
    assert!(
        harness.wait(|harness| { !harness.requests("GET", "/api/experimental/session/ses_a/terminal").is_empty() })
    );
    harness
}

impl Harness {
    fn wait(&self, check: impl Fn(&Self) -> bool) -> bool {
        self.app.wait_until(WAIT, || {
            self.app.render();
            check(self)
        })
    }

    fn settle(&self) {
        self.app.wait_until(Duration::from_millis(100), || false);
        self.app.render();
    }

    fn requests(&self, method: &str, path: &str) -> Vec<Logged> {
        self.memory.requests().into_iter().filter(|logged| logged.method == method && logged.path == path).collect()
    }

    fn selection(&self) -> Value {
        let path = self.state.join(CHANNEL).join("tui").join("session-terminal-selection.json");
        std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(Value::Null)
    }

    fn experiment(&self, on: bool) {
        opencode_tui::dialogs::settings::update(&self.tui, move |value| {
            opencode_tui::dialogs::settings::set_path(value, &["experimental", "client-mcp"], json!(on));
        });
    }

    /// Sends a request on the newest client MCP socket and waits for its reply.
    fn request(&self, method: &str, params: Value) -> Value {
        let id = self.next.get() + 1;
        self.next.set(id);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let deliver = self.opened.lock().unwrap().last().unwrap().2.deliver.clone();
        deliver.try_send(Incoming::Text(message.to_string())).unwrap();
        let reply = std::cell::RefCell::new(None);
        self.app.wait_until(WAIT, || {
            let mut opened = self.opened.lock().unwrap();
            let remote = &mut opened.last_mut().unwrap().2;
            while let Ok(text) = remote.sent.try_recv() {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["id"] == json!(id) {
                    *reply.borrow_mut() = Some(value);
                }
            }
            reply.borrow().is_some()
        });
        reply.into_inner().expect("a reply")
    }

    fn at(&self, label: &str) -> Option<(u16, u16)> {
        at(&self.app.text(), label)
    }

    /// The popup's subagent rows, top to bottom.
    fn rows(&self) -> Vec<&'static str> {
        let text = self.app.text();
        let mut rows: Vec<_> = ["Scan", "Lint", "Test"]
            .into_iter()
            .filter_map(|title| at(&text, &row(title)).map(|(_, y)| (y, title)))
            .collect();
        rows.sort();
        rows.into_iter().map(|(_, title)| title).collect()
    }

    fn focused(&self) -> Vec<&'static str> {
        let focused = self.tui.page().background.action.primary.focused;
        let capture = self.app.render();
        let text = capture.text();
        ["Scan", "Lint", "Test"]
            .into_iter()
            .filter(|title| {
                at(&text, &row(title))
                    .is_some_and(|(x, y)| capture.cell(u32::from(x) + 1, u32::from(y)).unwrap().bg == focused)
            })
            .collect()
    }

    fn emit(&self, kind: &str, session: &str) {
        let seq = self.next.get() + 1;
        self.next.set(seq);
        self.memory.emit(&json!({
            "id": format!("evt_{seq}"), "created": seq, "type": kind,
            "durable": { "aggregateID": session, "seq": seq, "version": 1 },
            "location": { "directory": "/project" }, "data": { "sessionID": session },
        }));
    }

    fn call(&self, tool: &str, arguments: Value, session: Option<&str>) -> Value {
        let mut params = json!({ "name": tool, "arguments": arguments });
        if let Some(session) = session {
            params["_meta"] = json!({ "ai.opencode/sessionID": session });
        }
        self.request("tools/call", params)["result"].clone()
    }
}

/// A popup row's title, between its glyph and the padding before its badge.
fn row(title: &str) -> String {
    format!(" {title} ")
}

fn at(screen: &str, label: &str) -> Option<(u16, u16)> {
    screen.lines().enumerate().find_map(|(y, line)| {
        let byte = line.find(label)?;
        Some((line[..byte].chars().count() as u16, y as u16))
    })
}

fn text(result: &Value) -> (&str, bool) {
    (result["content"][0]["text"].as_str().unwrap_or_default(), result["isError"] == json!(true))
}

#[test]
fn the_client_mcp_experiment_serves_the_terminal_tools() {
    let harness = mount();
    harness.settle();
    assert!(harness.opened.lock().unwrap().is_empty());
    assert!(!harness.tui.client_mcp.connected());

    harness.experiment(true);
    assert!(harness.wait(|harness| !harness.opened.lock().unwrap().is_empty()));
    let (url, headers) = {
        let opened = harness.opened.lock().unwrap();
        (opened[0].0.clone(), opened[0].1.clone())
    };
    assert_eq!(url, "ws://opencode.local/api/experimental/client-mcp?location%5Bdirectory%5D=%2Fproject&name=tui");
    assert!(headers.is_empty());

    let tools = harness.request("tools/list", json!({}))["result"]["tools"].clone();
    let names: Vec<&str> = tools.as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["open_terminal", "write_terminal"]);
    assert_eq!(tools[1]["inputSchema"]["required"], json!(["text"]));

    assert_eq!(text(&harness.call("open_terminal", json!({}), None)), ("Unknown session", true));
    assert_eq!(text(&harness.call("open_terminal", json!({}), Some("ses_missing"))), ("Unknown session", true));
    assert_eq!(
        text(&harness.call("open_terminal", json!({}), Some("ses_other"))),
        ("session not open in this TUI", true)
    );
    assert_eq!(
        text(&harness.call("write_terminal", json!({ "text": 1 }), Some("ses_a"))),
        ("text must be a string", true)
    );
    // A subagent's call opens its family's terminal: the newest one, shown without focus.
    assert_eq!(text(&harness.call("open_terminal", json!({}), Some("ses_c"))), ("Opened terminal pty_1", false));
    assert!(harness.wait(|harness| harness.selection()["sessions"]["ses_a"] == "pty_1"));
    assert_eq!(
        text(&harness.call("write_terminal", json!({ "text": "ls\n" }), Some("ses_a"))),
        ("Wrote to terminal pty_1", false)
    );
    assert!(
        harness.requests("POST", "/api/experimental/session/ses_a/terminal").is_empty(),
        "an existing terminal is reused"
    );

    harness.experiment(false);
    assert!(harness.wait(|harness| !harness.tui.client_mcp.connected()));
    let closed = {
        let mut opened = harness.opened.lock().unwrap();
        let remote = &mut opened[0].2;
        harness.app.wait_until(WAIT, || {
            matches!(remote.sent.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Disconnected))
        })
    };
    assert!(closed, "turning the experiment off closes the socket");
}

#[test]
fn the_client_mcp_socket_follows_a_restarted_service() {
    let at = |url: &str, password: &str| (opencode_api::js::parse_url(url).unwrap(), Some(Auth::password(password)));
    let endpoint = Arc::new(Mutex::new(at("http://127.0.0.1:4096/", "old")));
    let harness = mount_with(Some(endpoint.clone()));
    harness.experiment(true);
    assert!(harness.wait(|harness| harness.opened.lock().unwrap().len() == 1));
    *endpoint.lock().unwrap() = at("http://127.0.0.1:5000/", "new");
    harness.memory.emit(&json!({ "id": "evt_again", "type": "server.connected", "data": {} }));
    assert!(harness.wait(|harness| harness.opened.lock().unwrap().len() == 2));
    let opened: Vec<_> =
        harness.opened.lock().unwrap().iter().map(|(url, headers, _)| (url.clone(), headers.clone())).collect();
    let socket = |port: u16, password: &str| {
        (
            format!("ws://127.0.0.1:{port}/api/experimental/client-mcp?location%5Bdirectory%5D=%2Fproject&name=tui"),
            vec![("authorization".to_owned(), format!("Basic {}", Auth::password(password).token()))],
        )
    };
    assert_eq!(opened, [socket(4096, "old"), socket(5000, "new")]);
}

/// `space` folds a branch and unfolds it, `ctrl+f` lists the failed rows, and `ctrl+d` arms the selected row, saying
/// how much works below it; a second `ctrl+d` stops it and everything below, deepest first.
#[test]
fn space_folds_a_branch_and_ctrl_d_twice_stops_it_and_its_children() {
    let mut failed = session("ses_f", Some("ses_a"), "Lint (@explore subagent)", 2);
    failed["outcome"] = json!("failed");
    let sessions = [
        session("ses_a", None, "Fix the parser", 3),
        session("ses_c", Some("ses_a"), "Scan (@explore subagent)", 2),
        session("ses_g", Some("ses_c"), "Test (@general subagent)", 2),
        failed,
    ];
    let running = json!({ "ses_c": { "type": "running" }, "ses_g": { "type": "running" } });
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": running })),
        MemoryRoute::json("POST", "/api/session/ses_g/interrupt", 200, &json!({ "interrupted": true })),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows() == ["Scan", "Test"]), "{}", harness.app.text());
    let footer = |harness: &Harness| harness.app.text().lines().find(|line| line.contains("ctrl+a")).map(str::to_owned);
    let shown = footer(&harness).unwrap_or_default();
    assert!(shown.contains("ctrl+f failed  ctrl+a all") && shown.contains("space fold  ctrl+d stop"), "{shown}");
    assert!(!harness.app.text().contains("▾ ") && !harness.app.text().contains("▸ "), "{}", harness.app.text());
    harness.app.press("space");
    assert!(harness.wait(|harness| harness.rows() == ["Scan"] && harness.app.text().contains("1 agent")));
    assert!(footer(&harness).unwrap_or_default().contains("space expand"), "{:?}", footer(&harness));
    harness.app.press("space");
    assert!(harness.wait(|harness| harness.rows() == ["Scan", "Test"]));
    harness.app.press("ctrl+f");
    assert!(harness.wait(|harness| harness.rows() == ["Lint"]), "{}", harness.app.text());
    harness.app.press("ctrl+f");
    assert!(harness.wait(|harness| harness.rows() == ["Scan", "Test"]));

    harness.app.press("ctrl+d");
    assert!(harness.wait(|harness| harness.app.text().contains("ctrl+d again to stop + 1 below")));
    let interrupts = |harness: &Harness| -> Vec<String> {
        let requests = harness.memory.requests().into_iter();
        requests.filter(|logged| logged.path.ends_with("/interrupt")).map(|logged| logged.path).collect()
    };
    assert!(interrupts(&harness).is_empty(), "the first ctrl+d only arms");
    harness.app.press("ctrl+d");
    assert!(harness.wait(|harness| interrupts(harness).len() == 2));
    assert_eq!(interrupts(&harness), ["/api/session/ses_g/interrupt", "/api/session/ses_c/interrupt"]);
    assert!(harness.app.text().contains("Stopping Scan + 1 below"), "{}", harness.app.text());
    harness.app.press("escape");
    assert!(harness.wait(|harness| !harness.app.text().contains("Subagents")));
}

impl support::Mounted for Harness {
    fn app(&self) -> &TestApp {
        &self.app
    }

    fn tui(&self) -> &Rc<Tui> {
        &self.tui
    }
}

/// A theme switch restyles the queued dock, the open composer, and a shown terminal in place: the composer keeps
/// its tab and the terminal its connection, and each cell equals them mounted in the new theme.
#[test]
fn a_theme_switch_restyles_the_dock_the_composer_and_the_terminal_in_place() {
    support::assert_restyles_in_place(
        mount,
        |_| {},
        |screen| screen.contains("1 queued") && screen.contains("1 agent"),
    );
    support::assert_restyles_in_place(
        mount,
        |harness| {
            harness.tui.keymap.dispatch("session.child.first", None);
        },
        |screen| screen.contains(&row("Scan")) && screen.contains("ctrl+d stop"),
    );
    support::assert_restyles_in_place(
        mount,
        |harness| {
            harness.tui.keymap.dispatch("terminal.select", None);
            support::wait_for_all(&harness.app, &["+ New terminal", "vim"]);
            harness.app.press("enter");
            assert!(harness.wait(|harness| harness.selection()["sessions"]["ses_a"] == "pty_1"));
            support::wait_for(&harness.app, TERMINAL_TEXT);
        },
        |screen| screen.contains(TERMINAL_TEXT) && !screen.contains("+ New terminal") && screen.contains("1 agent"),
    );
}

/// The footer shows one pill for the most pressing work, without a key: with no subagent working, the shell's. A
/// click on it opens the popup on its tab.
#[test]
fn the_footer_pill_opens_the_popup_on_its_tab() {
    let mut routes = vec![MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": {} }))];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    shell_started(&harness);
    assert!(harness.wait(|harness| harness.app.text().contains("1 shell")), "{}", harness.app.text());
    let text = harness.app.text();
    let pill = text.lines().find(|line| line.contains("1 shell")).unwrap();
    assert!(!pill.contains("agent") && !pill.contains('↓'), "{pill}");
    let (x, y) = harness.at("1 shell").unwrap();
    harness.app.click(x, y);
    assert!(harness.wait(|harness| harness.app.text().contains("make watch")), "{}", harness.app.text());
    assert!(harness.app.text().contains("ctrl+d kill"), "{}", harness.app.text());
}

/// With subagents and a shell working, the pill counts the subagents, and `↓` opens the popup on them; `→`/`←` and
/// `Tab`/`Shift+Tab` switch tabs, wrapping around.
#[test]
fn down_opens_the_subagents_and_the_arrows_and_tab_switch_tabs() {
    let harness = mount_family();
    shell_started(&harness);
    assert!(harness.wait(|harness| harness.app.text().contains("3 agents")), "{}", harness.app.text());
    assert!(!harness.app.text().contains("1 shell"));
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows() == ["Scan", "Lint", "Test"]), "{}", harness.app.text());
    assert!(!harness.app.text().contains("make watch"));
    let steps = [
        ("right", "make watch"),
        ("tab", "+ New terminal"),
        ("tab", " Scan "),
        ("shift+tab", "+ New terminal"),
        ("left", "make watch"),
        ("left", " Scan "),
    ];
    for (key, shown) in steps {
        harness.app.press(key);
        assert!(harness.wait(|harness| harness.app.text().contains(shown)), "{key}: {}", harness.app.text());
    }
}

fn shell_started(harness: &Harness) {
    harness.memory.emit(&json!({
        "id": "evt_shell", "created": 1, "type": "shell.created",
        "location": { "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } },
        "data": { "info": shell() },
    }));
}

#[test]
fn terminal_select_opens_the_terminal_list_and_enter_shows_the_terminal() {
    let harness = mount();
    harness.tui.keymap.dispatch("terminal.select", None);
    support::wait_for_all(&harness.app, &["+ New terminal", "vim"]);
    // The listed terminals come first, the first one selected.
    harness.app.press("enter");
    assert!(harness.wait(|harness| harness.selection()["sessions"]["ses_a"] == "pty_1"));
    assert!(!harness.app.text().contains("+ New terminal"));
}

#[test]
fn the_shell_output_dialog_shows_the_output_without_escapes() {
    let harness = mount();
    harness.tui.keymap.dispatch("session.child.first", None);
    harness.memory.emit(&json!({
        "id": "evt_shell", "created": 1, "type": "shell.created",
        "location": { "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } },
        "data": { "info": shell() },
    }));
    harness.app.press("right");
    assert!(harness.wait(|harness| harness.app.text().contains("make watch")));
    harness.app.press("enter");
    assert!(harness.wait(|harness| harness.app.text().contains("hello red")));
    let text = harness.app.text();
    assert!(text.contains("Shell output") && text.contains("Running"), "{text}");
    assert!(text.contains("world"));
    assert!(!text.contains("Earlier output omitted"));
    assert!(text.contains("follow end   copy command c   copy output o"), "{text}");
    // `TestApp` has no terminal, so each copy fails with a toast (the live run copies).
    for key in ["c", "o"] {
        harness.app.press(key);
        assert!(harness.wait(|harness| harness.app.text().contains("Failed to copy to clipboard")), "{key}");
        harness.tui.toasts.dismiss();
        assert!(harness.wait(|harness| !harness.app.text().contains("Failed to copy to clipboard")));
    }
    let outputs = harness.requests("GET", "/api/shell/sh_1/output");
    let query = |logged: &Logged, name: &str| logged.query.get(name).and_then(|values| values.first().cloned());
    assert_eq!(query(&outputs[0], "cursor").as_deref(), Some("9007199254740991"));
    assert_eq!(query(&outputs[1], "cursor").as_deref(), Some("0"));
    assert_eq!(query(&outputs[1], "limit").as_deref(), Some("65536"));
    assert_eq!(query(&outputs[1], "location[directory]").as_deref(), Some("/project"));
}

#[test]
fn the_shell_output_dialog_waits_while_the_server_holds_back_a_live_character() {
    // The running shell wrote `waiting ` and two of the three bytes of `€`. The server answers the text, then keeps
    // its cursor before `€` (#63984): reading again at once would spin until the shell writes the last byte.
    let location = json!({ "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } });
    let page = |cursor: &str, limit: bool, data: Value| {
        let mut query = opencode_api::memory::Query::new();
        query.insert("cursor".to_owned(), vec![cursor.to_owned()]);
        query.insert("location[directory]".to_owned(), vec!["/project".to_owned()]);
        if limit {
            query.insert("limit".to_owned(), vec!["65536".to_owned()]);
        }
        MemoryRoute::json("GET", "/api/shell/sh_1/output", 200, &json!({ "location": location, "data": data }))
            .with_query(query)
    };
    let mut routes = vec![
        page("9007199254740991", false, json!({ "output": "", "cursor": 10, "size": 10, "truncated": false })),
        page("0", true, json!({ "output": "waiting ", "cursor": 8, "size": 10, "truncated": false })),
        page("8", true, json!({ "output": "", "cursor": 8, "size": 10, "truncated": false })),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    harness.tui.keymap.dispatch("session.child.first", None);
    harness.memory.emit(&json!({
        "id": "evt_shell", "created": 1, "type": "shell.created",
        "location": { "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } },
        "data": { "info": shell() },
    }));
    harness.app.press("right");
    assert!(harness.wait(|harness| harness.app.text().contains("make watch")));
    harness.app.press("enter");
    let held = |harness: &Harness| {
        let outputs = harness.requests("GET", "/api/shell/sh_1/output");
        outputs.iter().filter(|logged| logged.query.get("cursor").is_some_and(|cursor| cursor == &["8"])).count()
    };
    assert!(harness.wait(|harness| held(harness) == 1));
    assert!(harness.app.text().contains("waiting"));
    harness.app.wait_until(Duration::from_millis(500), || false);
    assert_eq!(held(&harness), 1, "the dialog read the held-back character again at once");
    harness.app.advance(Duration::from_secs(1));
    assert!(harness.wait(|harness| held(harness) == 2));
}

#[test]
fn the_subagent_selection_follows_the_keys_while_subagents_stream_under_a_resting_pointer() {
    let harness = mount_family();
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows().len() == 3));
    let rows = harness.rows();
    assert_eq!(harness.focused(), [rows[0]]);
    // A stationary pointer must not change selection when rows redraw beneath it.
    let (x, y) = harness.at(&row(rows[0])).unwrap();
    harness.app.hover(x, y);
    for (key, expected) in [("down", 1), ("down", 2), ("up", 1)] {
        harness.app.press(key);
        for session in ["ses_c", "ses_d", "ses_e", "ses_c"] {
            harness.emit("session.execution.started", session);
            harness.settle();
        }
        harness.settle();
        assert_eq!(harness.rows(), rows, "the order holds");
        assert_eq!(harness.focused(), [rows[expected]], "after {key}");
    }
    let (x, y) = harness.at(&row(rows[2])).unwrap();
    harness.app.hover(x, y);
    assert!(harness.wait(|harness| harness.focused() == [rows[2]]));
}

#[test]
fn a_finished_subagent_leaves_the_selection_on_its_row_index() {
    let harness = mount_family();
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows().len() == 3));
    let rows = harness.rows();
    let id = |title: &str| match title {
        "Scan" => "ses_c",
        "Lint" => "ses_d",
        _ => "ses_e",
    };
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.focused() == [rows[1]]));
    harness.emit("session.execution.succeeded", id(rows[1]));
    assert!(harness.wait(|harness| harness.rows() == [rows[0], rows[2]]));
    assert_eq!(harness.focused(), [rows[2]]);
    // Past the end of the list, it moves to the last row.
    harness.emit("session.execution.succeeded", id(rows[2]));
    assert!(harness.wait(|harness| harness.rows() == [rows[0]]));
    assert_eq!(harness.focused(), [rows[0]]);
    harness.app.press("escape");
    assert!(harness.wait(|harness| !harness.app.text().contains("Subagents")));
}

/// A subagent stays in the footer's pill and the Subagents tab after its child execution ends (e.g. held by
/// `subagent_join`) until `experimental.job.updated` settles its job, also after a resume.
#[test]
fn a_subagent_stays_active_across_execution_end_until_its_job_settles() {
    let job = |child: &str, status: &str| {
        json!({ "kind": "subagent", "id": child, "sessionID": "ses_a", "childSessionID": child, "agent": "explore",
                "description": child, "status": status, "time": { "started": 1 } })
    };
    let sessions = [
        session("ses_a", None, "Fix the parser", 3),
        session("ses_c", Some("ses_a"), "Scan (@explore subagent)", 2),
        session("ses_d", Some("ses_a"), "Lint (@explore subagent)", 2),
    ];
    let running = json!({ "ses_c": { "type": "running" }, "ses_d": { "type": "running" } });
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": running })),
        MemoryRoute::json(
            "GET",
            "/api/experimental/job",
            200,
            &json!({ "data": [job("ses_c", "running"), job("ses_d", "running")] }),
        ),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    // Waits for a job list read after the `after`th, and returns how many there were.
    let listed = |after: usize| {
        let reads = |harness: &Harness| harness.requests("GET", "/api/experimental/job").len();
        assert!(harness.wait(|harness| reads(harness) > after));
        harness.settle();
        reads(&harness)
    };
    let count = |expected: &str| {
        assert!(harness.wait(|harness| harness.app.text().contains(expected)), "{}", harness.app.text());
    };
    let idle = |session: &str| {
        let id = SessionID(session.into());
        assert!(harness.wait(|harness| harness.tui.data.read(|state| state.status(&id) == SessionStatus::Idle)));
    };
    let reads = listed(0);
    count("2 agents");
    harness.emit("session.execution.succeeded", "ses_c");
    idle("ses_c");
    harness.settle();
    assert!(harness.app.text().contains("2 agents"), "{}", harness.app.text());
    emit_job(&harness, "evt_job_done_1", job("ses_c", "completed"));
    count("1 agent");
    // Resumed, the child runs a new job under the same ID, which the reconnect lists.
    harness.emit("session.execution.started", "ses_c");
    harness.memory.emit(&json!({ "id": "evt_again", "type": "server.connected", "data": {} }));
    listed(reads);
    count("2 agents");
    harness.emit("session.execution.succeeded", "ses_c");
    idle("ses_c");
    harness.settle();
    assert!(harness.app.text().contains("2 agents"), "{}", harness.app.text());
    emit_job(&harness, "evt_job_done_2", job("ses_c", "completed"));
    count("1 agent");
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows() == ["Lint"]), "{}", harness.app.text());
}

/// Long titles and commands are cut at their end, and the badge after them keeps the row's right edge, in line with
/// `esc` (E13-composer-row-truncation).
#[test]
fn long_popup_rows_cut_their_titles_before_the_badge() {
    let long = |tag: &str| format!("{tag} {}", "x".repeat(120));
    let sessions = [
        session("ses_a", None, "Fix the parser", 3),
        session("ses_c", Some("ses_a"), &long("alpha"), 2),
        session("ses_d", Some("ses_a"), &long("beta"), 2),
    ];
    let mut long_shell = shell();
    long_shell["command"] = json!(long("cmd"));
    long_shell["time"]["started"] = json!(FUTURE);
    let mut routes = vec![MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} }))];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    harness.memory.emit(&json!({
        "id": "evt_sh", "created": 1, "type": "shell.created",
        "location": { "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } },
        "data": { "info": long_shell },
    }));
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.app.text().contains("alpha")));
    let edge = harness.app.text().lines().find(|line| line.contains("esc")).unwrap().trim_end().chars().count();
    for (key, needle) in [("", "alpha"), ("ctrl+a", "beta"), ("right", "cmd")] {
        if !key.is_empty() {
            harness.app.press(key);
            assert!(harness.wait(|harness| harness.app.text().contains(needle)));
        }
        let row = harness.app.text().lines().find(|line| line.contains(needle)).unwrap().trim_end().to_owned();
        assert_eq!(row.chars().count(), edge, "{row:?}");
        assert!(row.contains("xx…") && row.ends_with("  0:00"), "{row:?}");
    }
}

#[test]
fn hovering_popup_rows_keeps_the_hand_pointer() {
    let harness = mount_family();
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows().len() == 3));
    let (x, y) = harness.at(&row(harness.rows()[0])).unwrap();
    for (mx, my) in [(x, y), (x + 2, y), (x, y + 1), (x + 2, y + 2)] {
        harness.app.hover(mx, my);
        assert_eq!(harness.app.mouse_pointer(), MousePointer::POINTER);
    }
    harness.app.render();
    let title = "Renamed (@explore subagent)";
    harness.memory.emit(&json!({
        "id": "evt_title", "created": 50, "type": "session.renamed",
        "durable": { "aggregateID": "ses_c", "seq": 50, "version": 1 },
        "location": { "directory": "/project" }, "data": { "sessionID": "ses_c", "title": title },
    }));
    let id = opencode_api::generated::SessionID::from("ses_c");
    assert!(harness.app.wait_until(WAIT, || {
        harness.tui.data.read(|s| s.session(&id).and_then(|i| i.title.as_deref()) == Some(title))
    }));
    assert_eq!(harness.app.mouse_pointer(), MousePointer::POINTER);
    assert!(harness.wait(|harness| harness.app.text().contains("Renamed")));
    assert_eq!(harness.app.mouse_pointer(), MousePointer::POINTER);
    harness.app.hover(x, y + 3);
    assert_eq!(harness.app.mouse_pointer(), MousePointer::DEFAULT);
}

#[test]
fn popup_rows_show_live_subagent_cost_and_keep_title_truncation() {
    let mut paid = session("ses_c", Some("ses_a"), &format!("Scan {} (@explore subagent)", "x".repeat(120)), 2);
    paid["cost"] = json!(0.45);
    let sessions = [session("ses_a", None, "Fix the parser", 3), paid];
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": { "ses_c": { "type": "running" } } })),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.app.text().contains("$0.45 · 0:00")));
    let edge = harness.app.text().lines().find(|line| line.contains("esc")).unwrap().trim_end().chars().count();
    let row = harness.app.text().lines().find(|line| line.contains("Scan ")).unwrap().trim_end().to_owned();
    assert_eq!(row.chars().count(), edge, "{row:?}");
    assert!(row.contains("xx…") && row.ends_with("  $0.45 · 0:00"), "{row:?}");
    harness.memory.emit(&json!({
        "id": "evt_cost", "created": 60, "type": "session.usage.updated",
        "location": { "directory": "/project" },
        "data": {
            "sessionID": "ses_c", "cost": 1.25,
            "tokens": { "input": 100, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        },
    }));
    assert!(harness.wait(|harness| harness.app.text().contains("$1.25 · 0:00")));
    // First ctrl+d arms the stop prompt and hides the cost segment.
    harness.app.press("ctrl+d");
    assert!(harness.wait(|harness| {
        let text = harness.app.text();
        text.contains("ctrl+d again to stop") && !text.contains("$1.25")
    }));
    harness.app.press("escape");
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.app.text().contains("$1.25 · 0:00")));
    harness.memory.emit(&json!({
        "id": "evt_zero", "created": 61, "type": "session.usage.updated",
        "location": { "directory": "/project" },
        "data": {
            "sessionID": "ses_c", "cost": 0,
            "tokens": { "input": 100, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        },
    }));
    assert!(harness.wait(|harness| !harness.app.text().contains("$1.25") && harness.app.text().contains("  0:00")));
}

/// The pill and Quiet count every agent working below as the session popup does: an agent whose own session is not
/// loaded yet counts once through its job, a child that only left a background command running does not, and only
/// running shells count.
#[test]
fn quiet_counts_the_work_as_the_popup_and_the_pill_matches() {
    let job = |kind: &str, id: &str, session: &str, extra: Value| {
        let mut job =
            json!({ "kind": kind, "id": id, "sessionID": session, "status": "running", "time": { "started": 1 } });
        job.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        job
    };
    let jobs = [
        job("shell", "job_sh", "ses_c", json!({ "shellID": "sh_9", "command": "make watch" })),
        job(
            "subagent",
            "job_g",
            "ses_d",
            json!({ "childSessionID": "ses_g", "agent": "explore", "description": "Dig" }),
        ),
    ];
    let sessions = [
        session("ses_a", None, "Fix the parser", 3),
        session("ses_c", Some("ses_a"), "Scan (@explore subagent)", 2),
        session("ses_d", Some("ses_a"), "Lint (@explore subagent)", 2),
    ];
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": {} })),
        MemoryRoute::json("GET", "/api/experimental/job", 200, &json!({ "data": jobs })),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    shell_started(&harness);
    let mut exited = shell();
    (exited["id"], exited["status"]) = (json!("sh_2"), json!("exited"));
    harness.memory.emit(&json!({
        "id": "evt_exited", "created": 2, "type": "shell.created",
        "location": { "directory": "/project", "project": { "id": "proj_test", "directory": "/project" } },
        "data": { "info": exited },
    }));
    assert!(harness.wait(|harness| harness.app.text().contains("1 agent")), "{}", harness.app.text());
    let id = opencode_api::generated::SessionID("ses_a".into());
    let busy = |harness: &Harness| harness.tui.data.read(|state| opencode_tui::subagents::Busy::read(state, &id));
    let expected = opencode_tui::subagents::Busy { agents: 1, scripts: 0, shells: 1, images: 0, videos: 0 };
    assert!(harness.wait(|harness| busy(harness) == expected), "{:?}", busy(&harness));
}

/// Folding a completed branch in the All view counts every hidden descendant, not only direct children.
#[test]
fn folded_completed_chain_counts_all_hidden_descendants() {
    let sessions = [
        session("ses_a", None, "Root", 4),
        session("ses_1", Some("ses_a"), "Scan (@explore subagent)", 3),
        session("ses_2", Some("ses_1"), "Lint (@explore subagent)", 2),
        session("ses_3", Some("ses_2"), "Test (@explore subagent)", 1),
    ];
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": sessions, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({})),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    // With nothing active, the popup opens directly in the All view.
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows() == ["Scan", "Lint", "Test"]), "{}", harness.app.text());
    harness.app.press("space");
    assert!(
        harness.wait(|harness| harness.rows() == ["Scan"] && harness.app.text().contains("2 agents")),
        "{}",
        harness.app.text()
    );
    harness.app.press("escape");
}

fn mixed_jobs() -> [Value; 3] {
    [
        json!({
            "kind": "codemode", "id": "cm_1", "sessionID": "ses_a",
            "status": "running", "title": "Reindex", "time": { "started": FUTURE },
        }),
        json!({
            "kind": "video", "id": "video_1", "sessionID": "ses_a", "status": "running",
            "path": "/work/out/clip.mp4", "progress": { "progress": 0.42 }, "time": { "started": FUTURE },
        }),
        json!({
            "kind": "image", "id": "image_1", "sessionID": "ses_a", "status": "running",
            "path": r"C:\work\out\hero", "model": "opencode/painter",
            "progress": { "message": "Queued" }, "time": { "started": FUTURE },
        }),
    ]
}

fn mount_mixed_jobs(extra: Vec<MemoryRoute>) -> (Harness, [Value; 3]) {
    let jobs = mixed_jobs();
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": {} })),
        MemoryRoute::json("GET", "/api/experimental/job", 200, &json!({ "data": jobs })),
    ];
    routes.extend(extra);
    routes.extend(self::routes());
    (mount_routes(None, routes), jobs)
}

fn emit_job(harness: &Harness, id: &str, info: Value) {
    harness.memory.emit(&json!({
        "id": id, "created": 10, "type": "experimental.job.updated",
        "location": { "directory": "/project" }, "data": { "info": info },
    }));
}

#[test]
fn jobs_tab_lists_mixed_rows_and_updates_progress() {
    let (harness, [_, mut video, _]) = mount_mixed_jobs(Vec::new());
    shell_started(&harness);
    assert!(harness.wait(|harness| harness.app.text().contains("3 jobs")), "{}", harness.app.text());
    assert!(!harness.app.text().contains("1 shell"));

    let (x, y) = harness.at("3 jobs").unwrap();
    harness.app.click(x, y);
    assert!(harness.wait(|harness| harness.app.text().contains("clip.mp4")), "{}", harness.app.text());
    let text = harness.app.text();
    let header = text.lines().find(|line| line.contains("Subagents") && line.contains("esc")).unwrap();
    assert!(header.contains("Jobs") && !header.contains("Scripts"), "{header:?}");
    assert!(text.contains("Script Reindex"), "{text}");
    assert!(text.contains("Video  clip.mp4") && text.contains("42% 0:00"), "{text}");
    assert!(text.contains("Image  hero opencode/painter") && text.contains("Queued 0:00"), "{text}");
    assert!(text.contains("ctrl+d cancel"), "{text}");

    video["progress"] = json!({ "progress": 4, "total": 5 });
    emit_job(&harness, "evt_v_mid", video);
    assert!(harness.wait(|harness| harness.app.text().contains("80% 0:00")), "{}", harness.app.text());
}

#[test]
fn ctrl_d_cancels_a_media_job_on_first_press() {
    let (harness, _) =
        mount_mixed_jobs(vec![MemoryRoute::body("POST", "/api/experimental/job/video_1/cancel", 204, None, "")]);
    assert!(harness.wait(|harness| harness.app.text().contains("3 jobs")), "{}", harness.app.text());
    let (x, y) = harness.at("3 jobs").unwrap();
    harness.app.click(x, y);
    assert!(harness.wait(|harness| harness.app.text().contains("clip.mp4")), "{}", harness.app.text());

    harness.app.press("down");
    harness.app.press("ctrl+d");
    assert!(harness.wait(|harness| harness.requests("POST", "/api/experimental/job/video_1/cancel").len() == 1));
}

#[test]
fn jobs_tab_renames_back_to_scripts_when_media_jobs_finish() {
    let (harness, [_, mut video, mut image]) = mount_mixed_jobs(Vec::new());
    assert!(harness.wait(|harness| harness.app.text().contains("3 jobs")), "{}", harness.app.text());
    let (x, y) = harness.at("3 jobs").unwrap();
    harness.app.click(x, y);
    assert!(harness.wait(|harness| harness.app.text().contains("clip.mp4")), "{}", harness.app.text());

    video["status"] = json!("cancelled");
    emit_job(&harness, "evt_v_done", video);
    assert!(harness.wait(|harness| !harness.app.text().contains("clip.mp4")), "{}", harness.app.text());
    assert!(harness.app.text().contains("Jobs") && harness.app.text().contains("hero"));

    image["status"] = json!("completed");
    emit_job(&harness, "evt_i_done", image);
    assert!(harness.wait(|harness| !harness.app.text().contains("hero")), "{}", harness.app.text());
    let text = harness.app.text();
    let header = text.lines().find(|line| line.contains("Subagents") && line.contains("esc")).unwrap();
    assert!(header.contains("Scripts") && !header.contains("Jobs"), "{header:?}");
    assert!(text.contains("Reindex") && !text.contains("Script Reindex"), "{text}");
}

#[test]
fn jobs_tab_filters_to_own_running_jobs_and_truncates_long_media_rows() {
    let jobs = vec![
        json!({
            "kind": "image", "id": "img_long", "sessionID": "ses_a", "status": "running",
            "path": format!("/work/海报_{}.png", "x".repeat(120)),
            "model": "opencode/very-long-model",
            "progress": { "message": "Rendering frame 12 of 480 with temporal denoising" },
            "time": { "started": FUTURE },
        }),
        json!({
            "kind": "image", "id": "img_model", "sessionID": "ses_a", "status": "running",
            "path": "/work/still.png",
            "model": format!("opencode/{}", "m".repeat(120)),
            "time": { "started": FUTURE },
        }),
        json!({
            "kind": "video", "id": "vid_child", "sessionID": "ses_c", "status": "running",
            "path": "/work/child.mp4", "time": { "started": FUTURE },
        }),
        json!({
            "kind": "shell", "id": "sh_job", "sessionID": "ses_a", "status": "running",
            "shellID": "sh_1", "command": "bun dev", "time": { "started": FUTURE },
        }),
        json!({
            "kind": "subagent", "id": "sub_job", "sessionID": "ses_a", "childSessionID": "ses_c",
            "agent": "explore", "description": "scan", "status": "running", "time": { "started": FUTURE },
        }),
        json!({
            "kind": "image", "id": "img_done", "sessionID": "ses_a", "status": "completed",
            "path": "/work/done.png", "model": "m", "time": { "started": FUTURE },
        }),
        json!({
            "kind": "future", "id": "u_1", "sessionID": "ses_a", "status": "running",
            "time": { "started": FUTURE },
        }),
    ];
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": {} })),
        MemoryRoute::json("GET", "/api/experimental/job", 200, &json!({ "data": jobs })),
    ];
    routes.extend(self::routes());
    let harness = mount_routes(None, routes);
    assert!(harness.wait(|harness| harness.app.text().contains("1 agent")), "{}", harness.app.text());

    harness.app.press("down");
    assert!(harness.wait(|harness| harness.app.text().contains("Jobs")), "{}", harness.app.text());
    harness.app.press("right");
    harness.app.press("right");
    assert!(harness.wait(|harness| harness.app.text().contains("海报_")), "{}", harness.app.text());

    let text = harness.app.text();
    let edge = text.lines().find(|line| line.contains("esc")).unwrap().trim_end().chars().count();
    for needle in ["海报_", "still.png"] {
        let line = text.lines().find(|line| line.contains(needle)).unwrap().trim_end().to_owned();
        let width = unicode_width::UnicodeWidthStr::width(line.as_str());
        assert_eq!(width, edge, "{needle}: {line:?}");
        assert!(line.ends_with("0:00") && line.contains('…'), "{needle}: {line:?}");
    }
    for hidden in ["child.mp4", "bun dev", "done.png", "scan", "u_1"] {
        assert!(
            !text.contains(hidden),
            "unexpected {hidden} in:
{text}"
        );
    }

    harness.app.resize(34, 24);
    harness.app.render();
    assert!(harness.app.text().contains("0:00"), "{}", harness.app.text());
}

#[test]
fn removing_the_active_jobs_tab_resets_subagents_selection() {
    let harness = mount_family();
    harness.app.press("down");
    assert!(harness.wait(|harness| harness.rows().len() == 3), "{}", harness.app.text());
    let first = harness.rows()[0];
    let job = |id: &str, path: &str| {
        json!({
            "kind": "video", "id": id, "sessionID": "ses_a", "status": "running",
            "path": path, "time": { "started": FUTURE },
        })
    };
    let (v1, v2) = (job("v_1", "/work/a.mp4"), job("v_2", "/work/b.mp4"));
    let emit = |id: &str, info: Value| {
        harness.memory.emit(&json!({
            "id": id, "created": 10, "type": "experimental.job.updated",
            "location": { "directory": "/project" }, "data": { "info": info },
        }));
    };
    emit("evt_1", v1.clone());
    emit("evt_2", v2.clone());
    assert!(harness.wait(|harness| harness.app.text().contains("Jobs")), "{}", harness.app.text());
    harness.app.press("right");
    harness.app.press("right");
    assert!(harness.wait(|harness| harness.app.text().contains("b.mp4")), "{}", harness.app.text());
    harness.app.press("down");
    let (mut e1, mut e2) = (v1, v2);
    e1["status"] = json!("completed");
    e2["status"] = json!("completed");
    emit("evt_3", e1);
    emit("evt_4", e2);
    assert!(harness.wait(|harness| !harness.app.text().contains("Jobs")), "{}", harness.app.text());
    assert_eq!(harness.focused(), [first]);
}

fn codemode_job(id: &str, session: &str, title: &str) -> Value {
    json!({ "kind": "codemode", "id": id, "sessionID": session, "status": "running", "title": title, "time": { "started": FUTURE } })
}

fn execute_messages(job_id: &str, code: &str) -> Value {
    json!({ "data": [{
        "id": "msg_exec", "type": "assistant", "agent": "build",
        "model": { "providerID": "provider", "id": "model" }, "time": { "created": 1500 }, "finish": "tool-calls",
        "content": [{ "type": "tool", "id": "t_exec", "name": "execute", "time": { "created": 1500, "ran": 1500, "completed": 2750 },
            "state": { "status": "completed", "input": { "code": code }, "metadata": { "jobID": job_id },
                "content": [{ "type": "text", "text": "Moved to the background." }] } }],
    }], "cursor": {} })
}

fn marked(id: &str, parent: &str, title: &str, updated: u32, kind: &str, run: &str, closed: bool) -> Value {
    let meta = json!({ "metadata": { "codemodeAgent": { "childID": id, "kind": kind, "runID": run, "structured": false, "closed": closed } } });
    support::merge(session(id, Some(parent), title, updated), meta)
}

fn mount_scripts(sessions: Option<&[Value]>, active: &[&str], jobs: &[Value], extra: Vec<MemoryRoute>) -> Harness {
    let map: serde_json::Map<String, Value> =
        active.iter().map(|id| ((*id).to_owned(), json!({ "type": "running" }))).collect();
    let mut routes: Vec<MemoryRoute> = sessions
        .into_iter()
        .map(|data| MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": data, "cursor": {} })))
        .collect();
    routes.push(MemoryRoute::json("GET", "/api/session/active", 200, &json!({ "data": map })));
    routes.push(MemoryRoute::json("GET", "/api/experimental/job", 200, &json!({ "data": jobs })));
    routes.extend(extra);
    routes.extend(self::routes());
    mount_routes(None, routes)
}

fn wait_screen(h: &Harness, check: impl Fn(&str) -> bool) -> String {
    assert!(h.wait(|h| check(&h.app.text())), "{}", h.app.text());
    h.app.text()
}

#[test]
fn inline_script_nests_agents_folds_and_filters() {
    let sessions = [
        session("ses_a", None, "Root", 5),
        marked("ses_w", "ses_a", "Worker (@general subagent)", 1, "worker", "cm_1", false),
        marked("ses_x", "ses_a", "Closed (@general subagent)", 1, "worker", "cm_1", true),
        marked("ses_1", "ses_a", "Alpha (@explore subagent)", 2, "agent", "cm_1", false),
        marked("ses_2", "ses_a", "Beta (@explore subagent)", 3, "agent", "cm_1", false),
    ];
    let h = mount_scripts(Some(&sessions), &["ses_1", "ses_2"], &[codemode_job("cm_1", "ses_a", "Batch")], vec![]);
    wait_screen(&h, |t| t.contains("2 agents"));
    let root = opencode_api::generated::SessionID("ses_a".into());
    assert_eq!(h.tui.data.read(|s| opencode_tui::subagents::Family::read(s, &root).agents_below(s, "ses_a")), 2);

    h.app.press("down");
    let open = wait_screen(&h, |t| ["Script  Batch", "Worker", "Alpha", "Beta"].iter().all(|s| t.contains(s)));
    assert!(open.contains("Subagents 2") && open.contains("idle") && !open.contains("Closed"), "{open}");
    assert!(at(&open, "Alpha").unwrap().0 > at(&open, "Script  Batch").unwrap().0, "{open}");

    h.app.press("space");
    let folded = wait_screen(&h, |t| !t.contains("Alpha") && t.contains("space expand"));
    assert!(!folded.contains("Beta") && !folded.contains("Worker"), "{folded}");
    assert!(folded.lines().any(|l| l.contains("Batch") && l.contains("2 agents")), "{folded}");

    h.app.press("space");
    wait_screen(&h, |t| t.contains("Alpha"));
    h.app.type_text("script");
    wait_screen(&h, |t| !t.contains("Alpha") && t.contains("Batch"));
}

#[test]
fn solo_running_script_opens_active_and_views_from_scripts_tab() {
    let msgs = MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &execute_messages("cm_1", "return 42"));
    let h = mount_scripts(None, &[], &[codemode_job("cm_1", "ses_a", "Solo")], vec![msgs]);
    wait_screen(&h, |t| t.contains("1 script"));

    h.app.press("down");
    assert!(!wait_screen(&h, |t| t.contains("Script  return 42")).contains("Scan"));

    for key in ["right", "right"] {
        h.app.press(key);
    }
    wait_screen(&h, |t| !t.contains("ctrl+a") && t.contains("return 42"));
    h.app.press("enter");
    assert!(wait_screen(&h, |t| t.contains("Running") && t.contains("copy code")).contains("return 42"));
    h.app.press("escape");
    wait_screen(&h, |t| t.contains("ctrl+d cancel") && !t.contains("ctrl+a"));
}

#[test]
fn script_enter_lazy_loads_and_ctrl_d_arms_with_agents_below() {
    let sessions = [
        session("ses_a", None, "Root", 5),
        session("ses_c", Some("ses_a"), "Scan (@explore subagent)", 2),
        marked("ses_g", "ses_c", "Test (@general subagent)", 3, "agent", "cm_child", false),
    ];
    let jobs = [codemode_job("cm_child", "ses_c", "ChildRun"), codemode_job("cm_solo", "ses_a", "SoloRun")];
    let extra = vec![
        MemoryRoute::json("GET", "/api/session/ses_c/message", 200, &execute_messages("cm_child", "await agent('go')")),
        MemoryRoute::body("POST", "/api/experimental/job/cm_child/cancel", 204, None, ""),
        MemoryRoute::body("POST", "/api/experimental/job/cm_solo/cancel", 204, None, ""),
    ];
    let h = mount_scripts(Some(&sessions), &["ses_c", "ses_g"], &jobs, extra);
    wait_screen(&h, |t| t.contains("2 agents"));

    h.app.press("down");
    wait_screen(&h, |t| t.contains("Script  ChildRun") && t.contains("Script  SoloRun"));
    assert!(h.requests("GET", "/api/session/ses_c/message").is_empty());

    for key in ["down", "enter"] {
        h.app.press(key);
    }
    wait_screen(&h, |t| t.contains("Running") && t.contains("await agent('go')"));
    assert_eq!(h.requests("GET", "/api/session/ses_c/message").len(), 1);
    h.app.press("escape");
    wait_screen(&h, |t| t.contains("ctrl+a") && t.contains("SoloRun"));

    for key in ["down", "ctrl+d"] {
        h.app.press(key);
    }
    wait_screen(&h, |t| t.contains("ctrl+d again to stop + 1 below"));
    assert!(h.requests("POST", "/api/experimental/job/cm_child/cancel").is_empty());
    h.app.press("ctrl+d");
    assert!(h.wait(|h| h.requests("POST", "/api/experimental/job/cm_child/cancel").len() == 1));

    for key in ["down", "down", "ctrl+d"] {
        h.app.press(key);
    }
    assert!(h.wait(|h| h.requests("POST", "/api/experimental/job/cm_solo/cancel").len() == 1));
}
