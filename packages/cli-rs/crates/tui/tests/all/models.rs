//! Model selection and usage dialogs against recorded cells and server responses.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_api::client::Client;
use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_local::model_pref::Model;
use opencode_local::storage::Storage;
use opencode_parity::fixtures_dir;
use opencode_store::{Data, Options as StoreOptions};
use opencode_tui::dialogs::go_upsell::{self, Offer};
use opencode_tui::dialogs::model;
use opencode_tui::dialogs::{agent, usage, usage_model, variant};
use opencode_tui::local::{Files, Local};
use opencode_tui::{Deps, Route};
use opencode_ui::dialog::{DialogKeymap, Dialogs, route_keys};
use opencode_ui::keymap::{Keybinds, Options};
use opencode_ui::select;
use opencode_ui::theme::{Catalog, Theme, ThemeMode};
use opencode_ui::toast::Toasts;
use opentui::prelude::*;
use opentui::testing::TestApp;
use serde_json::{Value, json};

use crate::support::{self, Harness, WAIT, deref_harness};

struct Server {
    routes: Value,
    seen: Mutex<Vec<(String, String)>>,
    writes: Mutex<Vec<(String, Value)>>,
    /// Answers `/api/model` with an empty list, as the server does before its providers settle.
    models_empty: std::sync::atomic::AtomicBool,
}

impl Server {
    fn new() -> Arc<Self> {
        let text = std::fs::read_to_string(fixtures_dir().join("E.16/server.json")).unwrap();
        let mut server: Value = serde_json::from_str(&text).unwrap();
        shift_resets(&mut server["routes"]);
        Arc::new(Self {
            routes: server["routes"].clone(),
            seen: Mutex::default(),
            writes: Mutex::default(),
            models_empty: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn seen(&self) -> Vec<(String, String)> {
        self.seen.lock().unwrap().clone()
    }
}

impl Transport for Server {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let path = request.url.path().to_owned();
        let query = request.url.query().map_or(String::new(), |q| format!("?{q}"));
        self.seen.lock().unwrap().push((request.method.to_owned(), format!("{path}{query}")));
        let location = json!({ "directory": "/project" });
        let sent =
            request.body.as_deref().and_then(|body| serde_json::from_slice::<Value>(body).ok()).unwrap_or(Value::Null);
        if request.method != "GET" {
            self.writes.lock().unwrap().push((path.clone(), sent.clone()));
        }
        let (status, body) = match (request.method, path.as_str()) {
            ("POST", "/api/session") => (
                200,
                json!({ "data": {
                    "id": sent["id"], "projectID": "project", "cost": 0,
                    "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                    "time": { "created": 1, "updated": 1 }, "location": location,
                } }),
            ),
            ("POST", path) if path.ends_with("/prompt") => (
                200,
                json!({ "data": {
                    "id": sent["id"], "sessionID": path.split('/').nth(3), "time": { "created": 1 },
                    "type": "user", "payload": { "text": sent["text"] }, "delivery": "steer",
                } }),
            ),
            ("GET", "/api/config") => (200, json!([])),
            ("GET", "/api/model") if self.models_empty.load(std::sync::atomic::Ordering::SeqCst) => {
                (200, json!({ "location": location, "data": [] }))
            }
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", path) if self.routes.get(path).is_some() => {
                (200, json!({ "location": location, "data": self.routes[path] }))
            }
            _ => (404, json!({})),
        };
        Box::pin(async move { Ok(support::respond(status, &body)) })
    }
}

/// Shift reset times by the local offset; the fixture records them in UTC.
fn shift_resets(value: &mut Value) {
    match value {
        Value::Object(fields) => fields.iter_mut().for_each(|(key, field)| match field.as_i64() {
            Some(at) if key == "resetsAt" => {
                *field = json!(at - i64::from(opencode_util::time::Zone::Local.offset(at)) * 1000)
            }
            _ => shift_resets(field),
        }),
        Value::Array(items) => items.iter_mut().for_each(shift_resets),
        _ => {}
    }
}

fn preferences() -> Value {
    let text = std::fs::read_to_string(fixtures_dir().join("E.16/server.json")).unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["preferences"].clone()
}

fn theme() -> Theme {
    Catalog::default().load("opencode", ThemeMode::Dark).unwrap().theme
}

/// A temporary state directory holding the fixture's `model.json`.
fn state() -> opencode_util::temp::TempDir {
    let dir = opencode_util::temp::tempdir().unwrap();
    std::fs::write(dir.path().join("model.json"), preferences().to_string()).unwrap();
    dir
}

struct Kit {
    app: TestApp,
    local: Rc<Local>,
    data: Data,
    fixture: Arc<Server>,
    _state: opencode_util::temp::TempDir,
}

fn kit(width: u16, height: u16) -> Kit {
    kit_with(width, height, Server::new())
}

fn kit_with(width: u16, height: u16, fixture: Arc<Server>) -> Kit {
    let app = support::dark_app(width, height);
    let keymap = Rc::new(DialogKeymap::new(Keybinds::defaults(), Options::default()));
    route_keys(&app, keymap.clone());
    let toasts = Toasts::new(&app, theme(), &app.root());
    let dialogs = Dialogs::new(&app, keymap, theme());
    let client = Client::with_transport("http://opencode.local", fixture.clone()).unwrap();
    let state = state();
    let data = support::store(&app, client, StoreOptions { directory: "/project".into(), ..StoreOptions::default() });
    let local = Local::new(
        &app,
        data.clone(),
        dialogs,
        toasts,
        Some(Files { state: state.path().to_owned(), storage: None }),
        std::rc::Weak::new(),
    );
    local.load();
    local.load_usage(false);
    let loaded = app.wait_until(WAIT, || {
        local.ready()
            && local.catalog_ready()
            && local.integrations().is_some()
            && matches!(local.usage(), Some(Some(_)))
            && !local.agents().is_empty()
            && !local.providers(|providers| providers.is_empty())
    });
    assert!(loaded, "the catalog never loaded: {:?}", fixture.seen());
    Kit { app, local, data, fixture, _state: state }
}

impl Kit {
    fn wait_for(&self, text: &str) {
        let found = self.app.wait_until(WAIT, || self.app.text().contains(text));
        assert!(found, "{text:?} never showed:\n{}", self.app.text());
    }
}

#[test]
fn a_connection_reads_the_catalogs_again_after_the_server_answered_before_its_providers() {
    // The model route lists "the current snapshot", which may precede the providers' settlement; the
    // `model.updated` that announces the settlement is not replayed to a subscription that opens after it. The
    // client reads the catalogs before the stream connects, so the connection itself reads them again.
    let fixture = Server::new();
    fixture.models_empty.store(true, std::sync::atomic::Ordering::SeqCst);
    let kit = kit_with(90, 34, fixture.clone());
    assert_eq!(kit.local.models(|models| models.len()), 0);
    assert!(kit.local.current().is_none());

    fixture.models_empty.store(false, std::sync::atomic::Ordering::SeqCst);
    kit.local.sync(&opencode_store::Changes::everything(&kit.data));
    let loaded = kit.app.wait_until(WAIT, || !kit.local.models(|models| models.is_empty()));
    assert!(loaded, "the catalogs were not read again: {:?}", fixture.seen());
    let reads =
        fixture.seen().iter().filter(|(method, path)| method == "GET" && path.starts_with("/api/model")).count();
    assert_eq!(reads, 2, "{:?}", fixture.seen());
}

/// Right after a sign-in the integration's list says its models are loading until the provider discovers them, and
/// says it is empty once ten seconds pass without any (TS #70165).
#[test]
fn says_the_models_are_loading_right_after_a_sign_in() {
    for discovered in [true, false] {
        let fixture = Server::new();
        fixture.models_empty.store(true, std::sync::atomic::Ordering::SeqCst);
        let kit = kit_with(90, 34, fixture.clone());
        model::show(&kit.local, Some("opencode".into()));
        kit.wait_for("Loading models…");
        assert!(!kit.app.text().contains("No items available"), "{}", kit.app.text());
        if discovered {
            fixture.models_empty.store(false, std::sync::atomic::Ordering::SeqCst);
            kit.local.sync(&opencode_store::Changes::everything(&kit.data));
            kit.wait_for("Big Pickle");
        } else {
            kit.app.advance(Duration::from_secs(10));
            kit.wait_for("No items available");
        }
        assert!(!kit.app.text().contains("Loading models…"), "{}", kit.app.text());
    }
}

/// Closing frees each dialog's select, which its own handlers reach only while it is open.
#[test]
fn closing_the_model_and_usage_dialogs_frees_their_rows() {
    let (kit, marker) = (kit(90, 60), Rc::new(()));
    model::show(&kit.local, None);
    kit.wait_for("Claude Haiku");
    support::mark_at(&kit.app, "Claude Haiku", 3, &marker);
    // Usage replaces the picker, then closes.
    usage::show(&kit.local);
    kit.wait_for("$0.50 left");
    support::mark_at(&kit.app, "$0.50 left", 3, &marker);
    kit.local.dialogs.clear();
    assert!(kit.app.wait_until(WAIT, || Rc::strong_count(&marker) == 1), "a closed dialog kept its rows");
}

#[test]
fn agent_and_variant_dialogs_match_typescript() {
    let kit = kit(90, 34);
    agent::show(&kit.local);
    kit.wait_for("plan");
    support::wait_fixture(&kit.app, "E.16/agent");
    variant::show(&kit.local);
    kit.wait_for("high");
    support::wait_fixture(&kit.app, "E.16/variant");
}

#[test]
fn usage_dialogs_match_typescript() {
    let kit = kit(90, 34);
    usage::show(&kit.local);
    kit.wait_for("left");
    support::wait_fixture(&kit.app, "E.16/usage");
    kit.app.press("down");
    kit.wait_for("Grok Code");
    support::wait_fixture(&kit.app, "E.16/usage-down");
    let sonnet = kit.local.models(|models| models[0].clone());
    usage_model::show(&kit.local, sonnet);
    kit.wait_for("remaining");
    support::wait_fixture(&kit.app, "E.16/usage-model");
}

/// The Go allowance comes above the Console limits.
#[test]
fn a_go_allowance_matches_typescript() {
    let mut server = Arc::into_inner(Server::new()).unwrap();
    let limits = &mut server.routes["/api/experimental/usage/limits"];
    let at = limits["budgets"][0]["resetsAt"].clone();
    let meter = |percent: f64| json!({ "percent": percent, "limited": percent == 100.0, "resetsAt": at });
    limits["go"] = json!({ "rolling": meter(100.0), "weekly": meter(61.5), "monthly": meter(0.4) });
    let kit = kit_with(90, 34, Arc::new(server));
    usage::show(&kit.local);
    kit.wait_for("5-hour");
    support::wait_fixture(&kit.app, "E.16/usage-go");
}

/// A limit on whole vendors names them as a list, and its price floor in dollars.
#[test]
fn a_vendor_limit_names_its_vendors_and_its_price_floor() {
    let mut server = Arc::into_inner(Server::new()).unwrap();
    let budgets = server.routes["/api/experimental/usage/limits"]["budgets"].as_array_mut().unwrap();
    let mut vendors = budgets[1].clone();
    vendors["id"] = json!("vendors");
    vendors["per"] = json!("set");
    vendors["vendors"] = json!(["Anthropic", "OpenAI", "xAI"]);
    vendors["inputPriceAtLeast"] = json!(1234.5);
    budgets.push(vendors);
    let kit = kit_with(90, 34, Arc::new(server));
    let sonnet = kit.local.models(|models| models[0].clone());
    usage_model::show(&kit.local, sonnet);
    let words = || kit.app.text().split_whitespace().collect::<Vec<_>>().join(" ");
    let named =
        kit.app.wait_until(WAIT, || words().contains("Anthropic, OpenAI, and xAI models over $1,234.50 per 1M"));
    assert!(named, "{}", kit.app.text());
}

#[test]
fn go_upsell_matches_typescript_when_compact() {
    let kit = kit(80, 20);
    go_upsell::show(
        &kit.local,
        Offer { reset: Some("3:00 PM".into()), can_continue: Rc::new(|| true), on_subscribe: Rc::new(|| {}) },
    );
    kit.wait_for("subscribe");
    support::wait_fixture(&kit.app, "E.16/go-upsell");
}

#[test]
fn go_upsell_art_moves_while_animations_run() {
    let kit = kit(90, 34);
    go_upsell::show(
        &kit.local,
        Offer { reset: Some("3:00 PM".into()), can_continue: Rc::new(|| true), on_subscribe: Rc::new(|| {}) },
    );
    kit.wait_for("subscribe");
    let first = opencode_parity::Fixture::from_capture(&kit.app.render());
    kit.app.advance(Duration::from_millis(500));
    let later = opencode_parity::Fixture::from_capture(&kit.app.render());
    assert!(!opencode_parity::compare(&first, &later).is_equal());
}

#[test]
fn go_upsell_art_matches_typescript_when_still() {
    let kit = kit(90, 34);
    opencode_ui::motion::set_running(&kit.app, false);
    go_upsell::show(
        &kit.local,
        Offer { reset: Some("3:00 PM".into()), can_continue: Rc::new(|| true), on_subscribe: Rc::new(|| {}) },
    );
    kit.wait_for("subscribe");
    support::wait_fixture(&kit.app, "E.16/go-upsell-art");
    // Without truecolor the reference uses full blocks for the logo; this renderer keeps its half blocks.
    let fixtures = opencode_parity::fixtures_dir();
    let expected = opencode_parity::Fixture::load(fixtures.join("E.16/go-upsell-art-256.json")).unwrap();
    let comparison = opencode_parity::compare(&expected, &opencode_parity::Fixture::from_capture(&kit.app.render()));
    assert!(fixtures.join("../deviations/DLG07-go-upsell-art.md").exists());
    assert_eq!(comparison.differences.len(), 7, "{comparison}");
    assert!(
        comparison.differences.iter().all(|&(x, y)| expected.cell(x, y).is_some_and(|cell| cell.symbol == "█")),
        "{comparison}"
    );
    opencode_ui::motion::set_running(&kit.app, true);
}

#[test]
fn dialogs_send_reads_only() {
    let kit = kit(90, 34);
    model::show(&kit.local, None);
    kit.wait_for("favorite");
    usage::show(&kit.local);
    kit.wait_for("left");
    let seen = kit.fixture.seen();
    assert!(seen.iter().all(|(method, _)| method == "GET"), "{seen:?}");
    assert!(seen.iter().all(|(_, path)| !path.contains("session/stats")), "{seen:?}");
    let paths: Vec<&str> = seen.iter().map(|(_, path)| path.split('?').next().unwrap()).collect();
    for read in [
        "/api/model",
        "/api/provider",
        "/api/agent",
        "/api/integration",
        "/api/config",
        "/api/experimental/usage/limits",
    ] {
        assert!(paths.contains(&read), "{read} was not read: {seen:?}");
    }
    assert!(
        seen.iter().all(|(_, path)| path.contains("location%5Bdirectory%5D=%2Fproject")
            || path.contains("location[directory]=/project")),
        "{seen:?}"
    );
}

struct Models {
    harness: Harness,
    fixture: Arc<Server>,
    state: PathBuf,
    _home: opencode_util::temp::TempDir,
}

deref_harness!(Models);

fn mount() -> Models {
    let home = opencode_util::temp::tempdir().unwrap();
    let paths = support::home_paths(home.path());
    std::fs::create_dir_all(&paths.state).unwrap();
    std::fs::write(paths.state.join("model.json"), preferences().to_string()).unwrap();
    let state = paths.state.clone();
    let fixture = Server::new();
    let deps = Deps { roots: support::roots(paths, "test"), route: Route::Home, ..support::deps(fixture.clone()) };
    let harness = support::mount(100, 34, deps);
    let local = harness.tui.local.clone();
    let loaded = harness.app.wait_until(WAIT, || {
        local.ready() && local.catalog_ready() && local.integrations().is_some() && !local.agents().is_empty()
    });
    assert!(loaded, "the catalog never loaded: {:?}", fixture.seen());
    // Keys go to the home prompt once it shows its agent and model.
    let harness = Models { harness, fixture, state, _home: home };
    harness.wait_for("Build · Claude Sonnet");
    harness.app.wait_until(Duration::from_millis(100), || false);
    harness
}

impl Models {
    fn model_json(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.state.join("model.json")).unwrap()).unwrap()
    }

    /// Waits until `model.json` satisfies `check` (writes run on a worker thread).
    fn wait_file(&self, check: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        let found = self.app.wait_until(WAIT, || {
            last = self.model_json();
            check(&last)
        });
        assert!(found, "model.json never matched: {last}");
        last
    }
}

fn model_ref(provider: &str, model: &str) -> Value {
    json!({ "providerID": provider, "modelID": model })
}

#[test]
fn leader_m_picks_a_model_and_saves_it_as_recent() {
    let h = mount();
    let local = h.tui.local.clone();
    assert_eq!(local.current(), Some(Model::new("anthropic", "claude-sonnet")));
    assert_eq!(local.variant().as_deref(), Some("high"));
    h.app.press("ctrl+x");
    h.app.press("m");
    h.wait_for("Search models");
    h.app.type_text("mini");
    h.wait_for("GPT-5 mini");
    h.app.press("return");
    let file = h.wait_file(|file| file["recent"][0] == model_ref("openai", "gpt-5-mini"));
    assert_eq!(file["recent"][1], model_ref("anthropic", "claude-haiku"));
    assert_eq!(file["favorite"], json!([model_ref("openai", "gpt-5")]));
    assert!(!h.tui.dialogs.is_open(), "no variants, so the dialog closes");
    assert_eq!(local.current(), Some(Model::new("openai", "gpt-5-mini")));
    assert_no_writes(&h.fixture);
}

#[test]
fn the_model_picker_shows_no_usage_with_the_limits_loaded() {
    let kit = kit(90, 60);
    model::show(&kit.local, None);
    kit.wait_for("favorite ctrl+f");
    let screen = kit.app.text();
    for text in ["usage ctrl+u", "left"] {
        assert!(!screen.contains(text), "{text:?} showed:\n{screen}");
    }
    kit.app.press("ctrl+u");
    kit.app.wait_until(Duration::from_millis(100), || false);
    assert!(kit.app.text().contains("Search models"), "ctrl+u left the picker:\n{}", kit.app.text());
}

#[test]
fn the_prompt_shows_and_submits_the_model_picked_in_the_dialog() {
    let h = mount();
    h.app.press("ctrl+x");
    h.app.press("m");
    h.wait_for("Search models");
    h.app.type_text("mini");
    h.wait_for("GPT-5 mini");
    h.app.press("return");
    h.wait_for("GPT-5 mini");
    h.app.type_text("hello");
    h.app.press("return");
    let created =
        h.app.wait_until(WAIT, || h.fixture.writes.lock().unwrap().iter().any(|(path, _)| path == "/api/session"));
    let writes = h.fixture.writes.lock().unwrap().clone();
    assert!(created, "no session was created: {writes:?}");
    let (_, body) = writes.iter().find(|(path, _)| path == "/api/session").unwrap();
    assert_eq!(body["model"], json!({ "providerID": "openai", "id": "gpt-5-mini" }), "{body}");
    assert_eq!(body["agent"], "build", "{body}");
}

#[test]
fn ctrl_f_favorites_the_selected_model() {
    let h = mount();
    h.app.press("ctrl+x");
    h.app.press("m");
    h.wait_for("Search models");
    h.app.type_text("haiku");
    h.wait_for("Claude Haiku");
    h.app.press("ctrl+f");
    h.wait_file(|file| file["favorite"][0] == model_ref("anthropic", "claude-haiku"));
    // The favorite shows in the list at once: the row's action turns into unfavorite.
    h.wait_for("unfavorite");
    assert_no_writes(&h.fixture);
}

#[test]
fn cycle_commands_move_through_recents_favorites_agents_and_variants() {
    let h = mount();
    let local = h.tui.local.clone();
    h.app.press("f2");
    assert_eq!(local.current(), Some(Model::new("anthropic", "claude-haiku")));
    h.tui.keymap.dispatch("model.cycle_favorite", None);
    assert_eq!(local.current(), Some(Model::new("openai", "gpt-5")));
    h.wait_file(|file| file["recent"][0] == model_ref("openai", "gpt-5"));
    h.tui.keymap.dispatch("variant.list", None);
    h.wait_for("No variants available");
    h.tui.keymap.dispatch("agent.cycle", None);
    assert_eq!(local.agent().map(|agent| agent.id.0).as_deref(), Some("plan"));
    h.tui.keymap.dispatch("agent.cycle.reverse", None);
    assert_eq!(local.agent().map(|agent| agent.id.0).as_deref(), Some("build"));
    assert_eq!(local.current(), Some(Model::new("openai", "gpt-5")));
    assert_no_writes(&h.fixture);
}

#[test]
fn ctrl_t_cycles_the_variant_and_saves_it() {
    let h = mount();
    let local = h.tui.local.clone();
    assert_eq!(local.variants(), ["low", "high"]);
    // `high` is the last variant, so the cycle goes back to the default.
    h.app.press("ctrl+t");
    assert_eq!(local.variant(), None);
    h.wait_file(|file| file["variant"]["anthropic/claude-sonnet"] == "default");
    h.app.press("ctrl+t");
    assert_eq!(local.variant().as_deref(), Some("low"));
    h.wait_file(|file| file["variant"]["anthropic/claude-sonnet"] == "low");
}

#[test]
fn a_reload_that_read_the_file_before_a_pending_write_keeps_the_change() {
    let h = mount();
    let local = h.tui.local.clone();
    // Holding the lock keeps the variant's write from landing.
    let file = h.state.join("model.json");
    let lock = opencode_local::lock::acquire(
        &h.state.join("locks"),
        &file.to_string_lossy(),
        &opencode_local::lock::Options::default(),
    )
    .unwrap();
    h.app.press("ctrl+t");
    assert_eq!(local.variant(), None);
    // Another writer touches the file: the watcher reloads it, without the variant.
    let before = h.model_json();
    std::fs::write(&file, before.to_string()).unwrap();
    h.app.wait_until(Duration::from_millis(500), || false);
    assert_eq!(local.variant(), None, "the reload kept the pending change");
    lock.release().unwrap();
    h.wait_file(|file| file["variant"]["anthropic/claude-sonnet"] == "default");
    assert!(h.app.wait_until(WAIT, || local.variant().is_none()));
    // Once the write landed, a reload applies again.
    let mut changed = h.model_json();
    changed["variant"]["anthropic/claude-sonnet"] = json!("low");
    std::fs::write(&file, changed.to_string()).unwrap();
    assert!(h.app.wait_until(WAIT, || local.variant().as_deref() == Some("low")));
}

#[test]
fn a_session_switched_to_a_hidden_agent_reports_it_as_current_without_listing_it() {
    use opencode_api::memory::{Memory, Route as MemoryRoute};
    let dir = "/project";
    let location = json!({ "directory": dir, "project": { "id": "p", "directory": dir, "canonical": dir } });
    let list = |data: Value| json!({ "location": location, "data": data });
    let session = json!({
        "id": "ses_hidden", "title": "Hidden", "agent": "helper", "projectID": "p", "cost": 0,
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": 1, "updated": 1 }, "location": { "directory": dir },
    });
    let mut routes = vec![
        MemoryRoute::json("GET", "/api/location", 200, &location),
        MemoryRoute::json("GET", "/api/session", 200, &json!({ "data": [session], "cursor": {} })),
        MemoryRoute::json(
            "GET",
            "/api/agent",
            200,
            &list(json!([
                support::agent("build", "primary", false),
                support::agent("plan", "primary", false),
                support::agent("helper", "primary", true),
            ])),
        ),
        MemoryRoute::json("GET", "/api/provider", 200, &list(json!([{ "id": "demo", "name": "Demo" }]))),
        MemoryRoute::json("GET", "/api/model", 200, &list(json!([support::model("demo", "first", "First")]))),
        MemoryRoute::body("POST", "/api/session/ses_hidden/agent", 204, None, ""),
        MemoryRoute::body("POST", "/api/session/ses_hidden/model", 204, None, ""),
    ];
    routes.extend(support::session_routes(&session));
    let deps = Deps {
        directory: dir.into(),
        route: support::session_route("ses_hidden"),
        events: true,
        ..support::deps(Arc::new(Memory::new(routes)))
    };
    let h = support::mount(100, 30, deps);
    h.wait("hidden agent is active", || h.tui.local.agent().is_some_and(|agent| agent.id.0 == "helper"));
    let listed: Vec<String> = h.tui.local.agents().into_iter().map(|agent| agent.id.0).collect();
    assert_eq!(listed, ["build", "plan"]);
    h.tui.local.move_agent(1);
    assert_eq!(h.tui.local.agent().map(|agent| agent.id.0).as_deref(), Some("build"));
}

#[test]
fn leader_a_switches_the_agent() {
    let h = mount();
    h.app.press("ctrl+x");
    h.app.press("a");
    let screen = h.wait_for("Search agents");
    assert!(!screen.contains("general"), "subagents are hidden:\n{screen}");
    h.app.press("down");
    h.app.press("return");
    assert_eq!(h.tui.local.agent().map(|agent| agent.id.0).as_deref(), Some("plan"));
    assert!(!h.tui.dialogs.is_open());
}

#[test]
fn usage_opens_from_its_command_and_a_row_opens_its_limits() {
    let h = mount();
    h.tui.keymap.dispatch("usage.show", None);
    h.wait_for("$0.50 left");
    h.app.press("return");
    let screen = h.wait_for("Usage › Claude Sonnet");
    assert!(screen.contains("$9.50 used of $10"), "{screen}");
    assert!(screen.contains("Only you"), "{screen}");
    assert_no_writes(&h.fixture);
}

#[test]
fn model_json_is_shared_with_the_typescript_client() {
    let Some(oracle) = support::oracle("E.16-model-json.ts") else { return };
    let h = mount();
    h.app.press("ctrl+x");
    h.app.press("m");
    h.wait_for("Search models");
    h.app.type_text("haiku");
    h.wait_for("Claude Haiku");
    h.app.press("ctrl+f");
    h.wait_file(|file| file["favorite"][0] == model_ref("anthropic", "claude-haiku"));
    h.app.press("escape");
    h.app.press("ctrl+t");
    h.wait_file(|file| file["variant"]["anthropic/claude-sonnet"] == "default");
    let read = run(&oracle, &["load", h.state.to_str().unwrap()]);
    assert_eq!(
        read,
        json!({
            "recent": [model_ref("anthropic", "claude-haiku")],
            "favorite": [model_ref("anthropic", "claude-haiku"), model_ref("openai", "gpt-5")],
            "variant": { "anthropic/claude-sonnet": "default" },
        })
    );
    // An independent writer uses the same lock; the TUI should pick up its update through the watcher.
    run(&oracle, &["recent", h.state.to_str().unwrap(), "openai", "gpt-5-mini"]);
    let local = h.tui.local.clone();
    let reloaded = h.app.wait_until(WAIT, || local.recent().first() == Some(&Model::new("openai", "gpt-5-mini")));
    assert!(reloaded, "the watcher never reloaded: {:?}", local.recent());
    assert_eq!(local.favorite().len(), 2);
}

#[test]
fn go_upsell_is_offered_once_a_day_and_remembers_dont_show() {
    let h = mount();
    let local = h.tui.local.clone();
    let storage = Storage::new(&h.state, "test").unwrap();
    let offer = || Offer { reset: None, can_continue: Rc::new(|| true), on_subscribe: Rc::new(|| {}) };
    let now = 1_800_000_000_000.0;
    go_upsell::offer(&local, offer(), now);
    h.wait_for("Free limit reached");
    let stored = storage.load("go-upsell", &json!({})).unwrap();
    assert_eq!(stored, json!({ "lastSeenAt": now as i64 }));
    h.app.press("left");
    h.app.press("return");
    assert!(!h.tui.dialogs.is_open());
    go_upsell::offer(&local, offer(), now + 1000.0);
    h.app.wait_until(Duration::from_millis(200), || false);
    assert!(!h.tui.dialogs.is_open());
    go_upsell::offer(&local, offer(), now + 86_400_000.0);
    h.wait_for("Free limit reached");
    h.app.press("left");
    h.app.press("left");
    h.app.press("return");
    let saved = h.app.wait_until(WAIT, || storage.load("go-upsell", &json!({})).unwrap()["dontShow"] == true);
    assert!(saved, "{}", storage.load("go-upsell", &json!({})).unwrap());
    assert_no_writes(&h.fixture);
}

#[test]
fn lists_every_provider_of_the_integration_just_connected() {
    let dir = "/tmp/opencode/app";
    let fake = support::Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (200, support::location(dir)),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/integration") => (
            200,
            support::list(
                dir,
                json!([{
                    "id": "opencode",
                    "name": "OpenCode",
                    "methods": [{ "type": "oauth", "id": "oauth", "label": "OpenCode account" }],
                    "connections": [{ "type": "credential", "id": "cred_1", "label": "Personal", "method": "oauth" }],
                }]),
            ),
        ),
        ("GET", "/api/provider") => (
            200,
            support::list(
                dir,
                json!([
                    {
                        "id": "opencode", "name": "Personal / OpenCode", "integrationID": "opencode",
                        "activation": "enabled", "package": "opencode",
                    },
                    {
                        "id": "opencode-go", "name": "OpenCode Go", "integrationID": "opencode",
                        "activation": "enabled", "package": "opencode",
                    },
                    { "id": "ollama", "name": "Ollama", "activation": "enabled", "package": "openai-compatible" },
                ]),
            ),
        ),
        ("GET", "/api/model") => (
            200,
            support::list(
                dir,
                json!([
                    support::model("opencode", "zen", "Zen Model"),
                    support::model("opencode-go", "go", "Go Model"),
                    support::model("ollama", "local", "Local Model"),
                ]),
            ),
        ),
        _ => support::base(seen, dir),
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: dir.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready() && local.connected()));
    model::show(&local, Some("opencode".into()));
    let screen = h.wait_for("Search models");
    assert!(screen.contains("Zen Model"), "{screen}");
    assert!(screen.contains("Go Model"), "{screen}");
    assert!(!screen.contains("Local Model"), "{screen}");
}

#[test]
fn lists_models_of_a_provider_declared_only_in_config() {
    let dir = "/tmp/opencode/app";
    let free = support::merge(
        support::model("opencode", "free", "Free Model"),
        json!({ "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }] }),
    );
    let local_model = support::model("ollama", "local", "Local Model");
    let fake = support::Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (200, support::location(dir)),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/integration") => (
            200,
            support::list(
                dir,
                json!([{
                    "id": "ollama",
                    "name": "Ollama",
                    "methods": [{ "type": "key" }],
                    "connections": [],
                }]),
            ),
        ),
        ("GET", "/api/provider") => (
            200,
            support::list(
                dir,
                json!([
                    { "id": "opencode", "name": "OpenCode", "activation": "auto", "package": "opencode" },
                    { "id": "ollama", "name": "Ollama", "activation": "enabled", "package": "openai-compatible" },
                ]),
            ),
        ),
        ("GET", "/api/model") => (200, support::list(dir, json!([free.clone(), local_model.clone()]))),
        _ => support::base(seen, dir),
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: dir.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || {
        local.ready()
            && local.catalog_ready()
            && local.integrations().is_some()
            && !local.providers(|providers| providers.is_empty())
    }));
    model::show(&local, None);
    let screen = h.wait_for("Local Model");
    assert!(!screen.contains("Free models"), "{screen}");
}

#[test]
fn search_ties_keep_the_servers_newest_first_order() {
    // Every row matches `openai` only through its provider name, so all three score the same; fuzzysort's heap
    // returns such ties permuted, and the picker keeps the server's order (newest first) instead.
    let provider = json!({ "id": "openai", "name": "OpenAI", "activation": "enabled", "package": "openai" });
    let (h, _home) = picker(
        provider,
        json!([
            support::model("openai", "gpt-6.2-sol", "GPT-6.2 Sol"),
            support::model("openai", "gpt-6.1-terra", "GPT-6.1 Terra"),
            support::model("openai", "gpt-5.6-luna", "GPT-5.6 Luna"),
        ]),
    );
    h.app.type_text("openai");
    // The provider shows inline only on search rows.
    let screen = h.wait_for("Luna OpenAI");
    let at = |name: &str| screen.find(name).unwrap_or_else(|| panic!("no {name}:\n{screen}"));
    assert!(at("GPT-6.2 Sol") < at("GPT-6.1 Terra") && at("GPT-6.1 Terra") < at("GPT-5.6 Luna"), "{screen}");
    assert!(fixtures_dir().join("../deviations/E16-model-search-ties.md").exists());
}

#[test]
fn free_model_search_ties_keep_the_servers_order() {
    let provider = json!({ "id": "opencode", "name": "OpenCode", "activation": "auto", "package": "opencode" });
    let free = json!({ "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }] });
    let models = ["Pickle 3", "Pickle 2", "Pickle 1", "Grok"]
        .map(|name| support::merge(support::model("opencode", name, name), free.clone()));
    let (h, _home) = picker(provider, json!(models));
    h.wait_for("Free models");
    h.app.type_text("pickle");
    h.wait_gone("Grok");
    let screen = h.app.text();
    let at = |name: &str| screen.find(name).unwrap_or_else(|| panic!("no {name}:\n{screen}"));
    assert!(at("Pickle 3") < at("Pickle 2") && at("Pickle 2") < at("Pickle 1"), "{screen}");
}

/// The model picker's measure: each query a person types for a model lists that
/// model on row 1.
#[test]
fn model_picker_corpus() {
    const CORPUS: &[(&str, &str, &str)] = &[
        ("openai", "openai", "gpt-6.2-sol"),
        ("sol", "openai", "gpt-6.2-sol"),
        ("6.2", "openai", "gpt-6.2-sol"),
        ("luna", "openai", "gpt-6-luna"),
        ("opus", "anthropic", "claude-opus-5-5"),
        ("claude", "anthropic", "claude-fable-5-2"),
        ("gpt-6.2-sol", "openai", "gpt-6.2-sol"),
        ("gpt-6.1-terra", "openai", "gpt-6.1-terra"),
        ("openai/gpt", "openai", "gpt-6.2-sol"),
        ("openai/6.2", "openai", "gpt-6.2-sol"),
        ("astra high", "openai", "gpt-6-astra"),
        ("x-ai/grok", "openrouter", "x-ai/grok-4.7"),
    ];
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers, models);
    for &(query, provider, id) in CORPUS {
        let first = model::options(&h.tui.local, query).into_iter().next().map(|row| row.value);
        assert_eq!(first, Some(Model::new(provider, id)), "{query}");
    }
    assert!(fixtures_dir().join("../deviations/E16-model-picker.md").exists());
}

#[test]
fn the_detail_line_lists_the_facts_of_each_model() {
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers, models.clone());
    for info in models.as_array().unwrap() {
        let value = Model::new(info["providerID"].as_str().unwrap(), info["id"].as_str().unwrap());
        let date = opencode_util::time::Date::from_days(info["time"]["released"].as_i64().unwrap() / 86_400_000);
        let month = format!("{} {}", opencode_util::time::MONTHS[date.month as usize - 1], date.year);
        // The catalog's models have a 1K context, no price unless free, and no status tag.
        let free = (value.provider_id == "opencode").then_some("Free");
        let facts = ["1K context"].into_iter().chain(free).chain([month.as_str()]).collect::<Vec<_>>().join(" · ");
        let listed = model::options(&h.tui.local, info["name"].as_str().unwrap());
        let row = listed.iter().find(|row| row.value == value).unwrap();
        assert!(matches!(&row.detail, Some(select::Detail::Text(text)) if *text == facts), "{value:?}");
    }
}

#[test]
fn the_current_model_is_marked_once() {
    let (providers, models) = corpus_catalog();
    let all = models_of(&models);
    let (h, _home) = serve(providers, models);
    let local = h.tui.local.clone();
    h.app.resize(100, 200);
    local.set(&all[0], true);
    model::show(&local, None);
    assert_eq!(h.wait_for("Search models").matches('▪').count(), 1);
}

#[test]
fn a_title_word_and_a_variant_select_the_model_with_that_variant() {
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers, models.clone());
    let local = h.tui.local.clone();
    for info in
        models.as_array().unwrap().iter().filter(|info| info["variants"].as_array().is_some_and(|v| !v.is_empty()))
    {
        let model = Model::new(info["providerID"].as_str().unwrap(), info["id"].as_str().unwrap());
        for variant in info["variants"].as_array().unwrap().iter().map(|variant| variant["id"].as_str().unwrap()) {
            for word in info["name"].as_str().unwrap().split_whitespace() {
                h.tui.dialogs.clear();
                model::show(&local, None);
                h.wait_for("esc");
                h.app.type_text(&format!("{word} {variant}"));
                h.app.press("return");
                assert_eq!(
                    (local.current(), local.variant().as_deref()),
                    (Some(model.clone()), Some(variant)),
                    "{word}"
                );
            }
        }
    }
}

#[test]
fn folding_keeps_every_model_and_never_folds_the_current_favorite_or_recent_ones() {
    let (providers, models) = corpus_catalog();
    let all = models_of(&models);
    let (h, _home) = serve(providers, models);
    let local = h.tui.local.clone();
    // The models the groups show, and how many their `+N more` rows fold.
    let listed = || {
        let (more, shown): (Vec<_>, Vec<_>) =
            grouped(&local).into_iter().partition(|row| row.value.model_id.is_empty());
        let folded: usize = more.iter().filter_map(|row| row.title[1..].split(' ').next()?.parse::<usize>().ok()).sum();
        (shown.into_iter().map(|row| row.value).collect::<Vec<_>>(), folded)
    };
    assert!(listed().1 > 0);
    let mut rng = support::model::Rng::new(2);
    for _ in 0..12 {
        pin(&local, &mut rng, &all);
        let (shown, folded) = listed();
        assert_eq!(shown.len() + folded, all.len());
        for model in local.recent().into_iter().chain(local.favorite()).chain(local.current()) {
            assert!(shown.contains(&model), "{model:?} folded");
        }
    }
    // Enter on a `+N more` row lists the folded versions in place of it.
    h.app.resize(100, 200);
    let rows = model::options(&local, "");
    let from = rows.iter().position(|row| Some(&row.value) == local.current().as_ref()).unwrap();
    let to = rows.iter().position(|row| row.value.model_id.is_empty()).unwrap();
    model::show(&local, None);
    let more = h.wait_for(" more").matches(" more").count();
    (0..from.abs_diff(to)).for_each(|_| h.app.press(if to > from { "down" } else { "up" }));
    h.app.press("return");
    h.wait("the group to expand", || h.app.text().matches(" more").count() == more - 1);
}

/// Makes a random one of `all` the model used last, or toggles it as a favorite.
fn pin(local: &Local, rng: &mut support::model::Rng, all: &[Model]) {
    let model = rng.pick(all);
    if rng.below(2) == 0 {
        local.set(model, true);
    } else {
        local.toggle_favorite(model);
    }
}

/// The rows of the list without a search, outside Favorites and Recent.
fn grouped(local: &Local) -> Vec<select::SelectOption<Model>> {
    let rows = model::options(local, "").into_iter();
    rows.filter(|row| !matches!(row.category.as_deref(), Some("Favorites" | "Recent"))).collect()
}

fn models_of(models: &Value) -> Vec<Model> {
    let models = models.as_array().unwrap().iter();
    models.map(|m| Model::new(m["providerID"].as_str().unwrap(), m["id"].as_str().unwrap())).collect()
}

/// The corpus catalog, cut from models.dev (`packages/core/src/models-dev/snapshot.txt`) with its release dates: the
/// providers, in the picker's provider order, and the models in server order (newest first). Each provider is one
/// family, so a model's versions are those whose titles differ only in their version numbers.
fn corpus_catalog() -> (Value, Value) {
    const PROVIDERS: &[(&str, &str)] = &[
        ("opencode", "OpenCode"),
        ("openai", "OpenAI"),
        ("anthropic", "Anthropic"),
        ("github-copilot", "GitHub Copilot"),
        ("openrouter", "OpenRouter"),
        ("digitalocean", "DigitalOcean"),
    ];
    const MODELS: &[(&str, &str, &str, &str)] = &[
        ("opencode", "big-pickle", "Big Pickle", "2025-10-17"),
        ("openai", "gpt-6.2-sol", "GPT-6.2 Sol", "2026-11-17"),
        ("openai", "gpt-6.2-astra", "GPT-6.2 Astra", "2026-11-17"),
        ("openai", "gpt-6.1-terra", "GPT-6.1 Terra", "2026-10-26"),
        ("openai", "gpt-6.1-sol", "GPT-6.1 Sol", "2026-09-29"),
        ("openai", "gpt-6-sol", "GPT-6 Sol", "2026-09-22"),
        ("openai", "gpt-6-luna", "GPT-6 Luna", "2026-09-22"),
        ("openai", "gpt-6-astra", "GPT-6 Astra", "2026-09-04"),
        ("openai", "gpt-5.6-luna", "GPT-5.6 Luna", "2026-07-09"),
        ("anthropic", "claude-fable-5-2", "Claude Fable 5.2", "2026-11-09"),
        ("anthropic", "claude-haiku-5-5", "Claude Haiku 5.5", "2026-10-07"),
        ("anthropic", "claude-sonnet-5-5", "Claude Sonnet 5.5", "2026-09-28"),
        ("anthropic", "claude-opus-5-5", "Claude Opus 5.5", "2026-09-22"),
        ("github-copilot", "gpt-6.2-sol", "GPT-6.2 Sol", "2026-11-17"),
        ("github-copilot", "claude-opus-5.5", "Claude Opus 5.5", "2026-09-22"),
        ("openrouter", "openai/gpt-6.2-sol", "GPT-6.2 Sol", "2026-11-17"),
        ("openrouter", "x-ai/grok-4.7", "Grok 4.7", "2026-09-21"),
        ("digitalocean", "openai-gpt-6.2-sol", "OpenAI GPT-6.2 Sol", "2026-11-17"),
        ("digitalocean", "openai-gpt-5", "OpenAI GPT-5", "2025-08-07"),
    ];
    let mut models = MODELS.to_vec();
    models.sort_by(|a, b| b.3.cmp(a.3));
    let models: Vec<Value> = models
        .iter()
        .map(|&(provider, id, name, date)| {
            let released = opencode_util::time::Date::parse(date).unwrap().days() * 86_400_000;
            let mut extra = json!({ "time": { "released": released }, "family": provider });
            if provider == "opencode" {
                extra["cost"] = json!([{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }]);
            }
            if id == "gpt-6-astra" {
                extra["variants"] = json!([{ "id": "low" }, { "id": "medium" }, { "id": "high" }]);
            }
            support::merge(support::model(provider, id, name), extra)
        })
        .collect();
    let providers: Vec<Value> = PROVIDERS
        .iter()
        .map(|(id, name)| json!({ "id": id, "name": name, "activation": "enabled", "package": "@ai-sdk/test" }))
        .collect();
    (json!(providers), json!(models))
}
/// Opens the model picker on a server with one provider and `models` in server order. The directory is the home.
fn picker(provider: Value, models: Value) -> (support::Harness, opencode_util::temp::TempDir) {
    let (h, home) = serve(json!([provider]), models);
    model::show(&h.tui.local, None);
    h.wait_for("esc");
    (h, home)
}

/// Mounts the TUI on a server with `providers` and `models` in server order. The directory is the home.
fn serve(providers: Value, models: Value) -> (support::Harness, opencode_util::temp::TempDir) {
    let dir = "/tmp/opencode/app";
    let fake = support::Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (200, support::location(dir)),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/provider") => (200, support::list(dir, providers.clone())),
        ("GET", "/api/model") => (200, support::list(dir, models.clone())),
        _ => support::base(seen, dir),
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: dir.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || {
        local.ready() && local.catalog_ready() && !local.providers(|providers| providers.is_empty())
    }));
    (h, home)
}
#[test]
fn opens_the_free_models_list_without_a_connection_or_a_configured_provider() {
    let dir = "/tmp/opencode/app";
    let free = support::merge(
        support::model("opencode", "free", "Free Model"),
        json!({ "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }] }),
    );
    let fake = support::Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (200, support::location(dir)),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/provider") => (
            200,
            support::list(
                dir,
                json!([{ "id": "opencode", "name": "OpenCode", "activation": "auto", "package": "opencode" }]),
            ),
        ),
        ("GET", "/api/model") => (200, support::list(dir, json!([free.clone()]))),
        _ => support::base(seen, dir),
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: dir.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || {
        local.ready()
            && local.catalog_ready()
            && local.integrations().is_some()
            && !local.providers(|providers| providers.is_empty())
    }));
    model::show(&local, None);
    h.wait_for("Free models");
}

#[test]
fn a_closed_go_upsell_is_freed() {
    let h = mount();
    let offer = Offer { reset: None, can_continue: Rc::new(|| true), on_subscribe: Rc::new(|| {}) };
    go_upsell::offer(&h.tui.local, offer, 1_800_000_000_000.0);
    h.wait_for("Free limit reached");
    let marker = Rc::new(());
    assert!(support::mark(&h.app, h.tui.dialogs.host(), 2, &marker) > 0);
    let (x, y) = h.find("dismiss");
    h.app.hover(x, y);
    h.app.click(x, y);
    assert!(!h.tui.dialogs.is_open());
    h.app.render();
    assert_eq!(Rc::strong_count(&marker), 1);
}

#[test]
fn labels_the_pay_as_you_go_copy_of_go_models_and_lists_go_first() {
    let paid = |input: f64, output: f64| json!({ "cost": [{ "input": input, "output": output, "cache": { "read": 0, "write": 0 } }] });
    let free = paid(0.0, 0.0);
    for with_go in [true, false] {
        let dir = "/tmp/opencode/app";
        let mut providers = vec![json!({
            "id": "opencode", "name": "Personal / OpenCode", "integrationID": "opencode",
            "activation": "enabled", "package": "opencode",
        })];
        let mut models = vec![
            support::merge(support::model("opencode", "deepseek-v4.1-flash", "DeepSeek V4.1 Flash"), paid(0.5, 1.5)),
            support::merge(support::model("opencode", "kimi-k3", "Kimi K3"), paid(1.0, 3.0)),
            support::merge(support::model("opencode", "glm-5.3", "GLM 5.3 Free"), free.clone()),
            support::merge(support::model("opencode", "claude-sonnet-5", "Claude Sonnet 5"), paid(3.0, 15.0)),
        ];
        if with_go {
            providers.push(json!({
                "id": "opencode-go", "name": "OpenCode Go", "integrationID": "opencode",
                "activation": "enabled", "package": "opencode",
            }));
            models.extend([
                support::merge(
                    support::model("opencode-go", "deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
                    paid(0.5, 1.5),
                ),
                support::merge(support::model("opencode-go", "kimi-k3", "Kimi K3"), paid(1.0, 3.0)),
                support::merge(support::model("opencode-go", "glm-5.3", "GLM 5.3"), paid(0.5, 1.5)),
            ]);
        }
        let providers = Value::Array(providers);
        let models = Value::Array(models);
        let fake = support::Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/api/location") => (200, support::location(dir)),
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", "/api/integration") => (
                200,
                support::list(
                    dir,
                    json!([{
                        "id": "opencode",
                        "name": "OpenCode",
                        "methods": [{ "type": "oauth", "id": "oauth", "label": "OpenCode account" }],
                        "connections": [{ "type": "credential", "id": "cred_1", "label": "Personal", "method": "oauth" }],
                    }]),
                ),
            ),
            ("GET", "/api/provider") => (200, support::list(dir, providers.clone())),
            ("GET", "/api/model") => (200, support::list(dir, models.clone())),
            _ => support::base(seen, dir),
        });
        let home = opencode_util::temp::tempdir().unwrap();
        let paths = support::home_paths(home.path());
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::write(
            paths.state.join("model.json"),
            json!({
                "favorite": [
                    model_ref("opencode", "kimi-k3"),
                    model_ref("opencode-go", "kimi-k3"),
                ],
                "recent": [
                    model_ref("opencode", "claude-sonnet-5"),
                    model_ref("opencode", "deepseek-v4.1-flash"),
                    model_ref("opencode-go", "deepseek-v4.1-flash"),
                ],
                "variant": {},
            })
            .to_string(),
        )
        .unwrap();
        let deps = Deps {
            directory: dir.into(),
            roots: support::roots(paths, "test"),
            route: Route::Home,
            ..support::deps(Arc::new(fake))
        };
        let h = support::mount(100, 46, deps);
        let local = h.tui.local.clone();
        assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready() && local.connected()));

        model::show(&local, None);
        let screen = h.wait_for("Claude Sonnet 5");
        let lines: Vec<&str> = screen.lines().collect();
        let labelled: Vec<&str> = lines.iter().copied().filter(|line| line.contains("uses balance")).collect();

        if !with_go {
            assert!(labelled.is_empty(), "labelled without Go:\n{screen}");
            assert!(
                model::options(&local, "deepseek")
                    .iter()
                    .all(|opt| opt.description.as_deref().is_none_or(|d| !d.contains("uses balance"))),
                "search labelled without Go"
            );
            continue;
        }

        let all = model::options(&local, "");
        let in_cat = |name: &str| -> Vec<(&Model, Option<&str>)> {
            all.iter()
                .filter(|opt| opt.category.as_deref() == Some(name))
                .map(|opt| (&opt.value, opt.description.as_deref()))
                .collect()
        };

        assert_eq!(
            in_cat("Favorites"),
            vec![
                (&Model::new("opencode-go", "kimi-k3"), Some("OpenCode Go")),
                (&Model::new("opencode", "kimi-k3"), Some("Personal / OpenCode · uses balance")),
            ],
            "favorites:\n{screen}"
        );
        assert_eq!(
            in_cat("Recent"),
            vec![
                (&Model::new("opencode", "claude-sonnet-5"), Some("Personal / OpenCode")),
                (&Model::new("opencode-go", "deepseek-v4.1-flash"), Some("OpenCode Go")),
                (&Model::new("opencode", "deepseek-v4.1-flash"), Some("Personal / OpenCode · uses balance")),
            ],
            "recent:\n{screen}"
        );
        assert!(in_cat("OpenCode Go").iter().all(|(_, desc)| desc.is_none()), "Go group should not label balance");
        assert_eq!(
            in_cat("Personal / OpenCode"),
            vec![
                (&Model::new("opencode", "deepseek-v4.1-flash"), Some("Pay as you go · uses balance")),
                (&Model::new("opencode", "kimi-k3"), Some("Pay as you go · uses balance")),
                (&Model::new("opencode", "claude-sonnet-5"), None),
            ],
            "OpenCode group:\n{screen}"
        );
        assert_eq!(in_cat("Free"), vec![(&Model::new("opencode", "glm-5.3"), None)]);

        // Rendered screen shows OpenCode Go before Personal / OpenCode and never labels free/non-twin models.
        let go_line = lines
            .iter()
            .position(|line| line.contains("OpenCode Go") && !line.contains("Kimi") && !line.contains("DeepSeek"))
            .unwrap();
        let zen_line = lines.iter().position(|line| line.contains("Pay as you go · uses balance")).unwrap();
        assert!(go_line < zen_line, "OpenCode Go should render before OpenCode's balance rows:\n{screen}");
        assert!(
            labelled.iter().all(|line| !line.contains("GLM 5.3") && !line.contains("Claude Sonnet 5")),
            "unexpected balance label:\n{screen}"
        );

        // Search: Go lists ahead of OpenCode even when only OpenCode was used recently.
        let search = model::options(&local, "deepseek");
        assert_eq!(
            search.iter().map(|opt| (&opt.value, opt.description.as_deref())).collect::<Vec<_>>(),
            vec![
                (&Model::new("opencode-go", "deepseek-v4.1-flash"), Some("OpenCode Go")),
                (&Model::new("opencode", "deepseek-v4.1-flash"), Some("Personal / OpenCode · uses balance")),
            ]
        );
        // Whitespace-only filter keeps the provider inline with the balance label on searchDescription.
        let whitespace = model::options(&local, " ");
        let ws_zen = whitespace
            .iter()
            .find(|opt| {
                opt.category.as_deref() == Some("Personal / OpenCode")
                    && opt.value == Model::new("opencode", "deepseek-v4.1-flash")
            })
            .unwrap();
        assert_eq!(ws_zen.search_description.as_deref(), Some("Personal / OpenCode · uses balance"));

        // If only OpenCode's copy is a favorite, search keeps that favorite ahead of an unfavorited Go copy.
        local.toggle_favorite(&Model::new("opencode-go", "kimi-k3"));
        let only_zen_fav = model::options(&local, "kimi");
        assert_eq!(
            only_zen_fav.iter().map(|opt| &opt.value).collect::<Vec<_>>(),
            vec![&Model::new("opencode", "kimi-k3"), &Model::new("opencode-go", "kimi-k3")]
        );
    }
}

fn assert_no_writes(fixture: &Server) {
    let seen = fixture.seen();
    assert!(seen.iter().all(|(method, _)| method == "GET"), "a dialog sent a mutating request: {seen:?}");
    assert!(seen.iter().all(|(_, path)| !path.contains("session/stats")));
}

fn run(script: &Path, args: &[&str]) -> Value {
    let cache = std::env::temp_dir().join("opencode-rs-e16-bun-cache");
    support::bun_json(Command::new("bun").arg(script).args(args).env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", cache), None)
}
