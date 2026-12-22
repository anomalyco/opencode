//! A cold Location (AGENTS.md "Plugin Loading"): the server answers catalog reads before its plugins load, so the
//! first lists are empty. The TUI fills them in from the `*.updated` events, without a restart.

use crate::support::{self, DIRECTORY};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_api::memory::{Memory, Route as MemoryRoute};
use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_tui::{Deps, Route};
use serde_json::{Value, json};

const CATALOGS: [&str; 4] = ["/api/agent", "/api/model", "/api/provider", "/api/command"];

/// The in-memory server, whose catalogs stay empty until [`Cold::warm`].
#[derive(Clone)]
struct Cold {
    memory: Memory,
    warm: Arc<AtomicBool>,
}

impl Cold {
    fn new() -> Self {
        Self { memory: Memory::new(routes()), warm: Arc::default() }
    }

    fn warm(&self) {
        self.warm.store(true, Ordering::SeqCst);
        for kind in ["provider", "model", "agent", "command"] {
            self.memory.emit(&json!({
                "id": format!("evt_{kind}"), "created": 2, "type": format!("{kind}.updated"),
                "location": { "directory": DIRECTORY }, "data": {},
            }));
        }
    }
}

impl Transport for Cold {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let cold =
            request.method == "GET" && !self.warm.load(Ordering::SeqCst) && CATALOGS.contains(&request.url.path());
        Box::pin(async move {
            if cold {
                return Ok(support::respond(200, &support::list(DIRECTORY, json!([]))));
            }
            self.memory.send(request).await
        })
    }
}

fn routes() -> Vec<MemoryRoute> {
    let list = |data: Value| support::list(DIRECTORY, data);
    let agents = json!([support::agent("build", "primary", false), support::agent("plan", "primary", false)]);
    let cost = json!([{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }]);
    let free = support::merge(support::model("p", "m", "Model M"), json!({ "cost": cost }));
    let commands = json!([{ "name": "triage", "description": "Triage the issues" }]);
    let reply = json!({
        "id": "msg_1", "type": "assistant", "agent": "build", "model": { "providerID": "p", "id": "m" },
        "time": { "created": 1, "completed": 2 }, "finish": "stop", "content": [{ "type": "text", "text": "Done." }],
    });
    vec![
        MemoryRoute::json("GET", "/api/location", 200, &support::location(DIRECTORY)),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })),
        MemoryRoute::json("GET", "/api/agent", 200, &list(agents)),
        MemoryRoute::json("GET", "/api/model", 200, &list(json!([free]))),
        MemoryRoute::json("GET", "/api/provider", 200, &list(json!([]))),
        MemoryRoute::json("GET", "/api/command", 200, &list(commands)),
        MemoryRoute::json("GET", "/api/config", 200, &json!([])),
        MemoryRoute::json("GET", "/api/session/ses_a", 200, &json!({ "data": support::catalog_session() })),
        MemoryRoute::json("GET", "/api/session/ses_a/message", 200, &json!({ "data": [reply], "cursor": {} })),
    ]
}

fn mount(server: &Cold) -> support::Harness {
    let deps = Deps {
        route: Route::Home,
        events: true,
        config: support::config(support::still()),
        ..support::deps(Arc::new(server.clone()))
    };
    let h = support::mount(100, 30, deps);
    h.wait("the cold catalogs to load", || {
        h.tui.data.read(|state| {
            state.location(None).is_some_and(|data| {
                data.model.as_deref().is_some_and(<[_]>::is_empty)
                    && data.agent.as_deref().is_some_and(<[_]>::is_empty)
                    && data.command.is_some()
            })
        })
    });
    h
}

#[test]
fn the_prompt_line_and_agents_fill_in_from_updated_events() {
    let server = Cold::new();
    let h = mount(&server);
    h.app.render();
    assert!(!h.app.text().contains("Model M"), "{}", h.app.text());
    server.warm();
    h.wait_for_all(&["Model M", "Build"]);
    h.dispatch("agent.cycle");
    h.wait_for("Plan");
}

#[test]
fn an_open_model_picker_fills_in() {
    let server = Cold::new();
    let h = mount(&server);
    h.dispatch("model.list");
    h.wait_for("Free models");
    server.warm();
    h.wait_for("Model M");
}

#[test]
fn slash_commands_fill_in() {
    let server = Cold::new();
    let h = mount(&server);
    h.app.type_text("/tri");
    h.app.render();
    assert!(!h.app.text().contains("/triage"), "{}", h.app.text());
    server.warm();
    h.wait_for("/triage");
}

#[test]
fn a_transcript_names_its_model_once_the_models_fill_in() {
    let server = Cold::new();
    let h = mount(&server);
    opencode_tui::dialogs::settings::update(&h.tui, |draft| {
        opencode_tui::dialogs::settings::set_path(draft, &["session", "verbosity"], json!("medium"));
    });
    h.tui.navigate(support::session_route("ses_a"));
    h.wait_for("Build · p/m · ");
    server.warm();
    // The row's footer, not the prompt line's.
    h.wait_for("Build · Model M · ");
}
