//! Session viewport behavior and its store subscriptions.

use crate::support::{self, WAIT};

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use opencode_api::generated::V2Event;
use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_plugin::abi;
use opencode_tui::{Deps, Tui};
use opencode_tui_ui::theme::TerminalColors;
use opentui::prelude::*;
use opentui::testing::TestApp;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

const DIRECTORY: &str = "/project";
const WORKTREE: &str = "/project/wt";
const LIMITS: &str = "/api/experimental/usage/limits";

fn location_at(directory: &str) -> Value {
    json!({ "directory": directory, "project": { "id": "proj", "directory": DIRECTORY } })
}

fn limits(spent: f64) -> Value {
    json!({
        "workspace": { "id": "wrk_1", "name": "Acme", "usageURL": "https://opencode.ai/console/wrk_1/usage" },
        "allowances": [],
        "budgets": [{
            "id": "big", "limit": 10, "spent": 0, "scope": "each", "per": "model", "coverage": "models",
            "models": [{ "providerID": "opencode", "modelID": "big", "name": "Big Pickle", "spent": spent }],
            "vendors": [], "picked": false, "shared": false, "resetsAt": 1894708800000_i64,
        }],
    })
}

/// The routes of one location, matched by its `location[directory]` query unless it is the default.
fn location_routes(directory: &str, query: Option<&str>, spent: f64) -> Vec<MemoryRoute> {
    let list = |data: Value| json!({ "location": location_at(directory), "data": data });
    let model = json!({
        "id": "big", "modelID": "big", "providerID": "opencode", "name": "Big Pickle", "status": "active",
        "enabled": true, "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
        "cost": [{ "input": 10.0, "output": 30.0, "cache": { "read": 0, "write": 0 } }],
        "limit": { "context": 200000, "output": 32000 }, "time": { "released": 0 }, "variants": [],
    });
    let provider = json!({
        "id": "opencode", "name": "OpenCode", "integrationID": "opencode", "activation": "auto",
        "package": "@ai-sdk/test",
    });
    let agent = json!({
        "id": "build", "name": "build", "mode": "primary", "hidden": false, "permissions": [],
        "model": { "providerID": "opencode", "id": "big" },
        "request": { "settings": {}, "headers": {}, "body": {} },
    });
    let routes = [
        MemoryRoute::json("GET", "/api/location", 200, &location_at(directory)),
        MemoryRoute::json("GET", "/api/agent", 200, &list(json!([agent]))),
        MemoryRoute::json("GET", "/api/model", 200, &list(json!([model]))),
        MemoryRoute::json("GET", "/api/provider", 200, &list(json!([provider]))),
        MemoryRoute::json("GET", "/api/integration", 200, &list(json!([]))),
        MemoryRoute::json("GET", LIMITS, 200, &list(limits(spent))),
    ];
    let Some(query) = query else { return routes.into() };
    routes
        .into_iter()
        .map(|route| route.with_query([("location[directory]".to_owned(), vec![query.to_owned()])].into()))
        .collect()
}

fn session(id: &str, directory: &str, title: &str) -> Value {
    json!({
        "id": id, "title": title, "projectID": "proj", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": 1, "updated": 1 },
        "location": { "directory": directory },
    })
}

/// `count` turns of a question and a three-paragraph answer, newest first as the server pages them.
fn turns(count: u64) -> Vec<Value> {
    let mut messages: Vec<Value> = (1..=count)
        .flat_map(|turn| {
            let created = turn * 10_000;
            [
                json!({ "id": format!("msg_{turn:03}a"), "type": "user", "text": format!("Question {turn}"),
                        "time": { "created": created } }),
                json!({
                    "id": format!("msg_{turn:03}b"), "type": "assistant", "agent": "build",
                    "model": { "providerID": "opencode", "id": "big" },
                    "time": { "created": created + 1000, "completed": created + 2000 }, "finish": "stop",
                    "content": [{ "type": "text", "text": format!("Answer {turn} one.\n\nAnswer {turn} two.\n\nAnswer {turn} three.") }],
                }),
            ]
        })
        .collect();
    messages.reverse();
    messages
}

fn routes() -> Vec<MemoryRoute> {
    let mut routes = location_routes(WORKTREE, Some(WORKTREE), 6.0);
    routes.extend(location_routes(DIRECTORY, None, 5.0));
    routes.extend([
        MemoryRoute::json("GET", "/api/config", 200, &json!([])),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &json!({ "data": turns(30), "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/:id/message", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json(
            "POST",
            "/api/session/ses_a/prompt",
            200,
            &json!({ "data": {
                "id": "inb_1", "sessionID": "ses_a", "time": { "created": 1 }, "type": "user",
                "payload": { "text": "Next" }, "delivery": "steer",
            } }),
        ),
    ]);
    for (id, directory, title) in [("ses_a", DIRECTORY, "Long talk"), ("ses_wt", WORKTREE, "Worktree work")] {
        routes.push(MemoryRoute::json(
            "GET",
            &format!("/api/session/{id}"),
            200,
            &json!({ "data": session(id, directory, title) }),
        ));
    }
    for path in ["agent", "model"] {
        routes.push(MemoryRoute::body("POST", &format!("/api/session/:id/{path}"), 204, None, ""));
    }
    for list in ["inbox", "permission", "form"] {
        routes.push(MemoryRoute::json("GET", &format!("/api/session/:id/{list}"), 200, &json!({ "data": [] })));
    }
    routes
}

struct Harness {
    app: TestApp,
    tui: Rc<Tui>,
    memory: Memory,
}

fn mount(id: &str, config: Value) -> Harness {
    mount_at(100, id, config)
}

fn mount_at(width: u16, id: &str, config: Value) -> Harness {
    mount_with(width, id, config, routes())
}

fn mount_with(width: u16, id: &str, config: Value, routes: Vec<MemoryRoute>) -> Harness {
    let memory = Memory::new(routes);
    mount_transport(width, id, config, memory.clone(), Arc::new(memory))
}

/// Holds the event stream until the test releases it, so the first `server.connected` lands after the reads it
/// would invalidate have been answered.
struct Deferred {
    memory: Memory,
    release: Semaphore,
}

impl Transport for Deferred {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let stream = request.url.path() == "/api/event";
        Box::pin(async move {
            if stream {
                self.release.acquire().await.unwrap().forget();
            }
            self.memory.send(request).await
        })
    }
}

/// A mount whose event stream waits for the returned handle's release.
fn mount_deferred(width: u16, id: &str, config: Value, routes: Vec<MemoryRoute>) -> (Harness, Arc<Deferred>) {
    let memory = Memory::new(routes);
    let deferred = Arc::new(Deferred { memory: memory.clone(), release: Semaphore::new(0) });
    (mount_transport(width, id, config, memory, deferred.clone()), deferred)
}

/// A mount over a wrapped transport, with `memory` logging the requests the test reads.
fn mount_transport(width: u16, id: &str, config: Value, memory: Memory, transport: Arc<dyn Transport>) -> Harness {
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        route: support::session_route(id),
        events: true,
        ..support::deps(transport)
    };
    let support::Harness { app, tui } = support::mount(width, 30, deps);
    let h = Harness { app, tui, memory };
    let local = h.tui.local.clone();
    h.wait("the catalog", || local.catalog_ready() && !local.agents().is_empty());
    h
}

impl Harness {
    fn wait(&self, what: &str, check: impl Fn() -> bool) {
        let found = self.app.wait_until(WAIT, || {
            self.app.render();
            check()
        });
        assert!(found, "{what} never happened:\n{}", self.app.text());
    }

    fn wait_for(&self, text: &str) {
        self.wait(text, || self.app.text().contains(text));
    }

    fn apply(&self, kind: &str, seq: u64, data: Value) {
        let session = data["sessionID"].clone();
        let event: V2Event = serde_json::from_value(json!({
            "id": format!("evt_{seq}"), "created": 10_000_000 + seq, "type": kind,
            "durable": { "aggregateID": session, "seq": seq, "version": 1 },
            "data": data,
        }))
        .unwrap();
        self.tui.data.apply(vec![event]);
    }

    fn ended(&self, seq: u64, message: &str, input: u64) {
        let tokens = json!({ "input": input, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
        self.apply(
            "session.step.ended",
            seq,
            json!({ "sessionID": "ses_a", "assistantMessageID": message, "finish": "stop", "cost": 0, "tokens": tokens }),
        );
    }

    fn next_widget(&self) -> u32 {
        View::new(&self.app).id()
    }

    fn settle(&self) -> String {
        self.app.wait_until(Duration::from_millis(150), || false);
        self.app.render();
        self.app.text()
    }

    fn limits(&self) -> Vec<Option<String>> {
        self.memory
            .requests()
            .iter()
            .filter(|logged| logged.method == "GET" && logged.path == LIMITS)
            .map(|logged| logged.query.get("location[directory]").and_then(|values| values.first().cloned()))
            .collect()
    }

    /// The locations whose limits were asked for, each once: a read the stream made stale is read again.
    fn location_reads(&self) -> Vec<Option<String>> {
        let mut asked = self.limits();
        asked.dedup();
        asked
    }

    /// Reads of `path` the fixture answered.
    fn reads(&self, path: &str) -> usize {
        self.memory.requests().iter().filter(|logged| logged.method == "GET" && logged.path == path).count()
    }

    /// Pages up until the reader is away from the bottom, then sends a prompt.
    fn send_while_away(&self) {
        self.wait_for("Answer 30 three.");
        for _ in 0..3 {
            self.app.press("pageup");
            self.settle();
        }
        self.wait_for("Jump to latest");
        assert!(!self.app.text().contains("Answer 30 three."), "{}", self.app.text());
        self.app.type_text("Next");
        self.app.press("enter");
        self.wait("the prompt", || {
            self.memory.requests().iter().any(|logged| logged.method == "POST" && logged.path.ends_with("/prompt"))
        });
    }
}

#[test]
fn a_send_returns_to_the_newest_rows_unless_submit_scroll_is_keep() {
    let h = mount("ses_a", json!({ "animations": false }));
    h.send_while_away();
    h.wait("the newest rows", || {
        let screen = h.app.text();
        screen.contains("Answer 30 three.") && !screen.contains("Jump to latest")
    });

    let h = mount("ses_a", json!({ "animations": false, "session": { "submit_scroll": "keep" } }));
    h.send_while_away();
    let screen = h.settle();
    assert!(screen.contains("Jump to latest"), "{screen}");
    assert!(!screen.contains("Answer 30 three."), "{screen}");
}

#[test]
fn the_sidebar_and_footer_skip_other_sessions_and_follow_their_own() {
    let h = mount_at(170, "ses_a", json!({ "animations": false }));
    h.wait_for("Long talk");
    h.wait_for("Answer 30 three.");
    let run = |seq: u64| {
        let kind = if seq % 2 == 1 { "session.execution.started" } else { "session.execution.succeeded" };
        h.apply(kind, seq, json!({ "sessionID": format!("ses_other{}", seq % 3) }));
        h.settle();
    };
    // The limit section reads the usage limits outside the store on any change.
    run(1);

    let before = h.next_widget();
    (2..=20).for_each(run);
    assert_eq!(h.next_widget(), before + 1, "{}", h.app.text());

    // The session's own step ends show, from an earlier reply until the last one has tokens.
    // The usage limits toast covers the section's first lines; its share shows.
    h.ended(21, "msg_029b", 2_000);
    h.wait_for("1% used");
    h.ended(22, "msg_030b", 12_000);
    h.wait_for("6% used");
    h.ended(23, "msg_029b", 30_000);
    let screen = h.settle();
    assert!(screen.contains("6% used"), "{screen}");
}

#[test]
fn the_sidebar_usage_goes_on_a_revert_or_a_list_change() {
    let h = mount_at(170, "ses_a", json!({ "animations": false }));
    h.wait_for("Answer 30 three.");
    h.ended(1, "msg_030b", 12_000);
    h.wait_for("6% used");
    h.tui.toasts.dismiss();
    h.wait_for("12,000 tokens");

    let revert = json!({ "sessionID": "ses_a", "revert": { "messageID": "msg_030a" } });
    h.apply("session.revert.staged", 2, revert);
    h.wait("the usage to go", || !h.app.text().contains("12,000 tokens"));
    h.apply("session.revert.cleared", 3, json!({ "sessionID": "ses_a" }));
    h.wait_for("12,000 tokens");

    let compaction = json!({ "sessionID": "ses_a", "reason": "manual", "text": "Summary" });
    h.apply("session.compaction.ended", 4, compaction);
    h.wait("the usage to go", || !h.app.text().contains("12,000 tokens"));
    assert!(!h.app.text().contains("6% used"), "{}", h.app.text());
}

fn elsewhere(setup: &mut abi::Setup) -> Result<(), String> {
    setup.slot(abi::Placement::append("sidebar.content"), |read, input, _| {
        let session = input.session_id.clone().unwrap_or_default();
        let mut text = String::new();
        read.messages(&session, &mut |messages| {
            let location = abi::LocationRef { directory: "/elsewhere".to_owned(), workspace: None };
            let models =
                read.models(Some(&location)).map_or("none".to_owned(), |models| format!("{} models", models.len()));
            text = format!("{} msgs {models}", messages.len());
        });
        abi::Render::Show(abi::Node::text([abi::Span::new(text)]))
    });
    Ok(())
}

#[test]
fn a_catalog_read_inside_the_messages_visitor_loads_after_the_render() {
    let memory = Memory::new(routes());
    let deps = Deps {
        config: support::config(support::decode(r#"{ "animations": false }"#)),
        route: support::session_route("ses_a"),
        events: true,
        builtins: vec![abi::Plugin { id: "test.elsewhere", setup: elsewhere }.into()],
        ..support::deps(Arc::new(memory.clone()))
    };
    let support::Harness { app, tui } = support::mount(170, 30, deps);
    let h = Harness { app, tui, memory };
    h.wait_for("60 msgs 1 models");
    let asked = h.memory.requests().iter().any(|logged| {
        logged.path == "/api/model"
            && logged.query.get("location[directory]").is_some_and(|values| values.contains(&"/elsewhere".to_owned()))
    });
    assert!(asked, "{:?}", h.memory.requests());
}

#[test]
fn the_sidebar_limit_follows_the_selected_model() {
    use opencode_local::model_pref::Model;
    let model = |id: &str, name: &str| {
        json!({
            "id": id, "modelID": id, "providerID": "opencode", "name": name, "status": "active",
            "enabled": true, "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
            "cost": [{ "input": 10.0, "output": 30.0, "cache": { "read": 0, "write": 0 } }],
            "limit": { "context": 200000, "output": 32000 }, "time": { "released": 0 }, "variants": [],
        })
    };
    let models = json!({
        "location": location_at(DIRECTORY),
        "data": [model("big", "Big Pickle"), model("small", "Small Pickle")],
    });
    let mut routes = routes();
    routes.insert(0, MemoryRoute::json("GET", "/api/model", 200, &models));
    let h = mount_with(170, "ses_a", json!({ "animations": false }), routes);
    h.wait_for("Running low on Big Pickle");
    h.tui.toasts.dismiss();
    h.wait_for("$5 remaining");
    h.tui.local.set(&Model::new("opencode", "small"), false);
    h.wait("the limit to go", || !h.app.text().contains("remaining"));
    h.tui.local.set(&Model::new("opencode", "big"), false);
    h.wait_for("$5 remaining");
}

/// Holds the usage limits answer until the test releases it.
struct Gated {
    memory: Memory,
    asked: AtomicBool,
    release: Semaphore,
}

impl Transport for Gated {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move {
            if request.url.path() == LIMITS {
                self.asked.store(true, Ordering::SeqCst);
                self.release.acquire().await.unwrap().forget();
            }
            self.memory.send(request).await
        })
    }
}

#[test]
fn the_sidebar_limit_shows_once_the_limits_load() {
    let gated =
        Arc::new(Gated { memory: Memory::new(routes()), asked: AtomicBool::new(false), release: Semaphore::new(0) });
    let deps = Deps {
        config: support::config(support::decode(r#"{ "animations": false }"#)),
        route: support::session_route("ses_a"),
        events: true,
        ..support::deps(gated.clone())
    };
    let support::Harness { app, tui } = support::mount(170, 30, deps);
    let h = Harness { app, tui, memory: gated.memory.clone() };
    h.wait_for("Answer 30 three.");
    h.wait("the limits request", || gated.asked.load(Ordering::SeqCst));
    h.settle();
    gated.release.add_permits(1);
    h.wait_for("Running low on Big Pickle");
    h.tui.toasts.dismiss();
    h.wait_for("$5 remaining");
}

/// Fails the first read of the pending permissions, then answers with one of `ses_a`.
struct Flaky {
    memory: Memory,
    failed: AtomicBool,
}

impl Transport for Flaky {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        if request.url.path() != "/api/permission/request" {
            return self.memory.send(request);
        }
        let first = !self.failed.swap(true, Ordering::SeqCst);
        Box::pin(async move {
            if first {
                return Ok(support::respond(500, &json!({ "_tag": "Unknown", "message": "busy" })));
            }
            let pending = json!({ "id": "per_1", "sessionID": "ses_a", "action": "read", "resources": ["notes.md"] });
            Ok(support::respond(200, &support::list("/a", json!([pending]))))
        })
    }
}

#[test]
fn a_failed_permission_read_is_read_again_on_the_next_session_change() {
    let flaky = Arc::new(Flaky { memory: Memory::new(routes()), failed: AtomicBool::new(false) });
    let deps = Deps {
        config: support::config(support::decode(r#"{ "animations": false }"#)),
        route: support::session_route("ses_a"),
        events: true,
        ..support::deps(flaky.clone())
    };
    let support::Harness { app, tui } = support::mount(100, 30, deps);
    let h = Harness { app, tui, memory: flaky.memory.clone() };
    h.wait_for("Answer 30 three.");
    h.wait("the failed read", || flaky.failed.load(Ordering::SeqCst));
    h.settle();
    let tokens = json!({ "input": 1, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
    h.apply("session.usage.updated", 1, json!({ "sessionID": "ses_a", "cost": 0.01, "tokens": tokens }));
    h.wait_for("Allow once");
}

/// Holds the limits read that replaces a stale one until the test releases it, then answers it as `$4 left`
/// instead of `$5`, so the test can see the re-read itself rather than the quiet before it starts.
struct Reread {
    memory: Memory,
    reads: AtomicUsize,
    asked: AtomicBool,
    release: Semaphore,
}

impl Transport for Reread {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        if request.url.path() != LIMITS || self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
            return self.memory.send(request);
        }
        self.asked.store(true, Ordering::SeqCst);
        Box::pin(async move {
            self.release.acquire().await.unwrap().forget();
            // Ask the fixture too, so `limits()` counts this read, then replace its stale answer with a fresh one.
            let _ = self.memory.send(request).await?.bytes().await?;
            Ok(support::respond(200, &json!({ "location": location_at(DIRECTORY), "data": limits(6.0) })))
        })
    }
}

#[test]
fn a_limits_read_made_stale_is_read_again() {
    // Held, so the read the credential change invalidates is in flight every time: its answer still shows once it
    // comes, but it does not settle the read, so the footer reads that location again. That read is held too and
    // answered as `$4 left`, so the test sees the re-read and its answer, not the quiet before the read starts.
    let memory = Memory::new(
        routes().into_iter().map(|route| if route.path == LIMITS { route.held() } else { route }).collect(),
    );
    let reread = Arc::new(Reread {
        memory: memory.clone(),
        reads: AtomicUsize::new(0),
        asked: AtomicBool::new(false),
        release: Semaphore::new(0),
    });
    let h = mount_transport(100, "ses_a", json!({ "animations": false }), memory, reread.clone());
    h.wait("the held limits request", || h.reads(LIMITS) == 1);
    let event: V2Event = serde_json::from_value(json!({
        "id": "evt_credential", "created": 1, "type": "credential.updated",
        "data": { "integrationID": "opencode", "credentialID": "credential" },
    }))
    .unwrap();
    h.tui.data.apply(vec![event]);
    h.memory.release(LIMITS);
    h.wait_for("$5 left");
    h.wait("the read after the stale one", || reread.asked.load(Ordering::SeqCst));
    reread.release.add_permits(1);
    h.wait_for("$4 left");
    assert_eq!(h.limits().len(), 2);
    assert_eq!(h.location_reads(), [Some(DIRECTORY.to_owned())]);
}

#[test]
fn usage_limits_are_kept_per_location() {
    let (h, connection) = mount_deferred(100, "ses_a", json!({ "animations": false }), routes());
    // The limits answer is in before the stream opens, so the first connection does not read the location again:
    // let it land, then count.
    h.wait_for("$5 left");
    connection.release.add_permits(1);
    h.wait("the first connection's reads", || h.reads("/api/model") >= 2);
    assert_eq!(h.location_reads(), [Some(DIRECTORY.to_owned())]);

    h.tui.navigate(support::session_route("ses_wt"));
    h.wait_for("Worktree work");
    h.wait_for("$4 left");
    h.wait("the worktree's limits read", || h.memory.in_flight() == 0);
    assert_eq!(h.location_reads(), [Some(DIRECTORY.to_owned()), Some(WORKTREE.to_owned())]);
    let asked = h.limits();

    // Back in the project, its limits show again without another request.
    h.tui.navigate(support::session_route("ses_a"));
    h.wait_for("$5 left");
    h.settle();
    assert_eq!(h.limits(), asked);
}

#[test]
fn a_credential_change_reads_the_footer_limits_again() {
    let (h, connection) = mount_deferred(100, "ses_a", json!({ "animations": false }), routes());
    // The limits answer is in before the stream opens, so the change makes the next read; let the first connection
    // land before taking the baseline.
    h.wait_for("$5 left");
    connection.release.add_permits(1);
    h.wait("the first connection's reads", || h.reads("/api/model") >= 2);
    let before = h.limits().len();
    let event: V2Event = serde_json::from_value(json!({
        "id": "evt_credential", "created": 1, "type": "credential.updated",
        "data": { "integrationID": "opencode", "credentialID": "credential" },
    }))
    .unwrap();
    h.tui.data.apply(vec![event]);
    h.wait("the limits read again", || h.limits().len() > before);
}

#[test]
fn a_session_view_lets_go_of_its_settings_listeners() {
    let h = mount("ses_a", json!({ "animations": false }));
    h.wait_for("Answer 30 three.");
    let mounted = h.tui.settings.listener_count();
    for _ in 0..5 {
        h.tui.navigate(opencode_tui::Route::Home);
        h.tui.navigate(support::session_route("ses_a"));
        h.settle();
    }
    assert_eq!(h.tui.settings.listener_count(), mounted);
}

/// A finished turn of 24 commands and an answer of `lines` paragraphs, if any, summarized at Low verbosity, after
/// `earlier` prompts of `prompt` lines, in the system theme, whose page background is transparent, and with no toast on
/// screen.
fn mount_tall(earlier: usize, prompt: usize, lines: usize, theme: Value) -> Harness {
    let mut content: Vec<Value> = (0..24)
        .map(|index| {
            json!({
                "type": "tool", "id": format!("shell-tall-{index}"), "name": "shell",
                "time": { "created": 201, "completed": 202 },
                "state": {
                    "status": "completed",
                    "input": { "command": format!("echo tall step {index}") },
                    "content": [{ "type": "text", "text": format!("tall step {index} output") }],
                    "metadata": {},
                },
            })
        })
        .collect();
    if lines > 0 {
        content.push(json!({ "type": "text", "text": vec!["Tall answer"; lines].join("\n\n") }));
    }
    let mut tall = vec![
        json!({
            "type": "assistant", "id": "assistant-tall", "agent": "build",
            "model": { "providerID": "opencode", "id": "big" }, "finish": "stop",
            "time": { "created": 201, "completed": 203 }, "content": content,
        }),
        json!({ "type": "user", "id": "user-tall", "text": "Tall prompt", "time": { "created": 200 } }),
    ];
    tall.extend((0..earlier).rev().map(|index| {
        let (id, text) = (format!("user-{index:02}"), format!("Earlier {index}{}", "\nmore".repeat(prompt - 1)));
        json!({ "type": "user", "id": id, "text": text, "time": { "created": index } })
    }));
    let mut routes = location_routes("/a", None, 0.0);
    routes.extend([
        MemoryRoute::json(
            "GET",
            "/api/session",
            200,
            &json!({ "data": [session("ses_tall", "/a", "Tall")], "cursor": {} }),
        ),
        MemoryRoute::json("GET", "/api/session/ses_tall", 200, &json!({ "data": session("ses_tall", "/a", "Tall") })),
        MemoryRoute::json("GET", "/api/session/ses_tall/message", 200, &json!({ "data": tall, "cursor": {} })),
        MemoryRoute::json("GET", "/api/session/ses_tall/inbox", 200, &json!({ "data": [] })),
        MemoryRoute::json("GET", "/api/experimental/migration/v1", 200, &json!({ "status": "completed" })),
    ]);
    let config = json!({ "animations": false, "theme": theme, "session": { "verbosity": "medium" } });
    let h = mount_with(100, "ses_tall", config, routes);
    // The rows below fill the view exactly at the height a footer with a row under it left them.
    h.app.resize(100, 29);
    // The terminal's answer to the palette probe, which the system theme is built from.
    let (background, foreground) = (Some("#101018".to_owned()), Some("#e0e0e0".to_owned()));
    let colors =
        TerminalColors { default_background: background, default_foreground: foreground, ..Default::default() };
    h.tui.theme.borrow_mut().palette(colors);
    h.tui.theme_changed();
    h.wait_for(if lines > 0 { "Tall answer" } else { "Tall prompt" });
    h.wait_for("24 commands");
    h
}

/// Toggling the summary never moves it, wherever the view is: on the first line at the tail, where the window's start
/// moves as the group opens, then a wheel step further down the screen each time. No position here clamps on closing.
/// The one exception is a summary that ends the transcript: it opens at the bottom, still followed, and its header,
/// ridden off the top, is pinned on the first line in that same frame; a click there closes it back where it was.
#[test]
fn toggling_a_summary_never_moves_it() {
    // Prompts of three lines are as tall as the commands, so the rows that mount above as it closes take up exactly the
    // rows its body gives back, and the content keeps its size.
    for prompt in [1, 3] {
        let h = mount_tall(48, prompt, 0, json!({ "name": "system" }));
        let (x, y) = support::at(&h.app.text(), "+ 24 commands").unwrap();
        h.app.click(x, y);
        let text = h.app.render().text();
        let pinned = text.lines().nth(1).is_some_and(|line| line.contains("− 24 commands") && line.ends_with('─'));
        assert!(pinned && text.contains("tall step 23 output") && !text.contains("Jump to latest"), "{text}");
        h.app.click(x, 1);
        h.app.advance(Duration::from_millis(600));
        let text = h.app.text();
        assert!(support::at(&text, "+ 24 commands") == Some((x, y)) && !text.contains("Jump to latest"), "{text}");
    }
    let h = mount_tall(48, 1, 9, json!({ "name": "system" }));
    for _ in 0..10 {
        let Some(at) = support::at(&h.app.text(), "+ 24 commands") else { return };
        for label in ["− 24 commands", "+ 24 commands"] {
            h.app.click(at.0, at.1);
            h.app.advance(Duration::from_millis(600));
            assert_eq!(support::at(&h.app.text(), label), Some(at), "{}", h.app.text());
        }
        h.app.scroll(30, 10, false);
    }
    panic!("the summary never left the screen:\n{}", h.app.text());
}

/// Anywhere inside an open group whose header is above the view, the first line shows the header and a rule, nothing
/// of the row beneath, on a background none of the rows below it has, also on a transparent page; and a click there or
/// "Collapse group" closes the group with the header on that line, also from the tail, whose start the open group moved
/// on. At the tail the header is on that line, and below it the rows fill the view exactly, so no offset here clamps on
/// closing.
#[test]
fn an_open_group_shows_its_header_on_the_first_line() {
    for theme in ["system", "opencode"] {
        let h = mount_tall(48, 1, 9, json!({ "name": theme }));
        let (x, top) = support::at(&h.app.text(), "+ 24 commands").unwrap();
        for (steps, command) in [1, 10, 30, 60].into_iter().flat_map(|steps| [(steps, false), (steps, true)]) {
            h.app.click(x, top);
            h.app.render();
            (0..steps).for_each(|_| h.app.scroll(30, 10, true));
            h.app.advance(Duration::from_millis(600));
            let frame = h.app.render();
            let first = frame.row(u32::from(top)).trim_end().to_owned();
            let bg =
                |col: u16, row: u16| frame.cell(col.into(), row.into()).map(|cell| (cell.bg.r, cell.bg.g, cell.bg.b));
            let line = x - 3..first.chars().count() as u16;
            let below: Vec<_> = (top + 1..top + 5).flat_map(|row| line.clone().map(move |col| bg(col, row))).collect();
            assert!(line.clone().all(|col| !below.contains(&bg(col, top))), "{theme}: {}", frame.text());
            let label = format!("{:1$}− 24 commands ", "", usize::from(x));
            assert!(first.strip_prefix(&label).is_some_and(|rule| rule.chars().all(|c| c == '─')), "{}", frame.text());
            match command {
                true => drop(h.tui.keymap.dispatch("session.group.collapse", None)),
                false => h.app.click(x, top),
            }
            h.app.advance(Duration::from_millis(600));
            let text = h.app.text();
            assert!(support::at(&text, "+ 24 commands") == Some((x, top)) && !text.contains("tall step"), "{text}");
        }
    }
}

/// The pinned line follows the layout, not only the scroll: whatever changes the view's layout while the reader is
/// inside an open group, the first frame after it shows the group's header on the first line, and the home screen
/// shows none.
#[test]
fn a_layout_change_keeps_the_header_pinned() {
    let h = mount_tall(48, 1, 9, json!({ "name": "opencode" }));
    let (x, top) = support::at(&h.app.text(), "+ 24 commands").unwrap();
    h.app.click(x, top);
    h.app.render();
    (0..4).for_each(|_| h.app.scroll(30, 10, true));
    let away = || {
        h.tui.navigate(opencode_tui::Route::Home);
        assert!(!h.app.text().contains("24 commands"), "{}", h.app.text());
        h.tui.navigate(support::session_route("ses_tall"));
        // The reader's place comes back once the session's first read lands, on another thread (`Controls::restore`);
        // "Jump to latest" shows in the frame that restores it.
        h.wait("the reader's place restored", || h.app.text().contains("Jump to latest"));
    };
    let changes: [&dyn Fn(); 3] = [&away, &|| h.app.resize(100, 20), &|| h.app.resize(70, 30)];
    for change in changes {
        change();
        let line = h.app.render().row(u32::from(top));
        assert!(line.contains("− 24 commands") && line.trim_end().ends_with('─'), "{}", h.app.text());
    }
}

#[test]
fn collapsing_details_that_no_longer_overflow_hides_jump_to_latest() {
    let h = mount_tall(0, 1, 1, json!({ "name": "system" }));
    assert!(!h.app.text().contains("Jump to latest"), "{}", h.app.text());

    let click_group = || {
        h.app.advance(std::time::Duration::from_millis(600));
        let (x, y) = support::at(&h.app.text(), "24 commands").unwrap();
        h.app.click(x, y);
    };
    click_group();
    h.wait_for("echo tall step 0");
    h.wait("scrolled to top with Jump to latest", || {
        h.app.scroll(30, 10, false);
        let text = h.app.text();
        text.contains("Tall prompt") && text.contains("Jump to latest")
    });

    click_group();
    h.wait("Jump to latest clears after collapse", || {
        let text = h.app.text();
        text.contains("Tall answer") && !text.contains("Jump to latest")
    });
}
